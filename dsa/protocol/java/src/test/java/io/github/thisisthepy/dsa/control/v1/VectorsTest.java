package io.github.thisisthepy.dsa.control.v1;

import com.google.protobuf.ByteString;
import java.nio.charset.StandardCharsets;
import java.nio.file.Files;
import java.nio.file.Path;
import java.util.ArrayList;
import java.util.Arrays;
import java.util.List;
import java.util.Map;
import java.util.TreeMap;

/**
 * The checked-in protocol vectors, against the generated Java (protobuf-lite) codec.
 *
 * <p>The cases mirror dsa/protocol/rust/tests/vectors.rs exactly. Run with
 * dsa/protocol/java/test.sh, which passes the protocol folder as the only argument.
 */
public final class VectorsTest {
    /** A UUID on the Bluetooth base, as the messages carry one: 16 octets in printed order. */
    private static ByteString bluetoothUuid(int value) {
        return ByteString.copyFrom(new byte[] {0, 0, (byte) (value >> 8), (byte) value, 0, 0, 0x10, 0,
                (byte) 0x80, 0, 0, (byte) 0x80, 0x5F, (byte) 0x9B, 0x34, (byte) 0xFB});
    }

    private static final List<String> failures = new ArrayList<>();

    /** {@code count} bytes counting up from {@code first}. */
    private static byte[] bytes(int first, int count) {
        byte[] out = new byte[count];
        for (int i = 0; i < count; i++) out[i] = (byte) (first + i);
        return out;
    }

    private static Hello guestHello() {
        byte[] hash = new byte[32];
        for (int i = 0; i < 32; i++) hash[i] = (byte) i;
        return Hello.newBuilder()
                .setProtocolVersion(1)
                .setSchemaHash(ByteString.copyFrom(hash))
                .setRole(Role.ROLE_GUEST)
                .setBuild("dsa-guestd 0.1.0")
                .build();
    }

    private static Hello hostHello() {
        byte[] hash = new byte[32];
        for (int i = 0; i < 32; i++) hash[i] = (byte) (0xa0 + i);
        return Hello.newBuilder()
                .setProtocolVersion(1)
                .setSchemaHash(ByteString.copyFrom(hash))
                .setRole(Role.ROLE_HOST)
                .setBuild("dsa-host 0.1.0")
                .build();
    }

    private static Map<String, Envelope> cases() {
        Map<String, Envelope> cases = new TreeMap<>();
        cases.put("envelope_empty", Envelope.getDefaultInstance());
        cases.put("hello_default", Envelope.newBuilder().setHello(Hello.getDefaultInstance()).build());
        cases.put("hello_guest", Envelope.newBuilder().setHello(guestHello()).build());
        cases.put("hello_max_version", Envelope.newBuilder()
                .setHello(Hello.newBuilder().setProtocolVersion(0xffffffff).setRole(Role.ROLE_GUEST))
                .build());
        cases.put("hello_accepted", Envelope.newBuilder()
                .setHelloAccepted(HelloAccepted.newBuilder().setHost(hostHello()))
                .build());
        cases.put("hello_rejected", Envelope.newBuilder()
                .setHelloRejected(HelloRejected.newBuilder()
                        .setReason(RejectReason.REJECT_REASON_SCHEMA_HASH_MISMATCH)
                        .setDetail("스키마가 다릅니다 (schema differs)")
                        .setHost(hostHello()))
                .build());
        cases.put("auth_challenge", Envelope.newBuilder()
                .setAuthChallenge(AuthChallenge.newBuilder().setNonce(ByteString.copyFrom(bytes(0x40, 32))))
                .build());
        cases.put("auth_proof", Envelope.newBuilder()
                .setAuthProof(AuthProof.newBuilder().setMac(ByteString.copyFrom(bytes(0x60, 32))))
                .build());
        cases.put("task_updated", Envelope.newBuilder()
                .setTaskUpdated(TaskUpdated.newBuilder()
                        .setTaskId(42)
                        .setBounds(Rect.newBuilder().setLeft(100).setTop(80).setRight(1180).setBottom(800))
                        .setPackageName("com.example.notes")
                        .setLabel("메모 (Notes)")
                        .setFocused(true))
                .build());
        cases.put("task_updated_density", Envelope.newBuilder()
                .setTaskUpdated(TaskUpdated.newBuilder()
                        .setTaskId(42)
                        .setBounds(Rect.newBuilder().setLeft(0).setTop(0).setRight(1096).setBottom(1948))
                        .setPackageName("com.example.notes")
                        .setDensityDpi(320)
                        .setMaxWidth(3840)
                        .setMaxHeight(2160))
                .build());
        cases.put("resize_task", Envelope.newBuilder()
                .setResizeTask(ResizeTask.newBuilder().setTaskId(42).setWidth(1280).setHeight(720))
                .build());
        cases.put("set_task_density", Envelope.newBuilder()
                .setSetTaskDensity(SetTaskDensity.newBuilder().setTaskId(42).setDensityDpi(240))
                .build());
        cases.put("set_task_density_forced", Envelope.newBuilder()
                .setSetTaskDensity(SetTaskDensity.newBuilder().setTaskId(42).setDensityDpi(240).setForced(true))
                .build());
        cases.put("set_overlay_density", Envelope.newBuilder()
                .setSetOverlayDensity(SetOverlayDensity.newBuilder().setOverlayId(0x40000001).setDensityDpi(262))
                .build());
        cases.put("set_overlay_density_back", Envelope.newBuilder()
                .setSetOverlayDensity(SetOverlayDensity.newBuilder().setOverlayId(0x40000001))
                .build());
        cases.put("task_updated_overlay_density", Envelope.newBuilder()
                .setTaskUpdated(TaskUpdated.newBuilder()
                        .setTaskId(0x40000001)
                        .setOverlay(OverlayWindow.newBuilder().setWindowType(2038).setDensityDpi(262)))
                .build());
        cases.put("task_updated_forced_density", Envelope.newBuilder()
                .setTaskUpdated(TaskUpdated.newBuilder().setTaskId(42).setForcedDensityAvailable(true))
                .build());
        cases.put("task_updated_negative_origin", Envelope.newBuilder()
                .setTaskUpdated(TaskUpdated.newBuilder()
                        .setTaskId(7)
                        .setBounds(Rect.newBuilder().setLeft(-40).setTop(-10).setRight(600).setBottom(400)))
                .build());
        cases.put("task_updated_overlay", Envelope.newBuilder()
                .setTaskUpdated(TaskUpdated.newBuilder()
                        .setTaskId(0x40000001)
                        .setBounds(Rect.newBuilder().setLeft(158).setTop(82).setRight(666).setBottom(220))
                        .setPackageName("skplanet.musicmate")
                        .setLabel("FLO")
                        .setDensityDpi(262)
                        .setMaxWidth(3840)
                        .setMaxHeight(3840)
                        .setOverlay(OverlayWindow.newBuilder().setWindowType(2038).setTouchable(true)))
                .build());
        cases.put("task_removed", Envelope.newBuilder()
                .setTaskRemoved(TaskRemoved.newBuilder().setTaskId(42))
                .build());
        cases.put("video_capabilities", Envelope.newBuilder()
                .setVideoCapabilities(VideoCapabilities.newBuilder()
                        .addCodecs(VideoCodecSupport.newBuilder()
                                .setCodec(VideoCodec.VIDEO_CODEC_H264)
                                .setMaxWidth(4096)
                                .setMaxHeight(2304)))
                .build());
        cases.put("video_decoder_open", Envelope.newBuilder()
                .setVideoDecoderOpen(VideoDecoderOpen.newBuilder()
                        .setCodec(VideoCodec.VIDEO_CODEC_H264)
                        .setWidth(1280)
                        .setHeight(720))
                .build());
        cases.put("video_decoder_open_shared", Envelope.newBuilder()
                .setVideoDecoderOpen(VideoDecoderOpen.newBuilder()
                        .setCodec(VideoCodec.VIDEO_CODEC_H264)
                        .setWidth(1280)
                        .setHeight(720)
                        .setPictureRegionId(42))
                .build());
        cases.put("video_slot_returned", Envelope.newBuilder()
                .setVideoSlotReturned(VideoSlotReturned.newBuilder().setSlot(5))
                .build());
        cases.put("guest_shared_memory", Envelope.newBuilder()
                .setGuestSharedMemory(GuestSharedMemory.newBuilder()
                        .setName("video_pictures")
                        .setGuestPhysicalAddress(0x108000000L)
                        .setLength(64L * 1024 * 1024))
                .build());
        cases.put("guest_shared_memory_graphics", Envelope.newBuilder()
                .setGuestSharedMemory(GuestSharedMemory.newBuilder()
                        .setName("graphics_memory")
                        .setGuestPhysicalAddress(0x110200000L)
                        .setLength(256L * 1024 * 1024))
                .build());
        cases.put("video_flush", Envelope.newBuilder()
                .setVideoFlush(VideoFlush.newBuilder())
                .build());
        cases.put("camera_list", Envelope.newBuilder()
                .setCameraList(CameraList.newBuilder()
                        .addCameras(CameraDevice.newBuilder()
                                .setId("front")
                                .setName("Integrated Camera")
                                .setFacing(CameraFacing.CAMERA_FACING_FRONT)
                                .setSensorOrientation(90)
                                .addModes(CameraMode.newBuilder()
                                        .setWidth(1280)
                                        .setHeight(720)
                                        .setMaxFps(30)
                                        .setMinFps(15))))
                .build());
        cases.put("camera_open", Envelope.newBuilder()
                .setCameraOpen(CameraOpen.newBuilder()
                        .setId("front")
                        .setWidth(1280)
                        .setHeight(720)
                        .setFps(30))
                .build());
        cases.put("camera_frame", Envelope.newBuilder()
                .setCameraFrame(CameraFrame.newBuilder()
                        .setSequence(7)
                        .setTimestampNs(33333333)
                        .setWidth(2)
                        .setHeight(2)
                        .setStride(2)
                        .setNv12(ByteString.copyFrom(new byte[] {0x10, 0x10, 0x10, 0x10, (byte) 0x80, (byte) 0x80})))
                .build());
        cases.put("camera_still", Envelope.newBuilder()
                .setCameraStill(CameraStill.newBuilder()
                        .setRequestId(4)
                        .setWidth(1920)
                        .setHeight(1080)
                        .setQuality(95))
                .build());
        cases.put("video_frame", Envelope.newBuilder()
                .setVideoFrame(VideoFrame.newBuilder()
                        .setFrameIndex(3)
                        .setTimestampUs(100000)
                        .setWidth(2)
                        .setHeight(2)
                        .setStride(2)
                        .setNv12(ByteString.copyFrom(new byte[] {0x10, 0x10, 0x10, 0x10, (byte) 0x80, (byte) 0x80})))
                .build());
        cases.put("video_frame_in_slot", Envelope.newBuilder()
                .setVideoFrame(VideoFrame.newBuilder()
                        .setFrameIndex(3)
                        .setTimestampUs(100000)
                        .setWidth(2)
                        .setHeight(2)
                        .setStride(2)
                        .setSlot(1)
                        .setSlotOffset(65536))
                .build());
        cases.put("video_packet", Envelope.newBuilder()
                .setVideoPacket(VideoPacket.newBuilder()
                        .setFrameIndex(3)
                        .setTimestampUs(100000)
                        .setData(ByteString.copyFrom(new byte[] {0, 0, 0, 1, 0x65})))
                .build());
        cases.put("task_frames", Envelope.newBuilder()
                .setTaskFrames(TaskFrames.newBuilder().setTaskId(42).setDisplayId(3))
                .build());
        cases.put("close_task", Envelope.newBuilder()
                .setCloseTask(CloseTask.newBuilder().setTaskId(42))
                .build());
        cases.put("request_task_frame", Envelope.newBuilder()
                .setRequestTaskFrame(RequestTaskFrame.newBuilder().setTaskId(42))
                .build());
        cases.put("display_size", Envelope.newBuilder()
                .setDisplaySize(DisplaySize.newBuilder().setWidth(4096).setHeight(4096))
                .build());
        cases.put("launch_app", Envelope.newBuilder()
                .setLaunchApp(LaunchApp.newBuilder().setPackageName("com.example.notes"))
                .build());
        cases.put("app_info", Envelope.newBuilder()
                .setAppInfo(AppInfo.newBuilder()
                        .setPackageName("com.example.notes")
                        .setLabel("Notes")
                        .setIconPng(ByteString.copyFrom(
                                new byte[] {(byte) 0x89, 'P', 'N', 'G', 0x0d, 0x0a, 0x1a, 0x0a})))
                .build());
        cases.put("pointer_event_mouse_secondary_down", Envelope.newBuilder()
                .setPointerEvent(PointerEvent.newBuilder()
                        .setTaskId(42)
                        .setAction(PointerAction.POINTER_ACTION_DOWN)
                        .setTool(PointerTool.POINTER_TOOL_MOUSE)
                        .setPointerId(0)
                        .setX(120.5f)
                        .setY(64.25f)
                        .setButtons(2)
                        .setPressure(1.0f))
                .build());
        cases.put("pointer_event_touch_move", Envelope.newBuilder()
                .setPointerEvent(PointerEvent.newBuilder()
                        .setTaskId(7)
                        .setAction(PointerAction.POINTER_ACTION_MOVE)
                        .setTool(PointerTool.POINTER_TOOL_TOUCH)
                        .setPointerId(3)
                        .setX(10.0f)
                        .setY(1023.75f)
                        .setPressure(0.5f))
                .build());
        cases.put("pointer_event_scroll", Envelope.newBuilder()
                .setPointerEvent(PointerEvent.newBuilder()
                        .setTaskId(42)
                        .setAction(PointerAction.POINTER_ACTION_SCROLL)
                        .setTool(PointerTool.POINTER_TOOL_MOUSE)
                        .setX(300.0f)
                        .setY(200.0f)
                        .setScrollX(0.5f)
                        .setScrollY(-1.0f))
                .build());
        cases.put("pointer_event_pen_hover", Envelope.newBuilder()
                .setPointerEvent(PointerEvent.newBuilder()
                        .setTaskId(42)
                        .setAction(PointerAction.POINTER_ACTION_HOVER_MOVE)
                        .setTool(PointerTool.POINTER_TOOL_PEN)
                        .setPointerId(1)
                        .setX(0.0f)
                        .setY(599.0f)
                        .setButtons(32))
                .build());
        cases.put("pointer_event_pen_tilt", Envelope.newBuilder()
                .setPointerEvent(PointerEvent.newBuilder()
                        .setTaskId(42)
                        .setAction(PointerAction.POINTER_ACTION_DOWN)
                        .setTool(PointerTool.POINTER_TOOL_PEN)
                        .setPointerId(1)
                        .setX(100.0f)
                        .setY(200.0f)
                        .setPressure(0.5f)
                        .setTiltX(30.0f)
                        .setTiltY(-45.0f))
                .build());
        cases.put("key_event_ctrl_a_down", Envelope.newBuilder()
                .setKeyEvent(KeyEvent.newBuilder()
                        .setTaskId(42)
                        .setAction(KeyAction.KEY_ACTION_DOWN)
                        .setKeyCode(29)
                        .setMetaState(0x3000)
                        .setEventTimeMs(123456))
                .build());
        cases.put("key_event_backspace_repeat", Envelope.newBuilder()
                .setKeyEvent(KeyEvent.newBuilder()
                        .setTaskId(42)
                        .setAction(KeyAction.KEY_ACTION_DOWN)
                        .setKeyCode(67)
                        .setRepeatCount(3)
                        .setEventTimeMs(500))
                .build());
        cases.put("key_event_canceled_up", Envelope.newBuilder()
                .setKeyEvent(KeyEvent.newBuilder()
                        .setTaskId(7)
                        .setAction(KeyAction.KEY_ACTION_UP)
                        .setKeyCode(66)
                        .setMetaState(0x100000)
                        .setEventTimeMs((int) 4294967000L)
                        .setCanceled(true))
                .build());
        cases.put("ime_composition_korean", Envelope.newBuilder()
                .setImeComposition(ImeComposition.newBuilder()
                        .setTaskId(42)
                        .setText("\ud55c")
                        .setCursor(1))
                .build());
        cases.put("ime_composition_removed", Envelope.newBuilder()
                .setImeComposition(ImeComposition.newBuilder()
                        .setTaskId(7))
                .build());
        cases.put("ime_commit_korean", Envelope.newBuilder()
                .setImeCommit(ImeCommit.newBuilder()
                        .setTaskId(42)
                        .setText("\ud55c\uae00"))
                .build());
        cases.put("ime_cursor", Envelope.newBuilder()
                .setImeCursor(ImeCursor.newBuilder()
                        .setTaskId(42)
                        .setCursor(Rect.newBuilder()
                                .setLeft(100)
                                .setTop(200)
                                .setRight(102)
                                .setBottom(240)))
                .build());
        cases.put("ime_editor_email", Envelope.newBuilder()
                .setImeEditor(ImeEditor.newBuilder()
                        .setTaskId(42)
                        .setKind(ImeInputKind.IME_INPUT_KIND_EMAIL)
                        .setText("한a")
                        .setTextStart(10)
                        .setSelectionStart(12)
                        .setSelectionEnd(12)
                        .setCompositionStart(10)
                        .setCompositionEnd(11))
                .build());
        cases.put("ime_editor_none", Envelope.newBuilder()
                .setImeEditor(ImeEditor.newBuilder()
                        .setTaskId(7)
                        .setKind(ImeInputKind.IME_INPUT_KIND_NONE))
                .build());
        cases.put("ime_set_selection", Envelope.newBuilder()
                .setImeSetSelection(ImeSetSelection.newBuilder()
                        .setTaskId(42)
                        .setStart(3)
                        .setEnd(7))
                .build());
        cases.put("ime_set_composing_region", Envelope.newBuilder()
                .setImeSetComposingRegion(ImeSetComposingRegion.newBuilder()
                        .setTaskId(42)
                        .setStart(0)
                        .setEnd(1))
                .build());
        cases.put("pointer_capture", Envelope.newBuilder()
                .setPointerCapture(PointerCapture.newBuilder()
                        .setTaskId(42)
                        .setCaptured(true))
                .build());
        cases.put("pointer_capture_released", Envelope.newBuilder()
                .setPointerCapture(PointerCapture.newBuilder().setTaskId(42))
                .build());
        cases.put("captured_pointer", Envelope.newBuilder()
                .setCapturedPointer(CapturedPointer.newBuilder()
                        .setTaskId(42)
                        .setDx(1.5f)
                        .setDy(-2.0f)
                        .setButtons(1)
                        .setScrollY(0.5f))
                .build());
        cases.put("screen_state_off", Envelope.newBuilder()
                .setScreenState(ScreenState.newBuilder().setOn(false))
                .build());
        cases.put("screen_state_on", Envelope.newBuilder()
                .setScreenState(ScreenState.newBuilder().setOn(true))
                .build());
        cases.put("power_state_on_battery", Envelope.newBuilder()
                .setPowerState(PowerState.newBuilder()
                        .setAcOnline(false)
                        .setBatteryPresent(true)
                        .setBatteryPercent(57)
                        .setCharging(false)
                        .setPowerSaver(true))
                .build());
        cases.put("power_hint_launch_mode", Envelope.newBuilder()
                .setPowerHint(PowerHint.newBuilder()
                        .setKind(PowerHintKind.POWER_HINT_KIND_MODE)
                        .setId(5)
                        .setEnabled(true))
                .build());
        cases.put("power_hint_interaction_boost", Envelope.newBuilder()
                .setPowerHint(PowerHint.newBuilder()
                        .setKind(PowerHintKind.POWER_HINT_KIND_BOOST)
                        .setId(0)
                        .setDurationMs(80))
                .build());
        cases.put("bluetooth_use_hal", Envelope.newBuilder()
                .setBluetoothUse(BluetoothUse.newBuilder()
                        .setHal(true))
                .build());
        cases.put("bluetooth_gatt_value", Envelope.newBuilder()
                .setBluetoothGattValue(BluetoothGattValue.newBuilder()
                        .setLink(1)
                        .setHandle(3)
                        .setValue(ByteString.copyFrom(new byte[] {0x57})))
                .build());
        cases.put("bluetooth_use_busy", Envelope.newBuilder()
                .setBluetoothUse(BluetoothUse.newBuilder().setRadio(true).setHal(true).setBusy(true))
                .build());
        cases.put("host_bluetooth_adapter_peripheral", Envelope.newBuilder()
                .setHostBluetoothAdapter(HostBluetoothAdapter.newBuilder()
                        .setRadio(BluetoothRadio.BLUETOOTH_RADIO_ON)
                        .setAddress(0x001122334455L)
                        .setPeripheral(true))
                .build());
        cases.put("bluetooth_connect_wait", Envelope.newBuilder()
                .setBluetoothConnect(BluetoothConnect.newBuilder()
                        .setRequestId(4)
                        .setAddress(0xC47C8D6A3301L)
                        .setAddressType(BluetoothAddressType.BLUETOOTH_ADDRESS_TYPE_RANDOM)
                        .setTransport(BluetoothTransport.BLUETOOTH_TRANSPORT_LE)
                        .setWait(true))
                .build());
        cases.put("bluetooth_connect_cancel", Envelope.newBuilder()
                .setBluetoothConnectCancel(BluetoothConnectCancel.newBuilder().setRequestId(4))
                .build());
        cases.put("bluetooth_advertise", Envelope.newBuilder()
                .setBluetoothAdvertise(BluetoothAdvertise.newBuilder()
                        .setOn(true)
                        .setConnectable(true)
                        .setScannable(true)
                        .setData(ByteString.copyFrom(new byte[] {2, 0x01, 0x06, 3, 0x03, 0x0D, 0x18}))
                        .setScanResponse(ByteString.copyFrom(new byte[] {5, 0x09, 'B', 'e', 'l', 't'}))
                        .setSet(1))
                .build());
        cases.put("bluetooth_serve", Envelope.newBuilder()
                .setBluetoothServe(BluetoothServe.newBuilder()
                        .addAttributes(BluetoothGattAttribute.newBuilder()
                                .setHandle(40)
                                .setKind(BluetoothGattKind.BLUETOOTH_GATT_KIND_PRIMARY_SERVICE)
                                .setUuid(bluetoothUuid(0x180D))
                                .setEndHandle(45))
                        .addAttributes(BluetoothGattAttribute.newBuilder()
                                .setHandle(41)
                                .setKind(BluetoothGattKind.BLUETOOTH_GATT_KIND_CHARACTERISTIC)
                                .setUuid(bluetoothUuid(0x2A37))
                                .setProperties(0x10)
                                .setValueHandle(42))
                        .addAttributes(BluetoothGattAttribute.newBuilder()
                                .setHandle(43)
                                .setKind(BluetoothGattKind.BLUETOOTH_GATT_KIND_DESCRIPTOR)
                                .setUuid(bluetoothUuid(0x2902))))
                .build());
        cases.put("bluetooth_central_request", Envelope.newBuilder()
                .setBluetoothCentralRequest(BluetoothCentralRequest.newBuilder()
                        .setRequestId(5)
                        .setCentral(0x5A1022334455L)
                        .setCentralType(BluetoothAddressType.BLUETOOTH_ADDRESS_TYPE_PUBLIC)
                        .setKind(BluetoothCentralRequestKind.BLUETOOTH_CENTRAL_REQUEST_KIND_WRITE)
                        .setHandle(42)
                        .setValue(ByteString.copyFrom(new byte[] {0x01, 0x02}))
                        .setMtu(185))
                .build());
        cases.put("bluetooth_central_request_subscribe", Envelope.newBuilder()
                .setBluetoothCentralRequest(BluetoothCentralRequest.newBuilder()
                        .setRequestId(6)
                        .setCentral(0x5A1022334455L)
                        .setCentralType(BluetoothAddressType.BLUETOOTH_ADDRESS_TYPE_PUBLIC)
                        .setKind(BluetoothCentralRequestKind.BLUETOOTH_CENTRAL_REQUEST_KIND_SUBSCRIBE)
                        .setHandle(42)
                        .setSubscription(2)
                        .setMtu(185))
                .build());
        cases.put("bluetooth_central_request_secured", Envelope.newBuilder()
                .setBluetoothCentralRequest(BluetoothCentralRequest.newBuilder()
                        .setRequestId(7)
                        .setCentral(0x5A1022334455L)
                        .setCentralType(BluetoothAddressType.BLUETOOTH_ADDRESS_TYPE_PUBLIC)
                        .setKind(BluetoothCentralRequestKind.BLUETOOTH_CENTRAL_REQUEST_KIND_READ)
                        .setHandle(47)
                        .setMtu(185)
                        .setSecurity(BluetoothLinkSecurity.BLUETOOTH_LINK_SECURITY_AUTHENTICATED))
                .build());
        cases.put("bluetooth_serve_permissions", Envelope.newBuilder()
                .setBluetoothServe(BluetoothServe.newBuilder()
                        .addAttributes(BluetoothGattAttribute.newBuilder()
                                .setHandle(46)
                                .setKind(BluetoothGattKind.BLUETOOTH_GATT_KIND_CHARACTERISTIC)
                                .setUuid(bluetoothUuid(0x2A29))
                                .setProperties(0x02)
                                .setValueHandle(47)
                                .setPermissions(0x02)))
                .build());
        cases.put("bluetooth_central_answer", Envelope.newBuilder()
                .setBluetoothCentralAnswer(BluetoothCentralAnswer.newBuilder()
                        .setRequestId(5)
                        .setAttError(0x0E)
                        .setValue(ByteString.copyFrom(new byte[] {0x00, 0x48})))
                .build());
        cases.put("bluetooth_central_gone", Envelope.newBuilder()
                .setBluetoothCentralGone(BluetoothCentralGone.newBuilder().setCentral(0x5A1022334455L))
                .build());
        cases.put("bluetooth_server_notify", Envelope.newBuilder()
                .setBluetoothServerNotify(BluetoothServerNotify.newBuilder()
                        .setRequestId(7)
                        .setCentral(0x5A1022334455L)
                        .setHandle(42)
                        .setValue(ByteString.copyFrom(new byte[] {0x00, 0x4B}))
                        .setIndication(true))
                .build());
        cases.put("bluetooth_server_notified", Envelope.newBuilder()
                .setBluetoothServerNotified(BluetoothServerNotified.newBuilder()
                        .setRequestId(7)
                        .setOutcome(BluetoothOutcome.BLUETOOTH_OUTCOME_OK))
                .build());
        cases.put("bluetooth_link_parameters", Envelope.newBuilder()
                .setBluetoothLinkParameters(BluetoothLinkParameters.newBuilder()
                        .setLink(9)
                        .setIntervalMax(12)
                        .setLatency(0)
                        .setTimeout(500))
                .build());
        cases.put("bluetooth_rfcomm_data", Envelope.newBuilder()
                .setBluetoothRfcommData(BluetoothRfcommData.newBuilder()
                        .setStream(2)
                        .setData(ByteString.copyFromUtf8("AT")))
                .build());
        cases.put("location_request_active", Envelope.newBuilder()
                .setLocationRequest(LocationRequest.newBuilder()
                        .setActive(true)
                        .setIntervalMs(1000))
                .build());
        cases.put("location_status_denied", Envelope.newBuilder()
                .setLocationStatus(LocationStatus.newBuilder()
                        .setAccess(LocationAccess.LOCATION_ACCESS_DENIED))
                .build());
        cases.put("location_fix", Envelope.newBuilder()
                .setLocationFix(LocationFix.newBuilder()
                        .setLatitudeDegrees(37.5)
                        .setLongitudeDegrees(127.0)
                        .setHorizontalAccuracyMeters(10.0f)
                        .setHasAltitude(true)
                        .setAltitudeMeters(50.0)
                        .setVerticalAccuracyMeters(3.0f)
                        .setHasSpeed(true)
                        .setSpeedMetersPerSecond(2.5f)
                        .setHasBearing(true)
                        .setBearingDegrees(90.0f)
                        .setUnixTimeMs(1700000000000L))
                .build());
        cases.put("device_idle", Envelope.newBuilder()
                .setDeviceIdle(DeviceIdle.newBuilder().setIdle(true))
                .build());
        cases.put("device_port_listening", Envelope.newBuilder()
                .setDevicePortListening(DevicePortListening.newBuilder().setPort(5572))
                .build());
        cases.put("power_off", Envelope.newBuilder()
                .setPowerOff(PowerOff.getDefaultInstance())
                .build());
        cases.put("power_off_at_once", Envelope.newBuilder()
                .setPowerOff(PowerOff.newBuilder().setAtOnce(true))
                .build());
        cases.put("clipboard_text", Envelope.newBuilder()
                .setClipboardText(ClipboardText.newBuilder().setText("hello \uc548\ub155"))
                .build());
        cases.put("clipboard_sharing_off", Envelope.newBuilder()
                .setClipboardSharing(ClipboardSharing.newBuilder().setOn(false))
                .build());
        cases.put("clipboard_image", Envelope.newBuilder()
                .setClipboardImage(ClipboardImage.newBuilder()
                        .setClipId(7)
                        .setSize(4)
                        .setOffset(0)
                        .setData(ByteString.copyFrom(new byte[] {(byte) 0x89, 0x50, 0x4e, 0x47})))
                .build());
        String chatKey = "0|com.example.chat|1|null|10100";
        cases.put("notification", Envelope.newBuilder()
                .setNotification(GuestNotification.newBuilder()
                        .setKey(chatKey)
                        .setPackageName("com.example.chat")
                        .setAppLabel("Chat")
                        .setTitle("Ann")
                        .setText("\uc548\ub155")
                        .setIconPng(com.google.protobuf.ByteString.copyFrom(
                                new byte[] {(byte) 0x89, 'P', 'N', 'G'}))
                        .setImportance(4)
                        .setHighPriority(true)
                        .setClearable(true)
                        .setWhenMillis(1700000000000L))
                .build());
        cases.put("notification_buttons", Envelope.newBuilder()
                .setNotification(GuestNotification.newBuilder()
                        .setKey(chatKey)
                        .setTitle("Ann")
                        .addButtons(NotificationButton.newBuilder()
                                .setTitle("Reply")
                                .setReply(true)
                                .setReplyLabel("Reply to Ann")
                                .addReplyChoices("Yes")
                                .setSemanticAction(1))
                        .addButtons(NotificationButton.newBuilder()
                                .setTitle("Delete")
                                .setSemanticAction(4)))
                .build());
        cases.put("notification_button_clicked", Envelope.newBuilder()
                .setNotificationButtonClicked(NotificationButtonClicked.newBuilder()
                        .setKey(chatKey)
                        .setButton(1)
                        .setTitle("Reply")
                        .setReplyText("안녕"))
                .build());
        cases.put("notification_removed", Envelope.newBuilder()
                .setNotificationRemoved(NotificationRemoved.newBuilder().setKey(chatKey))
                .build());
        cases.put("notification_clicked", Envelope.newBuilder()
                .setNotificationClicked(NotificationClicked.newBuilder().setKey(chatKey))
                .build());
        cases.put("notification_dismissed", Envelope.newBuilder()
                .setNotificationDismissed(NotificationDismissed.newBuilder().setKey(chatKey))
                .build());
        cases.put("agent_connected", Envelope.newBuilder()
                .setAgentConnected(AgentConnected.getDefaultInstance())
                .build());
        cases.put("install_apk", Envelope.newBuilder()
                .setInstallApk(InstallApk.newBuilder().setTransferId(3).setName("notes.apk").setSize(1000))
                .build());
        cases.put("install_apk_split", Envelope.newBuilder()
                .setInstallApk(InstallApk.newBuilder().setTransferId(4).setName("notes.xapk").setSize(13)
                        .addParts(InstallPart.newBuilder().setName("base.apk").setSize(10))
                        .addParts(InstallPart.newBuilder().setName("main.1.com.example.notes.obb").setSize(3).setObb(true)))
                .build());
        cases.put("apk_chunk", Envelope.newBuilder()
                .setApkChunk(ApkChunk.newBuilder().setTransferId(3).setOffset(131072)
                        .setData(com.google.protobuf.ByteString.copyFrom(new byte[] {1, 2, 3})))
                .build());
        cases.put("cancel_install", Envelope.newBuilder()
                .setCancelInstall(CancelInstall.newBuilder().setTransferId(3))
                .build());
        cases.put("install_progress", Envelope.newBuilder()
                .setInstallProgress(InstallProgress.newBuilder().setTransferId(3).setReceived(131072))
                .build());
        cases.put("query_package", Envelope.newBuilder()
                .setQueryPackage(QueryPackage.newBuilder().setRequestId(7).setPackageName("com.example.notes"))
                .build());
        cases.put("uninstall_app", Envelope.newBuilder()
                .setUninstallApp(UninstallApp.newBuilder().setRequestId(7).setPackageName("com.example.notes"))
                .build());
        cases.put("uninstall_result", Envelope.newBuilder()
                .setUninstallResult(UninstallResult.newBuilder().setRequestId(7).setPackageName("com.example.notes")
                        .setStatus(UninstallStatus.UNINSTALL_STATUS_SYSTEM_APP).setMessage("system"))
                .build());
        cases.put("package_state_installed", Envelope.newBuilder()
                .setPackageState(PackageState.newBuilder().setRequestId(7).setInstalled(true)
                        .setVersionCode(42).setVersionName("1.2")
                        .addSignerSha256(ByteString.copyFrom(bytes(0x00, 32))))
                .build());
        cases.put("install_result_success", Envelope.newBuilder()
                .setInstallResult(InstallResult.newBuilder().setTransferId(3)
                        .setStatus(InstallStatus.INSTALL_STATUS_SUCCESS).setPackageName("com.example.notes"))
                .build());
        cases.put("install_result_conflicting_signature", Envelope.newBuilder()
                .setInstallResult(InstallResult.newBuilder().setTransferId(3)
                        .setStatus(InstallStatus.INSTALL_STATUS_CONFLICTING_SIGNATURE)
                        .setPackageName("com.example.notes")
                        .setMessage("INSTALL_FAILED_UPDATE_INCOMPATIBLE"))
                .build());
        cases.put("guest_boot", Envelope.newBuilder()
                .setGuestBoot(GuestBoot.newBuilder().setBootCompleted(true).setAgentConnected(true))
                .build());
        cases.put("guest_disk_space_query", Envelope.newBuilder()
                .setGuestDiskSpaceQuery(GuestDiskSpaceQuery.getDefaultInstance())
                .build());
        cases.put("guest_disk_space", Envelope.newBuilder()
                .setGuestDiskSpace(GuestDiskSpace.newBuilder().setTotalBytes(1L << 40)
                        .setFreeBytes(500L << 30)
                        .setUnwrittenBytes(64L << 20).setUsedBytes(12L << 30))
                .build());
        cases.put("guest_disk_space_error", Envelope.newBuilder()
                .setGuestDiskSpace(GuestDiskSpace.newBuilder()
                        .setError("/data could not be read: Permission denied"))
                .build());
        cases.put("guest_disk_room", Envelope.newBuilder()
                .setGuestDiskRoom(GuestDiskRoom.newBuilder().setVolumeBytes(1L << 40)
                        .setRoomBytes(300L << 30).setGrowBelowBytes(4L << 30)
                        .setGrowStepBytes(64L << 30))
                .build());
        cases.put("clock_probe", Envelope.newBuilder()
                .setClockProbe(ClockProbe.newBuilder().setHostSentNs(1_234_567_890_123L))
                .build());
        cases.put("clock_answer", Envelope.newBuilder()
                .setClockAnswer(ClockAnswer.newBuilder()
                        .setHostSentNs(1_234_567_890_123L)
                        .setGuestMonoNs(987_654_321_098L))
                .build());
        cases.put("hello_rejected_authentication", Envelope.newBuilder()
                .setHelloRejected(HelloRejected.newBuilder()
                        .setReason(RejectReason.REJECT_REASON_AUTHENTICATION_FAILED)
                        .setDetail("no proof"))
                .build());
        cases.put("request_guest_memory", Envelope.newBuilder()
                .setRequestGuestMemory(RequestGuestMemory.getDefaultInstance())
                .build());
        cases.put("guest_memory", Envelope.newBuilder()
                .setGuestMemory(GuestMemory.newBuilder()
                        .setMemTotalKb(4015356)
                        .setCachedKb(1503112)
                        .setZramUsedKb(30720)
                        .setTotalPssKb(330000)
                        .addTopProcesses(ProcessMemory.newBuilder()
                                .setPid(500)
                                .setName("system")
                                .setPssKb(180000)
                                .setSwapPssKb(1000)))
                .build());
        cases.put("open_link", Envelope.newBuilder()
                .setOpenLink(OpenLink.newBuilder().setUrl("https://example.com/"))
                .build());
        cases.put("link_handling", Envelope.newBuilder()
                .setLinkHandling(LinkHandling.newBuilder().setInGuest(true))
                .build());
        cases.put("drag_offer", Envelope.newBuilder()
                .setDragOffer(DragOffer.newBuilder()
                        .setRequestId(7)
                        .setDragId(2)
                        .addItems(DragItem.newBuilder()
                                .setName("a.txt")
                                .setSize(5)
                                .setSizeKnown(true)
                                .setMimeType("text/plain"))
                        .addItems(DragItem.newBuilder()
                                .setIsText(true)
                                .setText("hi")))
                .build());
        cases.put("drag_read", Envelope.newBuilder()
                .setDragRead(DragRead.newBuilder()
                        .setRequestId(7)
                        .setDragId(2)
                        .setItem(1)
                        .setOffset(65536)
                        .setLength(65536))
                .build());
        cases.put("open_file", Envelope.newBuilder()
                .setOpenFile(OpenFile.newBuilder()
                        .setTransferId(3)
                        .setName("photo.jpg")
                        .setSize(1000)
                        .setAction(FileAction.FILE_ACTION_SEND))
                .build());
        cases.put("file_chunk", Envelope.newBuilder()
                .setFileChunk(FileChunk.newBuilder()
                        .setTransferId(3)
                        .setOffset(131072)
                        .setData(ByteString.copyFrom(new byte[] {1, 2, 3})))
                .build());
        cases.put("file_progress", Envelope.newBuilder()
                .setFileProgress(FileProgress.newBuilder()
                        .setTransferId(3)
                        .setReceived(1000)
                        .setError("storage is full"))
                .build());
        cases.put("accessibility_watch_on", Envelope.newBuilder()
                .setAccessibilityWatch(AccessibilityWatch.newBuilder().setTaskId(42).setOn(true))
                .build());
        cases.put("accessibility_watch_off", Envelope.newBuilder()
                .setAccessibilityWatch(AccessibilityWatch.newBuilder().setTaskId(42))
                .build());
        cases.put("accessibility_announcement", Envelope.newBuilder()
                .setAccessibilityAnnouncement(AccessibilityAnnouncement.newBuilder()
                        .setTaskId(42).setText("Saved").setToast(true))
                .build());
        cases.put("accessibility_listening", Envelope.newBuilder()
                .setAccessibilityListening(AccessibilityListening.newBuilder().setTaskId(42).setListening(true))
                .build());
        cases.put("accessibility_set_selection", Envelope.newBuilder()
                .setAccessibilityAction(AccessibilityAction.newBuilder()
                        .setTaskId(42)
                        .setEpoch(1)
                        .setNodeId(2)
                        .setAction(NodeAction.NODE_ACTION_SET_SELECTION)
                        .setRequestId(8)
                        .setSelectionStart(3)
                        .setSelectionEnd(5))
                .build());
        cases.put("accessibility_tree_text", Envelope.newBuilder()
                .setAccessibilityTree(AccessibilityTree.newBuilder()
                        .setTaskId(42)
                        .setEpoch(1)
                        .addRootIds(1)
                        .addNodes(AccessibilityNode.newBuilder()
                                .setId(2)
                                .setClassName("android.widget.EditText")
                                .setText("hi")
                                .setEditable(true)
                                .setAccessibilityFocused(true)
                                .setTextSelectionStart(1)
                                .setTextSelectionEnd(2)
                                .setHasTextSelection(true))
                        .setFocusedId(2)
                        .setAccessibilityFocusedId(2))
                .build());
        cases.put("accessibility_tree_full", Envelope.newBuilder()
                .setAccessibilityTree(AccessibilityTree.newBuilder()
                        .setTaskId(42)
                        .setEpoch(1)
                        .setFull(true)
                        .addRootIds(1)
                        .addNodes(AccessibilityNode.newBuilder()
                                .setId(1)
                                .addChildIds(2)
                                .addChildIds(3)
                                .setClassName("android.widget.FrameLayout")
                                .setBounds(Rect.newBuilder().setLeft(0).setTop(0).setRight(400).setBottom(600))
                                .setEnabled(true))
                        .addNodes(AccessibilityNode.newBuilder()
                                .setId(2)
                                .setClassName("android.widget.TextView")
                                .setText("Network & internet")
                                .setBounds(Rect.newBuilder().setLeft(0).setTop(0).setRight(400).setBottom(80))
                                .setEnabled(true)
                                .setClickable(true)
                                .addActions(NodeAction.NODE_ACTION_CLICK)
                                .addActions(NodeAction.NODE_ACTION_ACCESSIBILITY_FOCUS))
                        .addNodes(AccessibilityNode.newBuilder()
                                .setId(3)
                                .setClassName("android.widget.SeekBar")
                                .setContentDescription("Volume")
                                .setBounds(Rect.newBuilder().setLeft(16).setTop(100).setRight(384).setBottom(140))
                                .setEnabled(true)
                                .setFocusable(true)
                                .setRange(NodeRange.newBuilder().setMin(0f).setMax(100f).setCurrent(50f))
                                .addActions(NodeAction.NODE_ACTION_SCROLL_FORWARD)
                                .addActions(NodeAction.NODE_ACTION_SCROLL_BACKWARD)
                                .setStateDescription("50 percent"))
                        .setFocusedId(3))
                .build());
        cases.put("accessibility_tree_delta", Envelope.newBuilder()
                .setAccessibilityTree(AccessibilityTree.newBuilder()
                        .setTaskId(42)
                        .setEpoch(1)
                        .addRootIds(1)
                        .addNodes(AccessibilityNode.newBuilder()
                                .setId(2)
                                .setClassName("android.widget.EditText")
                                .setText("Wi-Fi")
                                .setHint("Name")
                                .setViewId("com.android.settings:id/title")
                                .setBounds(Rect.newBuilder().setLeft(0).setTop(0).setRight(400).setBottom(80))
                                .setCheckable(true)
                                .setChecked(true)
                                .setSelected(true)
                                .setEnabled(true)
                                .setFocusable(true)
                                .setFocused(true)
                                .setScrollable(true)
                                .setClickable(true)
                                .setLongClickable(true)
                                .setEditable(true)
                                .setPassword(true)
                                .setHeading(true)
                                .addActions(NodeAction.NODE_ACTION_CLICK)
                                .addActions(NodeAction.NODE_ACTION_LONG_CLICK)
                                .addActions(NodeAction.NODE_ACTION_SET_TEXT)
                                .addActions(NodeAction.NODE_ACTION_FOCUS)
                                .addActions(NodeAction.NODE_ACTION_SELECT))
                        .addRemovedIds(3))
                .build());
        cases.put("accessibility_action", Envelope.newBuilder()
                .setAccessibilityAction(AccessibilityAction.newBuilder()
                        .setTaskId(42)
                        .setEpoch(1)
                        .setNodeId(2)
                        .setAction(NodeAction.NODE_ACTION_SET_TEXT)
                        .setText("hello")
                        .setRequestId(7))
                .build());
        cases.put("accessibility_action_result", Envelope.newBuilder()
                .setAccessibilityActionResult(AccessibilityActionResult.newBuilder()
                        .setTaskId(42)
                        .setRequestId(7)
                        .setDone(false)
                        .setError("the node is gone"))
                .build());
        cases.put("log_stream_on", Envelope.newBuilder()
                .setLogStream(LogStream.newBuilder()
                        .setOn(true).setBuffers(50).setMinPriority(4).setTail(500))
                .build());
        cases.put("log_stream_off", Envelope.newBuilder()
                .setLogStream(LogStream.getDefaultInstance())
                .build());
        cases.put("log_dump", Envelope.newBuilder()
                .setLogDump(LogDump.newBuilder().setRequestId(7).setBuffers(50).setMinPriority(2))
                .build());
        cases.put("log_records", Envelope.newBuilder()
                .setLogRecords(LogRecords.newBuilder()
                        .addRecords(LogRecord.newBuilder()
                                .setBuffer(LogBuffer.LOG_BUFFER_MAIN)
                                .setPriority(4)
                                .setTimeNs(1_700_000_000_123_456_789L)
                                .setPid(1234)
                                .setTid(1240)
                                .setUid(1000)
                                .setTag("ActivityManager")
                                .setMessage("Start proc 1234"))
                        .addRecords(LogRecord.newBuilder().setDropped(12)))
                .build());
        cases.put("log_records_dump_end", Envelope.newBuilder()
                .setLogRecords(LogRecords.newBuilder().setRequestId(7).setEnd(true))
                .build());
        cases.put("collect_diagnostics", Envelope.newBuilder()
                .setCollectDiagnostics(CollectDiagnostics.newBuilder().setRequestId(3))
                .build());
        cases.put("diagnostics_file", Envelope.newBuilder()
                .setDiagnosticsFile(DiagnosticsFile.newBuilder()
                        .setRequestId(3)
                        .setName("android/pstore/console-ramoops-0")
                        .setData(com.google.protobuf.ByteString.copyFromUtf8("boot"))
                        .setLast(true))
                .build());
        cases.put("diagnostics_done", Envelope.newBuilder()
                .setDiagnosticsDone(DiagnosticsDone.newBuilder()
                        .setRequestId(3)
                        .setError("the agent did not answer"))
                .build());
        cases.put("print_document", Envelope.newBuilder()
                .setPrintDocument(PrintDocument.newBuilder()
                        .setJobId(5)
                        .setLayoutId(2)
                        .setSize(1000)
                        .setPageCount(3)
                        .addWritten(PrintPageRange.newBuilder().setFirst(3).setLast(3)))
                .build());
        cases.put("print_job", Envelope.newBuilder()
                .setPrintJob(PrintJob.newBuilder()
                        .setJobId(5)
                        .setPackageName("com.example.docs")
                        .setAppLabel("Docs")
                        .setDocumentName("Report"))
                .build());
        cases.put("print_job_chunk", Envelope.newBuilder()
                .setPrintJobChunk(PrintJobChunk.newBuilder()
                        .setJobId(5)
                        .setOffset(262144)
                        .setData(ByteString.copyFrom(new byte[] {1, 2, 3}))
                        .setLayoutId(2))
                .build());
        cases.put("print_layout", Envelope.newBuilder()
                .setPrintLayout(PrintLayout.newBuilder()
                        .setJobId(5)
                        .setLayoutId(2)
                        .setMediaWidthMils(8268)
                        .setMediaHeightMils(11693)
                        .setLandscape(true)
                        .setColor(true)
                        .setDuplex(PrintDuplex.PRINT_DUPLEX_LONG_EDGE)
                        .setDpi(300)
                        .setPreview(true)
                        .addPages(PrintPageRange.newBuilder().setFirst(0).setLast(1))
                        .addPages(PrintPageRange.newBuilder().setFirst(3).setLast(3)))
                .build());
        cases.put("print_document_in_slot", Envelope.newBuilder()
                .setPrintDocument(PrintDocument.newBuilder()
                        .setJobId(5)
                        .setLayoutId(2)
                        .setSize(1000)
                        .setPageCount(3)
                        .setInSlot(true))
                .build());
        cases.put("print_layout_slot", Envelope.newBuilder()
                .setPrintLayout(PrintLayout.newBuilder()
                        .setJobId(5)
                        .setLayoutId(2)
                        .setMediaWidthMils(8268)
                        .setMediaHeightMils(11693)
                        .setColor(true)
                        .setDpi(300)
                        .setRegionId(0x1122334455667788L)
                        .setSlotOffset(65536)
                        .setSlotLength(4194304))
                .build());
        cases.put("print_layout_failed", Envelope.newBuilder()
                .setPrintLayoutFailed(PrintLayoutFailed.newBuilder()
                        .setJobId(5)
                        .setLayoutId(2)
                        .setMessage("the app failed"))
                .build());
        cases.put("print_job_cancel", Envelope.newBuilder()
                .setPrintJobCancel(PrintJobCancel.newBuilder().setJobId(5))
                .build());
        cases.put("print_job_result", Envelope.newBuilder()
                .setPrintJobResult(PrintJobResult.newBuilder()
                        .setJobId(5)
                        .setOutcome(PrintOutcome.PRINT_OUTCOME_FAILED)
                        .setMessage("out of paper"))
                .build());
        cases.put("speak_text", Envelope.newBuilder()
                .setSpeakText(SpeakText.newBuilder()
                        .setRequestId(3)
                        .setText("hello")
                        .setVoiceId("aria")
                        .setLanguageTag("en-US")
                        .setRate(1.5f)
                        .setPitch(0.8f))
                .build());
        cases.put("speech_audio", Envelope.newBuilder()
                .setSpeechAudio(SpeechAudio.newBuilder()
                        .setRequestId(3)
                        .setSampleRateHz(24000)
                        .setChannelCount(1)
                        .setPcm(ByteString.copyFrom(new byte[] {1, 0, 2, 0})))
                .build());
        cases.put("recognition_event", Envelope.newBuilder()
                .setRecognitionEvent(RecognitionEvent.newBuilder()
                        .setRequestId(9)
                        .setKind(RecognitionEventKind.RECOGNITION_EVENT_KIND_FINAL)
                        .addTexts("hello world")
                        .addConfidences(0.9f))
                .build());
        cases.put("spelling_result", Envelope.newBuilder()
                .setSpellingResult(SpellingResult.newBuilder()
                        .setRequestId(5)
                        .addTexts(SpellingText.newBuilder()
                                .addMistakes(SpellingMistake.newBuilder()
                                        .setStart(6)
                                        .setLength(3)
                                        .addSuggestions("the")
                                        .setRecommended(true)))
                        .setSupported(true))
                .build());
        cases.put("sensor_list", Envelope.newBuilder()
                .setSensorList(SensorList.newBuilder()
                        .addSensors(SensorDescription.newBuilder()
                                .setKind(SensorKind.SENSOR_KIND_GYROSCOPE)
                                .setName("Gyro")
                                .setMaxRange(2.0f)
                                .setMinIntervalUs(16000)))
                .build());
        cases.put("sensor_activate", Envelope.newBuilder()
                .setSensorActivate(SensorActivate.newBuilder()
                        .setKind(SensorKind.SENSOR_KIND_ACCELEROMETER)
                        .setEnabled(true)
                        .setIntervalUs(20000))
                .build());
        cases.put("sensor_readings", Envelope.newBuilder()
                .setSensorReadings(SensorReadings.newBuilder()
                        .addReadings(SensorReading.newBuilder()
                                .setKind(SensorKind.SENSOR_KIND_LIGHT)
                                .setTimestampUs(1000)
                                .addValues(2.5f)))
                .build());
        cases.put("sensor_list_more_kinds", Envelope.newBuilder()
                .setSensorList(SensorList.newBuilder()
                        .addSensors(SensorDescription.newBuilder()
                                .setKind(SensorKind.SENSOR_KIND_MAGNETIC_FIELD)
                                .setName("Magnetometer")
                                .setMaxRange(4912.0f)
                                .setResolution(0.15f)
                                .setMinIntervalUs(20000))
                        .addSensors(SensorDescription.newBuilder()
                                .setKind(SensorKind.SENSOR_KIND_PRESSURE)
                                .setName("Barometer")
                                .setMaxRange(1100.0f)
                                .setMinIntervalUs(100000))
                        .addSensors(SensorDescription.newBuilder()
                                .setKind(SensorKind.SENSOR_KIND_PROXIMITY)
                                .setName("Proximity")
                                .setMaxRange(5.0f))
                        .addSensors(SensorDescription.newBuilder()
                                .setKind(SensorKind.SENSOR_KIND_HINGE_ANGLE)
                                .setName("Hinge")
                                .setMaxRange(360.0f)
                                .setResolution(1.0f)))
                .build());
        cases.put("sensor_activate_hinge_angle", Envelope.newBuilder()
                .setSensorActivate(SensorActivate.newBuilder()
                        .setKind(SensorKind.SENSOR_KIND_HINGE_ANGLE)
                        .setEnabled(true)
                        .setIntervalUs(100000))
                .build());
        cases.put("sensor_readings_more_kinds", Envelope.newBuilder()
                .setSensorReadings(SensorReadings.newBuilder()
                        .addReadings(SensorReading.newBuilder()
                                .setKind(SensorKind.SENSOR_KIND_MAGNETIC_FIELD)
                                .setTimestampUs(1000)
                                .addValues(12.5f)
                                .addValues(-20.0f)
                                .addValues(-40.25f)
                                .addValues(2.0f))
                        .addReadings(SensorReading.newBuilder()
                                .setKind(SensorKind.SENSOR_KIND_PRESSURE)
                                .setTimestampUs(1000)
                                .addValues(1013.25f))
                        .addReadings(SensorReading.newBuilder()
                                .setKind(SensorKind.SENSOR_KIND_PROXIMITY)
                                .setTimestampUs(2000)
                                .addValues(0.0f))
                        .addReadings(SensorReading.newBuilder()
                                .setKind(SensorKind.SENSOR_KIND_HINGE_ANGLE)
                                .setTimestampUs(3000)
                                .addValues(135.0f)))
                .build());
        WidgetProvider clock = WidgetProvider.newBuilder()
                .setProvider("com.example.clock/.ClockWidget")
                .setPackageName("com.example.clock")
                .setLabel("Clock")
                .setPreviewPng(ByteString.copyFrom(new byte[] {(byte) 0x89, 'P', 'N', 'G'}))
                .setMinWidthDp(110)
                .setMinHeightDp(40)
                .setDefaultWidthDp(180)
                .setDefaultHeightDp(110)
                .setResizeMode(3)
                .build();
        cases.put("list_widget_providers", Envelope.newBuilder()
                .setListWidgetProviders(ListWidgetProviders.newBuilder().setRequestId(7))
                .build());
        cases.put("widget_providers", Envelope.newBuilder()
                .setWidgetProviders(WidgetProviders.newBuilder()
                        .setRequestId(7)
                        .addProviders(clock)
                        .setComplete(true))
                .build());
        cases.put("add_widget", Envelope.newBuilder()
                .setAddWidget(AddWidget.newBuilder()
                        .setRequestId(8)
                        .setProvider("com.example.clock/.ClockWidget"))
                .build());
        cases.put("widget_added", Envelope.newBuilder()
                .setWidgetAdded(WidgetAdded.newBuilder().setRequestId(8).setWidgetId(12))
                .build());
        cases.put("widget_added_refused", Envelope.newBuilder()
                .setWidgetAdded(WidgetAdded.newBuilder()
                        .setRequestId(9)
                        .setError("the user canceled the widget's setup"))
                .build());
        cases.put("widget_updated", Envelope.newBuilder()
                .setWidgetUpdated(WidgetUpdated.newBuilder().setWidgetId(12).setProvider(clock))
                .build());
        cases.put("widget_list", Envelope.newBuilder()
                .setWidgetList(WidgetList.newBuilder().addWidgetIds(12).addWidgetIds(15))
                .build());
        cases.put("remove_widget", Envelope.newBuilder()
                .setRemoveWidget(RemoveWidget.newBuilder().setWidgetId(12))
                .build());
        cases.put("resize_widget", Envelope.newBuilder()
                .setResizeWidget(ResizeWidget.newBuilder()
                        .setWidgetId(12)
                        .setWidth(360)
                        .setHeight(220)
                        .setDensityDpi(240)
                        .setWidthDp(240)
                        .setHeightDp(146))
                .build());
        cases.put("widget_frame", Envelope.newBuilder()
                .setWidgetFrame(WidgetFrame.newBuilder()
                        .setWidgetId(12)
                        .setWidth(2)
                        .setHeight(1)
                        .setPng(ByteString.copyFrom(new byte[] {(byte) 0x89, 'P', 'N', 'G'})))
                .build());
        cases.put("widget_pointer", Envelope.newBuilder()
                .setWidgetPointer(WidgetPointer.newBuilder()
                        .setWidgetId(12)
                        .setAction(PointerAction.POINTER_ACTION_DOWN)
                        .setX(10.5f)
                        .setY(20.25f))
                .build());
        cases.put("widget_reconfigure", Envelope.newBuilder()
                .setReconfigureWidget(ReconfigureWidget.newBuilder()
                        .setRequestId(7)
                        .setWidgetId(12))
                .build());
        cases.put("widget_reconfigured", Envelope.newBuilder()
                .setWidgetReconfigured(WidgetReconfigured.newBuilder()
                        .setRequestId(7)
                        .setWidgetId(12)
                        .setFinished(true))
                .build());
        return cases;
    }

    private static Map<String, byte[]> readVectors(Path file) throws Exception {
        Map<String, byte[]> vectors = new TreeMap<>();
        for (String line : Files.readAllLines(file, StandardCharsets.UTF_8)) {
            if (line.isBlank() || line.startsWith("#")) continue;
            String[] parts = line.trim().split("\\s+");
            String hex = parts.length > 1 ? parts[1] : "-";
            vectors.put(parts[0], hex.equals("-") ? new byte[0] : fromHex(hex));
        }
        return vectors;
    }

    private static byte[] fromHex(String hex) {
        byte[] bytes = new byte[hex.length() / 2];
        for (int i = 0; i < bytes.length; i++) {
            bytes[i] = (byte) Integer.parseInt(hex.substring(2 * i, 2 * i + 2), 16);
        }
        return bytes;
    }

    private static String toHex(byte[] bytes) {
        StringBuilder text = new StringBuilder();
        for (byte b : bytes) text.append(String.format("%02x", b & 0xff));
        return text.toString();
    }

    private static void check(boolean ok, String what) {
        if (!ok) failures.add(what);
    }

    static void pr2_the_java_codec_encodes_every_vector_byte_for_byte(Map<String, byte[]> vectors) {
        check(vectors.keySet().equals(cases().keySet()),
                "the vector file lists " + vectors.keySet() + " but the cases are " + cases().keySet());
        for (Map.Entry<String, Envelope> c : cases().entrySet()) {
            byte[] expected = vectors.get(c.getKey());
            byte[] actual = c.getValue().toByteArray();
            check(expected != null && Arrays.equals(expected, actual),
                    "encoding " + c.getKey() + ": got " + toHex(actual)
                            + ", expected " + (expected == null ? "nothing" : toHex(expected)));
        }
    }

    static void pr2_the_java_codec_decodes_every_vector_to_the_same_message(Map<String, byte[]> vectors)
            throws Exception {
        for (Map.Entry<String, Envelope> c : cases().entrySet()) {
            byte[] bytes = vectors.get(c.getKey());
            if (bytes == null) continue;
            check(Envelope.parseFrom(bytes).equals(c.getValue()), "decoding " + c.getKey());
        }
    }

    static void pr2_the_java_code_carries_the_shared_schema_hash(Path protocol) throws Exception {
        String shared = Files.readString(protocol.resolve("schema.sha256"), StandardCharsets.UTF_8).trim();
        check(ControlSchema.SCHEMA_HASH_HEX.equals(shared),
                "ControlSchema.SCHEMA_HASH_HEX is " + ControlSchema.SCHEMA_HASH_HEX
                        + " but schema.sha256 is " + shared + "; regenerate with dsa-protocol-codegen");
    }

    public static void main(String[] args) throws Exception {
        Path protocol = Path.of(args[0]);
        Map<String, byte[]> vectors = readVectors(protocol.resolve("vectors/control.vectors"));
        pr2_the_java_codec_encodes_every_vector_byte_for_byte(vectors);
        pr2_the_java_codec_decodes_every_vector_to_the_same_message(vectors);
        pr2_the_java_code_carries_the_shared_schema_hash(protocol);
        if (!failures.isEmpty()) {
            failures.forEach(f -> System.err.println("FAILED: " + f));
            System.exit(1);
        }
        System.out.println("java vectors: " + cases().size() + " cases passed");
    }
}
