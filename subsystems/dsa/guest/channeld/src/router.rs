//! Who gets which frame: the daemon's routing between the host and the guest's own users of
//! the channel.
//!
//! - A frame from the host goes to every live listener. The host's last `DisplaySize` is also
//!   told to a listener that subscribes later, such as a restarted hwcomposer, which starts
//!   at the size Android booted with.
//! - A frame a guest client sends goes to the host. A task's bounds or its end
//!   (`TaskUpdated`, `TaskRemoved`) also go to every listener in the other guest processes,
//!   because the hwcomposer groups layers by the task bounds the agent reports.
//! - A listener whose process has died is dropped. When it was the agent's, every task it
//!   reported ends: the host and the listeners are told `TaskRemoved` for each.
//! - The daemon keeps the latest state of each live task (its `TaskUpdated` and its
//!   `TaskFrames`) and the latest `AppInfo` of each app with a live task. A listener that
//!   subscribes later, such as a restarted hwcomposer, is told the tasks already there, and
//!   the host each time it connects again is told the apps and then the tasks, since a client
//!   sends them only when they change.
//! - The daemon keeps the host's latest `PowerState`, which a listener that subscribes later,
//!   such as a restarted health HAL, is told first, and each power mode the power HAL has on
//!   (`PowerHint`), which the host is told each time it connects again.
//! - The daemon keeps the `LocationRequest` of each process that wants a location (the GNSS
//!   HAL, and the agent as the network location provider) and tells the host what they want
//!   together: a location while any of them wants one, as often as the most frequent asks.
//!   The host is told again each time it connects. When a process that wants a location
//!   dies, the host is told what the others still want, and that none is wanted once none
//!   of them is left, so it stops its location service.
//! - The daemon keeps what each process uses of Bluetooth (`BluetoothUse`: the agent while an
//!   app uses Bluetooth, the Bluetooth HAL while Android's stack runs and whether it holds
//!   something for an app) and tells the host what they use together, again each time it
//!   connects, and again when a process that used it dies, so the host lets go of its
//!   Bluetooth once nothing uses it. The agent hears the same each time it changes, and when
//!   it connects even if nothing uses Bluetooth, so it learns from the HAL when the stack
//!   holds something and knows when it does not; no other process reads it. A daemon that
//!   starts while the HAL runs does not know what the stack holds until the HAL says it (the
//!   HAL does each time it subscribes) or dies, so until then the agent hears nothing of
//!   Bluetooth ([`Router::bluetooth_hal_running`]). The host's
//!   Bluetooth messages go only to the processes that use Bluetooth, not to every listener:
//!   they carry a device's data, which nothing else in the guest reads.
//! - The agent says it is there (`AgentConnected`); that stops here. The host hears how far the
//!   guest has got (`GuestBoot`) each time it connects and on each change: whether Android has
//!   finished booting, and whether the agent is connected, which ends when its process dies.
//!   Only the agent may say so: the platform gives the router a check for the caller, and
//!   [`agent_caller`] is the rule it applies to what binder and the kernel say of the caller.
//!
//! - The host's `DeveloperMode` goes to the platform's developer mode switch
//!   ([`Router::on_developer_mode`]), which has init start or stop adbd, and then to the agent,
//!   which has Android's own adb setting agree. A guest boots with it off; the host says when it
//!   is on.
//! - The host's `AdbKey` stops here: init puts the user's adb key where adbd finds it
//!   ([`Router::on_adb_key`]), and the host hears when it is there.
//! - The host's `DevicePortListening` stops here: it goes to the platform's count of the
//!   host's device ports ([`Router::on_device_port`]), which the guest's HALs wait on.
//!   The number of the host's file view goes to the switch that has init start the server of
//!   Android's files again ([`Router::on_file_view`]) instead.
//! - The host's `PowerOff` goes to the agent alone, which has Android shut down. With
//!   `at_once`, while no agent is connected, and when the agent that was told goes away, the
//!   platform's switch ([`Router::on_power_off`]) has init power the guest off instead.
//! - The host's `FileSharing` goes to the platform's file sharing switch
//!   ([`Router::on_file_sharing`]), which has init mount or take away the host's folders, and
//!   on to the listeners too: the agent has the media scanner look at the folders.
//! - The host's `HostCertificates` goes to the platform's certificate installer
//!   ([`Router::on_host_certificates`]), which adds the roots the host names to Android's
//!   system certificates and takes away those it no longer names. It goes on to the listeners
//!   only where that changed what a running process may have looked up: the agent has every
//!   one forget its trust anchors then, once the folders already say what the host said. The
//!   host says its certificates at each connection, and nearly always nothing changed.
//! - The host's ARM translation and Google apps messages stop here as well, and so do its
//!   reads of an add-on image an older host left on the user's disk: the daemon looks after
//!   those images ([`Router::on_arm_translation`], [`Router::on_gapps`]) and answers each one.
//! - So do the host's game controllers: each becomes a gamepad device of the daemon's
//!   ([`Router::on_gamepads`]), whose rumble goes back to the host.
//! - The host's key map touches come from the agent alone ([`Router::key_map_touch`]) and go
//!   to the daemon's key map touchscreen ([`Router::on_key_map_touches`]), a device of its own.
//!   When the host goes away, or the agent does, every key map touch still down is called off.
//! - The host's mouse comes from the agent alone as well ([`Router::mouse`]) and goes to the
//!   guest's mouse ([`Router::on_guest_mouse`]). When the host goes away, or the agent does,
//!   every button still down is released.
//! - The diagnostics the agent gathers go to the log port ([`Router::divert_diagnostics`]),
//!   never on the control channel, and only the agent may send them. The guest's log is the
//!   daemon's own to send; no client may.
//! - What the host says of its modem, the user's text messages above all, goes to the radio HAL
//!   alone, and no other process may send or answer for a message.
//!
//! None of this knows about binder: a listener is anything that can take a frame, so the
//! rules run and are tested on any platform. The binder service in `binder` is a thin layer
//! that turns calls into these.

use crate::adb_key::AdbKeys;
use crate::cacerts::Report;
use crate::to_host::ToHost;
use std::collections::BTreeMap;
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, MutexGuard};

use dsa_protocol::control::envelope::Body;
use dsa_protocol::control::{
    AdbKeyInPlace, AddonImage, AddonImagePart, AddonImageRead, ArmTranslationState, BluetoothUse,
    CellularListening, Envelope, FileSharing, GappsState, GoogleDeviceId, GraphicsWaits, GuestBoot,
    GuestMemory, HostCellular, HostCertificates, LocationRequest, PowerHintKind,
    RootElevationConfig, TaskRemoved,
};

use crate::arm_translation::ArmTranslation;
use crate::gamepad::GamepadDevices;
use crate::gapps::Gapps;
use crate::guest_mouse::{GuestMouse, MouseCall};
use crate::key_map_touch::{KeyMapTouchscreen, TouchAction};

/// The agent's package, which is the name of its process.
pub const AGENT_PROCESS: &str = "io.github.thisisthepy.dsa.agent";

/// Whether a caller is the agent, from its SELinux context as binder reports it and its process's
/// `/proc/<pid>/cmdline`. The domain comes from the kernel, and keeps out the hwcomposer and
/// anything else that may call the daemon. The name tells the agent from other platform-signed
/// apps in the same domain. An error says what did not match.
pub fn agent_caller(context: Option<&str>, cmdline: Option<&[u8]>) -> Result<(), String> {
    let context = context.ok_or_else(|| "binder did not say the caller's context".to_string())?;
    let domain = context
        .strip_prefix("u:r:")
        .and_then(|rest| rest.split(':').next())
        .unwrap_or_default();
    // Android 17 runs a platform app that targets SDK 36 or later in `platform_app_<sdk>`.
    let platform_app = domain == "platform_app"
        || domain
            .strip_prefix("platform_app_")
            .is_some_and(|sdk| !sdk.is_empty() && sdk.bytes().all(|b| b.is_ascii_digit()));
    if !platform_app && domain != "system_app" {
        return Err(format!(
            "the caller runs in {context:?}, not as a platform app"
        ));
    }
    let cmdline = cmdline.ok_or_else(|| "the caller's process name cannot be read".to_string())?;
    let process = cmdline.split(|byte| *byte == 0).next().unwrap_or_default();
    if process != AGENT_PROCESS.as_bytes() {
        return Err(format!(
            "the caller is the process {:?}, not {AGENT_PROCESS}",
            String::from_utf8_lossy(process)
        ));
    }
    Ok(())
}

/// The SELinux domain the guest's Bluetooth HAL runs in: the image labels
/// `/vendor/bin/hw/dsa-bluetooth` `hal_bluetooth_default_exec`.
pub const BLUETOOTH_HAL_DOMAIN: &str = "hal_bluetooth_default";

/// Whether a caller is the Bluetooth HAL, from its SELinux context as binder reports it. The
/// domain comes from the kernel, so no other process can pass for the HAL. An error says what
/// did not match.
pub fn bluetooth_hal_caller(context: Option<&str>) -> Result<(), String> {
    let context = context.ok_or_else(|| "binder did not say the caller's context".to_string())?;
    let domain = context
        .strip_prefix("u:r:")
        .and_then(|rest| rest.split(':').next())
        .unwrap_or_default();
    if domain != BLUETOOTH_HAL_DOMAIN {
        return Err(format!(
            "the caller runs in {context:?}, not as the Bluetooth HAL"
        ));
    }
    Ok(())
}

/// The SELinux domain the guest's radio HAL runs in: the image labels `/vendor/bin/hw/dsa-radio`
/// `hal_radio_default_exec`.
pub const RADIO_HAL_DOMAIN: &str = "hal_radio_default";

/// Whether a caller is the radio HAL, from its SELinux context as binder reports it. Text messages
/// go to it and come from it, so an error says that it is not, and which domain it is.
pub fn radio_hal_caller(context: Option<&str>) -> Result<(), String> {
    let context = context.ok_or_else(|| "binder did not say the caller's context".to_string())?;
    let domain = context
        .strip_prefix("u:r:")
        .and_then(|rest| rest.split(':').next())
        .unwrap_or_default();
    if domain != RADIO_HAL_DOMAIN {
        return Err(format!(
            "the caller runs in {context:?}, not as the radio HAL"
        ));
    }
    Ok(())
}

/// The guest process a call came from (its process ID, as binder reports the caller).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Peer(pub i32);

/// Names one subscription, so the listener can be dropped when its process dies.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ListenerId(pub u64);

/// What became of one frame handed to a listener.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Delivery {
    Delivered,
    /// The listener's process is gone; it never takes another frame.
    Gone,
    /// This frame did not arrive (the listener's queue was full, say), but the listener
    /// lives and takes the next one.
    Failed,
}

/// A guest client's callback for frames. It must not block: the router calls it with its
/// state locked, which keeps every listener's frames in the order they were routed.
pub trait Listener: Send + Sync {
    fn deliver(&self, frame: &[u8]) -> Delivery;

    /// Like [`Listener::deliver`], but returns only once the listener has the frame, so no
    /// frame given this way waits in its queue behind another. It may block: the router calls
    /// it without its state locked.
    fn deliver_waiting(&self, frame: &[u8]) -> Delivery {
        self.deliver(frame)
    }
}

/// Whether a message from the host is the agent's alone and may carry a piece of something large
/// (an APK, a file, a clip, a backup, speech), or belongs in order with those pieces.
///
/// A process takes one-way calls in half of its 1 MiB binder buffer, beside what the rest of
/// Android sends it, and one that does not fit is lost. The pieces of an APK were: one went
/// missing on the way to a busy agent, which then gave the install up. So these wait until the
/// agent has each, and are not copied to the HALs, which do nothing with them.
fn waits_for_agent(body: &Body) -> bool {
    matches!(
        body,
        Body::InstallApk(_)
            | Body::ApkChunk(_)
            | Body::CancelInstall(_)
            | Body::OpenFile(_)
            | Body::FileChunk(_)
            | Body::ClipboardText(_)
            | Body::ClipboardImage(_)
            | Body::BackupFetchData(_)
            | Body::SpeechAudio(_)
            | Body::SpeechDone(_)
    )
}

/// Why a frame a guest client sent was not passed on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SendError {
    /// It is not one control message.
    Malformed(String),
    /// It is a message only the daemon itself may send, or carries no message at all.
    NotAllowed(String),
}

impl std::fmt::Display for SendError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            SendError::Malformed(why) | SendError::NotAllowed(why) => f.write_str(why),
        }
    }
}

impl std::error::Error for SendError {}

struct Subscription {
    id: ListenerId,
    peer: Peer,
    listener: Arc<dyn Listener>,
}

/// The most apps the daemon keeps an `AppInfo` for. An app's is dropped when its last task
/// ends, so only a broken or hostile client reaches this; past it, the frames still go to the
/// host but are not kept.
pub const MAX_APPS: usize = 1024;

/// The most power modes the daemon keeps on. android.hardware.power has fewer than this.
pub const MAX_POWER_MODES: usize = 64;

/// The latest state of one live task, as the frames that carried it.
#[derive(Default)]
struct Task {
    /// The last `TaskUpdated`, and who sent it.
    updated: Option<(Peer, Vec<u8>)>,
    /// The package that `TaskUpdated` named.
    package: String,
    /// The last `TaskFrames`.
    frames: Option<Vec<u8>>,
}

#[derive(Default)]
struct State {
    /// The agent was told that the host stops Android.
    powering_off: bool,
    listeners: Vec<Subscription>,
    tasks: BTreeMap<i32, Task>,
    /// The last `AppInfo` of each app, by package.
    apps: BTreeMap<String, Vec<u8>>,
    /// The host said no task window is shown: open tasks are minimized, and the guest dozes.
    screen_off: bool,
    /// The tasks whose window the host last said it shows (open and not minimized), or `None`
    /// until it says.
    shown_tasks: Option<std::collections::BTreeSet<i32>>,
    /// The host's last `TasksShown`, for a client that subscribes after it.
    tasks_shown_frame: Option<Vec<u8>>,
    /// The host's last `GraphicsWaits`, for an agent that starts after it.
    graphics_waits_frame: Option<Vec<u8>>,
    /// The host's last `CaptionCompat`, for a client that subscribes after it: the host sends
    /// it as soon as it connects, which is before the agent has started.
    caption_compat_frame: Option<Vec<u8>>,
    /// The host's last `CaptionGeometry`, for a client that subscribes after it, for the same
    /// reason: the agent gives a task its band when the task starts.
    caption_geometry_frame: Option<Vec<u8>>,
    /// The host's last `DisplaySize`, for a hwcomposer that restarts: it starts at the size
    /// Android booted with, and grows to this one again.
    display_size_frame: Option<Vec<u8>>,
    next_id: u64,
    /// Android has finished booting.
    boot_completed: bool,
    /// The process of the agent, while it is connected.
    agent: Option<Peer>,
    /// An agent was connected since the daemon started.
    agent_came: bool,
    /// Processes run that may have looked up other root certificates than there are now, and no
    /// agent was there to be told.
    certificates_owed: bool,
    /// The host's last `PowerState`.
    power_state: Option<Vec<u8>>,
    /// The `PowerHint` that turned each power mode on, by mode, while it is on.
    power_modes: BTreeMap<i32, Vec<u8>>,
    /// The interval each process that wants a location asked for, in milliseconds (0 lets
    /// the host choose), by its process ID, while it wants one.
    location_requests: BTreeMap<i32, u32>,
    /// What each process that uses Bluetooth uses of it, by its process ID, while it does.
    bluetooth_uses: BTreeMap<i32, BluetoothUse>,
    /// What they use together, as the agent was last told.
    bluetooth_joint: BluetoothUse,
    /// Whether the agent has heard what they use together since it connected.
    agent_heard_bluetooth: bool,
    /// While the Bluetooth HAL that ran when the daemon started has not said what Android's
    /// stack holds, nor died: what the platform keeps to hear of its death, dropped once
    /// either comes.
    bluetooth_hal_unheard: Option<Box<dyn Send>>,
    /// The process of the radio HAL, while it says it listens to the host's modem. What the host
    /// says of the modem and the messages that arrive go to it alone.
    radio: Option<Peer>,
}

/// The word to the radio HAL that the host it spoke to is gone, and another one is there.
fn host_cellular_gone() -> Vec<u8> {
    dsa_protocol::encode(&Envelope {
        body: Some(Body::HostCellular(HostCellular::default())),
    })
}

/// The word that the guest's radio HAL listens, or does no longer, as the host is told it.
fn cellular_listening(listening: bool) -> Vec<u8> {
    dsa_protocol::encode(&Envelope {
        body: Some(Body::CellularListening(CellularListening { listening })),
    })
}

impl State {
    /// Whether the agent is to have the running processes forget the root certificates they
    /// looked up, after an install that did what `report` says.
    ///
    /// Each process that is told makes a trust manager, with its threads, even one that never
    /// opened a secure connection, so nobody is told for nothing. The host's first word comes
    /// before the agent does, and mostly before system_server runs. What it adds needs no telling:
    /// no app runs before the agent, and a process finds a root that was added the next time it
    /// looks.
    fn certificates_changed(&mut self, report: &Report) -> bool {
        self.certificates_owed |=
            !report.removed.is_empty() || (self.agent_came && !report.added.is_empty());
        // Without an agent it is told at the host's next word, which comes as one connects.
        self.agent.is_some() && std::mem::take(&mut self.certificates_owed)
    }

    /// Hands `frame` to every listener not in `except`'s process, and drops those whose
    /// process is gone.
    fn deliver(&mut self, frame: &[u8], except: Option<Peer>) {
        self.listeners
            .retain(|s| Some(s.peer) == except || s.listener.deliver(frame) != Delivery::Gone);
    }

    /// What the host is told about how far the guest has got.
    fn boot_report(&self) -> Vec<u8> {
        dsa_protocol::encode(&Envelope {
            body: Some(Body::GuestBoot(GuestBoot {
                boot_completed: self.boot_completed,
                agent_connected: self.agent.is_some(),
            })),
        })
    }

    /// Whether a process that wants a location has no listener any longer; then forgets its
    /// request.
    fn location_left(&mut self) -> bool {
        let before = self.location_requests.len();
        let listeners = &self.listeners;
        self.location_requests
            .retain(|pid, _| listeners.iter().any(|s| s.peer.0 == *pid));
        self.location_requests.len() != before
    }

    /// What the processes want of the host's location together, as the frame the host is
    /// told: a location while any wants one, at the shortest interval any asked for (one that
    /// lets the host choose counts only when none named an interval).
    fn location_wanted(&self) -> Vec<u8> {
        let request = if self.location_requests.is_empty() {
            LocationRequest::default()
        } else {
            LocationRequest {
                active: true,
                interval_ms: self
                    .location_requests
                    .values()
                    .copied()
                    .filter(|ms| *ms > 0)
                    .min()
                    .unwrap_or(0),
            }
        };
        dsa_protocol::encode(&Envelope {
            body: Some(Body::LocationRequest(request)),
        })
    }

    /// Whether a process that used Bluetooth has no listener any longer; then forgets it.
    fn bluetooth_left(&mut self) -> bool {
        let before = self.bluetooth_uses.len();
        let listeners = &self.listeners;
        self.bluetooth_uses
            .retain(|pid, _| listeners.iter().any(|s| s.peer.0 == *pid));
        self.bluetooth_uses.len() != before
    }

    /// What the processes use of Bluetooth together.
    fn bluetooth_together(&self) -> BluetoothUse {
        BluetoothUse {
            radio: self.bluetooth_uses.values().any(|u| u.radio),
            hal: self.bluetooth_uses.values().any(|u| u.hal),
            busy: self.bluetooth_uses.values().any(|u| u.busy),
        }
    }

    /// Tells the agent what the processes use of Bluetooth together when that changed, so it
    /// hears from the HAL that Android's stack holds something for an app. The agent is told
    /// whether or not an app of its own uses Bluetooth: what the stack holds is what keeps
    /// Bluetooth on for an app without a window. No other process reads it, so none is sent it.
    ///
    /// An agent that has not heard it since it connected is told even when nothing is used: it
    /// leaves Android's adapter as it is until it hears, so it never turns the adapter off under
    /// a scan the stack holds for an app, and when nothing is held, this is what lets it turn
    /// the adapter off. While the HAL that ran when the daemon started has not said what the
    /// stack holds, the agent is told nothing: it would take the sum without the HAL's part for
    /// the stack's word, and turn the adapter off under the scan the HAL has yet to name.
    fn tell_agent_bluetooth(&mut self) {
        if self.bluetooth_hal_unheard.is_some() {
            return;
        }
        let together = self.bluetooth_together();
        if together == self.bluetooth_joint && self.agent_heard_bluetooth {
            return;
        }
        self.bluetooth_joint = together;
        let Some(agent) = self.agent else {
            return;
        };
        self.agent_heard_bluetooth = true;
        let frame = dsa_protocol::encode(&Envelope {
            body: Some(Body::BluetoothUse(together)),
        });
        self.listeners
            .retain(|s| s.peer != agent || s.listener.deliver(&frame) != Delivery::Gone);
    }

    /// What the processes use of Bluetooth together, as the frame the host is told.
    fn bluetooth_used(&self) -> Vec<u8> {
        let using = self.bluetooth_together();
        dsa_protocol::encode(&Envelope {
            body: Some(Body::BluetoothUse(using)),
        })
    }

    /// Hands `frame` to the listeners of the processes that use Bluetooth, and drops those
    /// whose process is gone.
    fn deliver_bluetooth(&mut self, frame: &[u8]) {
        let users = &self.bluetooth_uses;
        self.listeners.retain(|s| {
            !users.contains_key(&s.peer.0) || s.listener.deliver(frame) != Delivery::Gone
        });
    }

    /// Hands `frame` to the radio HAL alone. With none that listens, nobody gets it: the host
    /// keeps a message the HAL has not answered for.
    fn deliver_cellular(&mut self, frame: &[u8]) {
        let Some(radio) = self.radio else {
            return;
        };
        self.listeners.retain(|s| {
            if s.peer != radio {
                return true;
            }
            let delivery = s.listener.deliver(frame);
            if delivery == Delivery::Failed {
                // Not what was in it: that is the user's.
                eprintln!("dsa-channeld: the radio HAL did not take a message of the modem's");
            }
            delivery != Delivery::Gone
        });
    }

    /// Whether the radio HAL's listener is gone; then forgets it.
    fn radio_left(&mut self) -> bool {
        let gone = self
            .radio
            .is_some_and(|radio| !self.listeners.iter().any(|s| s.peer == radio));
        if gone {
            self.radio = None;
        }
        gone
    }

    /// Whether the agent's listener is gone, which ends its connection; then forgets it.
    fn agent_left(&mut self) -> bool {
        let gone = self
            .agent
            .is_some_and(|agent| !self.listeners.iter().any(|s| s.peer == agent));
        if gone {
            self.agent = None;
        }
        gone
    }
}

/// Routes frames between the host connection and the guest's listeners.
pub struct Router {
    to_host: ToHost,
    state: Mutex<State>,
    agent_check: AgentCheck,
    /// Says whether a caller is the Bluetooth HAL.
    bluetooth_hal_check: Option<CallerCheck>,
    /// Says whether a caller is the radio HAL. Without it, no caller is.
    radio_hal_check: Option<CallerCheck>,
    developer_mode: Option<DeveloperModeSwitch>,
    /// Gives adbd the user's adb key, as the host sends it.
    adb_keys: Option<Arc<AdbKeys>>,
    /// Counts the device ports the host starts listening on, for the HALs that wait on it.
    device_port: Option<DevicePortSwitch>,
    /// Has the server of Android's files start, which the host's file view waits for.
    file_view: Option<FileViewSwitch>,
    /// Powers the guest off through init, as the host asks.
    power_off: Option<PowerOffSwitch>,
    /// Mounts or takes away the host's folders, as the host says.
    file_sharing: Option<FileSharingSwitch>,
    /// Adds the host's root certificates to Android's system certificates.
    host_certificates: Option<HostCertificatesSwitch>,
    /// Hands the memory the host shares with the guest to the kernel.
    /// The ARM translation package on the user's disk, which the host installs and removes.
    arm_translation: Option<Arc<ArmTranslation>>,
    /// The Google apps' image on the user's disk, which the host installs and removes.
    gapps: Option<Arc<Gapps>>,
    /// Reads the Android ID where Google Play services keep it, for when the agent has none.
    google_device_id: Option<GoogleDeviceIdSource>,
    /// Reads how much of a process's PSS is the system disk mapped in place, for the agent's
    /// memory report.
    dax_share: Option<DaxShareSource>,
    /// The gamepad devices of the host's controllers.
    gamepads: Option<Arc<GamepadDevices>>,
    /// The touchscreen the host's key map touches on.
    key_map_touches: Option<Arc<KeyMapTouchscreen>>,
    /// The guest's mouse, which the host's mouse moves.
    guest_mouse: Option<Arc<GuestMouse>>,
    /// Hands the host's room to /data, and says how /data stands.
    /// Drives the kernel's su guard for the host's root elevation config.
    root_elevation: Option<RootElevationSwitch>,
    /// The su relay, which the host's su decisions answer.
    su_relay: Option<Arc<crate::su_relay::SuRelay>>,
    /// Takes the host's requests for a shell of its terminal.
    shells: Option<ShellRequests>,
    /// Where the agent's diagnostics go instead of the host's control channel.
    diagnostics: Mutex<Option<Sender<Vec<u8>>>>,
}

/// Turns the guest's developer mode (adbd) on or off, as the host says.
type DeveloperModeSwitch = Box<dyn Fn(bool) + Send + Sync>;

/// Counts a device port the host has just started listening on.
type DevicePortSwitch = Box<dyn Fn(u32) + Send + Sync>;

/// Takes a request for a shell of the host's terminal, and says whether it was one.
type ShellRequests = Box<dyn Fn(&Body) -> bool + Send + Sync>;

/// Has init start the server of Android's files.
type FileViewSwitch = Box<dyn Fn() + Send + Sync>;

/// Has init end every process, unmount /data and power the guest off.
type PowerOffSwitch = Box<dyn Fn() + Send + Sync>;

/// Mounts the host's folders the host shares, and takes the others away.
type FileSharingSwitch = Box<dyn Fn(&FileSharing) + Send + Sync>;

/// Makes Android's system certificates hold the host's root certificates it names, and says what
/// changed.
type HostCertificatesSwitch = Box<dyn Fn(&HostCertificates) -> Report + Send + Sync>;

/// Drives the kernel's su guard for a root elevation config: which uids may see su, on or off.
type RootElevationSwitch = Box<dyn Fn(&RootElevationConfig) + Send + Sync>;

/// The Google Services Framework Android ID, read from Google Play services' own files.
type GoogleDeviceIdSource = Box<dyn Fn() -> Option<String> + Send + Sync>;

/// How much of one process's PSS, in KiB, is files on a disk the guest maps in place; `None`
/// when its mappings could not be read.
type DaxShareSource = Box<dyn Fn(i32) -> Option<u64> + Send + Sync>;

/// Says whether the caller of the current call is a given process: the agent, or the Bluetooth
/// HAL. It runs on the caller's thread.
type CallerCheck = Box<dyn Fn(Peer) -> Result<(), String> + Send + Sync>;

/// Says whether the caller of the current call is the agent.
type AgentCheck = CallerCheck;

impl Router {
    /// A router that hands the host's share of guest frames to `to_host`, the channel the
    /// connection pump drains. `agent_check` says whether a caller is the agent.
    pub fn new(
        to_host: ToHost,
        agent_check: impl Fn(Peer) -> Result<(), String> + Send + Sync + 'static,
    ) -> Router {
        Router {
            to_host,
            state: Mutex::new(State::default()),
            agent_check: Box::new(agent_check),
            bluetooth_hal_check: None,
            radio_hal_check: None,
            developer_mode: None,
            adb_keys: None,
            device_port: None,
            file_view: None,
            power_off: None,
            file_sharing: None,
            host_certificates: None,
            arm_translation: None,
            gapps: None,
            google_device_id: None,
            dax_share: None,
            gamepads: None,
            key_map_touches: None,
            guest_mouse: None,
            root_elevation: None,
            su_relay: None,
            shells: None,
            diagnostics: Mutex::new(None),
        }
    }

    /// Sends a frame of the daemon's own to the host.
    pub fn to_host(&self, frame: Vec<u8>) {
        let _ = self.to_host.send(frame);
    }

    /// Hands the host's developer mode to `switch`: `true` when the user turns it on, `false`
    /// when they turn it off.
    pub fn on_developer_mode(mut self, switch: impl Fn(bool) + Send + Sync + 'static) -> Router {
        self.developer_mode = Some(Box::new(switch));
        self
    }

    /// Hands the user's adb key to `keys`, and its answer to the host.
    pub fn on_adb_key(mut self, keys: Arc<AdbKeys>) -> Router {
        self.adb_keys = Some(keys);
        self
    }

    /// Hands each device port the host starts listening on to `switch`, which counts it where
    /// the guest's HALs wait for it.
    pub fn on_device_port(mut self, switch: impl Fn(u32) + Send + Sync + 'static) -> Router {
        self.device_port = Some(Box::new(switch));
        self
    }

    /// Has `switch` start the server of Android's files (`--guest-files`) again, which ended when
    /// Android came to rest, each time the host waits for it.
    pub fn on_file_view(mut self, switch: impl Fn() + Send + Sync + 'static) -> Router {
        self.file_view = Some(Box::new(switch));
        self
    }

    /// Has `switch` power the guest off through init when the host stops Android and the agent
    /// cannot have Android shut down.
    pub fn on_power_off(mut self, switch: impl Fn() + Send + Sync + 'static) -> Router {
        self.power_off = Some(Box::new(switch));
        self
    }

    /// Hands the host's file sharing to `switch`, which mounts the folders it names.
    pub fn on_file_sharing(
        mut self,
        switch: impl Fn(&FileSharing) + Send + Sync + 'static,
    ) -> Router {
        self.file_sharing = Some(Box::new(switch));
        self
    }

    /// Hands the host's root certificates to `switch`, which installs them, before the
    /// listeners hear of them, and only if something changed.
    pub fn on_host_certificates(
        mut self,
        switch: impl Fn(&HostCertificates) -> Report + Send + Sync + 'static,
    ) -> Router {
        self.host_certificates = Some(Box::new(switch));
        self
    }

    /// Hands the host's ARM translation messages to `package`, and its answers to the host.
    pub fn on_arm_translation(mut self, package: Arc<ArmTranslation>) -> Router {
        self.arm_translation = Some(package);
        self
    }

    /// Fills in the Google Services Framework Android ID from `read` when the agent's answer to
    /// the host has none: Google Play services refuse the agent their provider, but the daemon
    /// may read the ID from their files.
    pub fn on_google_device_id(
        mut self,
        read: impl Fn() -> Option<String> + Send + Sync + 'static,
    ) -> Router {
        self.google_device_id = Some(Box::new(read));
        self
    }

    /// Fills in, from `read`, how much of each process the agent's memory report lists is the
    /// system disk mapped in place (DAX): the agent may not read another process's mappings,
    /// the daemon may. Those pages are the host's file cache, so without this the host showed
    /// them as the guest's memory (system_server's 145 MiB held about 80 of them).
    pub fn on_dax_share(
        mut self,
        read: impl Fn(i32) -> Option<u64> + Send + Sync + 'static,
    ) -> Router {
        self.dax_share = Some(Box::new(read));
        self
    }

    /// Hands the host's messages about the Google apps to `gapps`, and its answers to the host.
    pub fn on_gapps(mut self, gapps: Arc<Gapps>) -> Router {
        self.gapps = Some(gapps);
        self
    }

    /// Hands the host's root elevation config to `switch`, which drives the kernel's su guard,
    /// and keeps `relay` so the host's su decisions reach the waiting su calls.
    pub fn on_root_elevation(
        mut self,
        relay: Arc<crate::su_relay::SuRelay>,
        switch: impl Fn(&RootElevationConfig) + Send + Sync + 'static,
    ) -> Router {
        self.su_relay = Some(relay);
        self.root_elevation = Some(Box::new(switch));
        self
    }

    /// Hands the host's requests for a shell to `shells`, which says whether it took one.
    pub fn on_shells(mut self, shells: impl Fn(&Body) -> bool + Send + Sync + 'static) -> Router {
        self.shells = Some(Box::new(shells));
        self
    }

    /// Hands the host's game controller messages to `devices`.
    pub fn on_gamepads(mut self, devices: Arc<GamepadDevices>) -> Router {
        self.gamepads = Some(devices);
        self
    }

    /// Puts the host's key map touches, which the agent passes on, on `touchscreen`. Without
    /// one the agent is refused, and sends them as fingers.
    pub fn on_key_map_touches(mut self, touchscreen: Option<Arc<KeyMapTouchscreen>>) -> Router {
        self.key_map_touches = touchscreen;
        self
    }

    /// The agent passes on a touch of the host's key map: `pointer_id` does `action` (0 down,
    /// 1 move, 2 up, 3 cancel) at (`x`, `y`), fractions of the display. Only the agent may.
    pub fn key_map_touch(
        &self,
        sender: Peer,
        pointer_id: i32,
        action: i32,
        x: f32,
        y: f32,
    ) -> Result<(), SendError> {
        (self.agent_check)(sender).map_err(|why| {
            SendError::NotAllowed(format!(
                "only the agent passes on the key map's touches: {why}"
            ))
        })?;
        let action = TouchAction::from_call(action)
            .ok_or_else(|| SendError::Malformed(format!("{action} is not a touch's action")))?;
        let touchscreen = self.key_map_touches.as_ref().ok_or_else(|| {
            SendError::NotAllowed("this guest has no key map touchscreen".to_string())
        })?;
        touchscreen
            .touch(pointer_id, action, x, y)
            .map_err(SendError::NotAllowed)
    }

    /// Puts the host's mouse, which the agent passes on, on `mouse`. Without one the agent is
    /// refused.
    pub fn on_guest_mouse(mut self, mouse: Option<Arc<GuestMouse>>) -> Router {
        self.guest_mouse = mouse;
        self
    }

    /// The agent passes on the host's mouse: `kind` 0 moves the pointer to (`x`, `y`), pixels of
    /// the display, 2 moves it by (`x`, `y`) under pointer capture; `buttons` are the buttons
    /// down after it, in Android's numbering, and `wheel` and `hwheel` the wheels' turn in
    /// 120ths of a notch. Only the agent may.
    #[allow(clippy::too_many_arguments)]
    pub fn mouse(
        &self,
        sender: Peer,
        kind: i32,
        x: f32,
        y: f32,
        buttons: i32,
        wheel: i32,
        hwheel: i32,
    ) -> Result<(), SendError> {
        (self.agent_check)(sender).map_err(|why| {
            SendError::NotAllowed(format!("only the agent passes on the mouse: {why}"))
        })?;
        let call = MouseCall::from_call(kind, x, y).ok_or_else(|| {
            SendError::Malformed(format!("{kind} at ({x}, {y}) is not a mouse call"))
        })?;
        let mouse = self
            .guest_mouse
            .as_ref()
            .ok_or_else(|| SendError::NotAllowed("this guest has no mouse".to_string()))?;
        mouse
            .report(call, buttons, wheel, hwheel)
            .map_err(SendError::NotAllowed)
    }

    /// The host went away: no window it showed lifts the key map's touches or releases the
    /// mouse's buttons any more.
    pub fn host_lost(&self) {
        if let Some(touchscreen) = &self.key_map_touches {
            touchscreen.host_lost();
        }
        if let Some(mouse) = &self.guest_mouse {
            mouse.release_all("lost the host");
        }
    }

    /// Acts on the host's game controller message `body`, and says whether it was one. A guest
    /// without gamepad devices drops them: no client of the channel acts on them.
    fn gamepad_message(&self, body: &Body) -> bool {
        let controller = matches!(
            body,
            Body::GamepadConnected(_) | Body::GamepadDisconnected(_) | Body::GamepadState(_)
        );
        if let Some(devices) = &self.gamepads {
            devices.handle(body);
        }
        controller
    }

    /// Answers the host's ARM translation message `body`, and says whether it was one. A guest
    /// without the package's store answers that it has none.
    fn arm_translation_message(&self, body: &Body) -> bool {
        let state = match (body, &self.arm_translation) {
            (_, Some(package)) => match package.handle(body) {
                Some(state) => state,
                None => return false,
            },
            (Body::ArmTranslationRemove(_) | Body::ArmTranslationQuery(_), None) => {
                ArmTranslationState {
                    error: "this guest cannot keep an ARM translation package".into(),
                    ..ArmTranslationState::default()
                }
            }
            _ => return false,
        };
        let _ = self.to_host.send(dsa_protocol::encode(&Envelope {
            body: Some(Body::ArmTranslationState(state)),
        }));
        true
    }

    /// Answers the host's message about the Google apps `body`, and says whether it was one.
    /// A guest without their store answers that it has none.
    fn gapps_message(&self, body: &Body) -> bool {
        let state = match (body, &self.gapps) {
            (_, Some(gapps)) => match gapps.handle(body) {
                Some(state) => state,
                None => return false,
            },
            (Body::GappsRemove(_) | Body::GappsQuery(_), None) => GappsState {
                error: "this guest cannot keep the Google apps".into(),
                ..GappsState::default()
            },
            _ => return false,
        };
        let _ = self.to_host.send(dsa_protocol::encode(&Envelope {
            body: Some(Body::GappsState(state)),
        }));
        true
    }

    /// Answers the host's read of an add-on image an older host left on the user's disk.
    fn addon_image_read(&self, read: &AddonImageRead) {
        let image = read.image();
        let part = match image {
            AddonImage::Gapps => self
                .gapps
                .as_ref()
                .map(|gapps| gapps.read(read.offset, read.length)),
            AddonImage::ArmTranslation => self
                .arm_translation
                .as_ref()
                .map(|package| package.read(read.offset, read.length)),
            AddonImage::Unspecified => None,
        };
        let answer = match part {
            Some(part) => AddonImagePart {
                image: image as i32,
                offset: part.offset,
                data: part.data,
                size: part.size,
                error: part.error,
            },
            None => AddonImagePart {
                image: image as i32,
                offset: read.offset,
                error: "this guest keeps no such add-on image".into(),
                ..AddonImagePart::default()
            },
        };
        let _ = self.to_host.send(dsa_protocol::encode(&Envelope {
            body: Some(Body::AddonImagePart(answer)),
        }));
    }

    fn set_developer_mode(&self, on: bool) {
        if let Some(switch) = &self.developer_mode {
            switch(on);
        }
    }

    /// Has adbd accept the user's adb key `key`, and tells the host once it does. init writes
    /// it, so another thread waits for that, and the host's other messages are not held up.
    fn adb_key(&self, key: String) {
        let answer = |answer| {
            dsa_protocol::encode(&Envelope {
                body: Some(Body::AdbKeyInPlace(answer)),
            })
        };
        let refused = |key, why: String| {
            let _ = self.to_host.send(answer(AdbKeyInPlace {
                public_key: key,
                error: why,
            }));
        };
        let Some(keys) = self.adb_keys.clone() else {
            return refused(key, "this guest has no adb to give a key".into());
        };
        let (to_host, given) = (self.to_host.clone(), key.clone());
        let spawned = std::thread::Builder::new()
            .name("dsa-adb-key".into())
            .spawn(move || {
                let _ = to_host.send(answer(keys.take(&given)));
            });
        if let Err(why) = spawned {
            refused(key, format!("no thread for it: {why}"));
        }
    }

    /// Whether the agent is connected.
    pub fn agent_connected(&self) -> bool {
        self.lock().agent.is_some()
    }

    /// Sends the diagnostics the agent gathers (`DiagnosticsFile`, `DiagnosticsDone`) to `to`
    /// instead of the host's control channel. Without it the agent's diagnostics are refused.
    pub fn divert_diagnostics(&self, to: Sender<Vec<u8>>) {
        *self.diagnostics.lock().unwrap_or_else(|e| e.into_inner()) = Some(to);
    }

    /// Adds a listener for `peer` and tells it the live tasks other processes reported. It
    /// takes frames until it is reported gone or removed.
    pub fn subscribe(&self, peer: Peer, listener: Arc<dyn Listener>) -> ListenerId {
        let mut state = self.lock();
        state.next_id += 1;
        let id = ListenerId(state.next_id);
        if let Some(frame) = &state.power_state {
            if listener.deliver(frame) == Delivery::Gone {
                return id;
            }
        }
        // Before the agent reads its tasks, so each task starts with the insets its app is set to.
        if let Some(frame) = &state.caption_compat_frame {
            if listener.deliver(frame) == Delivery::Gone {
                return id;
            }
        }
        if let Some(frame) = &state.caption_geometry_frame {
            if listener.deliver(frame) == Delivery::Gone {
                return id;
            }
        }
        // Before the tasks, so a restarted hwcomposer lays them out on the display they are on.
        if let Some(frame) = &state.display_size_frame {
            if listener.deliver(frame) == Delivery::Gone {
                return id;
            }
        }
        for task in state.tasks.values() {
            if let Some((sender, frame)) = &task.updated {
                if *sender != peer && listener.deliver(frame) == Delivery::Gone {
                    return id;
                }
            }
        }
        // After the tasks, so the client knows the tasks it names.
        for frame in [&state.tasks_shown_frame, &state.graphics_waits_frame]
            .into_iter()
            .flatten()
        {
            if listener.deliver(frame) == Delivery::Gone {
                return id;
            }
        }
        state.listeners.push(Subscription { id, peer, listener });
        id
    }

    /// Removes a listener, as when its process dies. Returns whether it was still there.
    pub fn remove(&self, id: ListenerId) -> bool {
        let mut state = self.lock();
        let before = state.listeners.len();
        state.listeners.retain(|s| s.id != id);
        let removed = state.listeners.len() != before;
        self.tell_host_of_departures(&mut state);
        removed
    }

    /// Android has finished booting. The host is told once.
    pub fn boot_completed(&self) {
        let mut state = self.lock();
        if !state.boot_completed {
            state.boot_completed = true;
            let _ = self.to_host.send(state.boot_report());
        }
    }

    /// Task `task_id` has ended: it is forgotten, and its app with its last task.
    fn forget_task(state: &mut State, task_id: i32) {
        if let Some(task) = state.tasks.remove(&task_id) {
            let closed = !state.tasks.values().any(|t| t.package == task.package);
            if closed {
                state.apps.remove(&task.package);
            }
        }
    }

    /// Ends every task whose last reporter is gone. The host and every listener are told of each.
    ///
    /// The agent goes when Android's framework restarts, and its tasks go with it. Nobody else
    /// says so: a task left here would stay with the hwcomposer for good, which gives the layers
    /// of a new task with the same bounds to the old one, and the new task's window stays empty.
    /// When only the agent went, the next one reports the tasks that are still there.
    fn end_unreported_tasks(&self, state: &mut State) {
        let ended: Vec<i32> = state
            .tasks
            .iter()
            .filter(|(_, task)| {
                matches!(&task.updated, Some((sender, _))
                    if !state.listeners.iter().any(|s| s.peer == *sender))
            })
            .map(|(task_id, _)| *task_id)
            .collect();
        for task_id in ended {
            Self::forget_task(state, task_id);
            let frame = dsa_protocol::encode(&Envelope {
                body: Some(Body::TaskRemoved(TaskRemoved { task_id })),
            });
            state.deliver(&frame, None);
            let _ = self.to_host.send(frame);
        }
    }

    fn tell_host_of_departures(&self, state: &mut State) {
        if state.agent_left() {
            // Before the host hears that the agent is gone, so it keeps no display for a task
            // the hwcomposer lets go of now.
            self.end_unreported_tasks(state);
            let _ = self.to_host.send(state.boot_report());
            // The agent that passed the key map's touches on is gone, and their lifts with it.
            if let Some(touchscreen) = &self.key_map_touches {
                touchscreen.cancel_all("the agent is gone");
            }
            // So are the mouse buttons it held.
            if let Some(mouse) = &self.guest_mouse {
                mouse.release_all("the agent is gone");
            }
            // The shutdown it had begun may have died with the framework, as when the zygote
            // restarts. One that got as far as init goes on unchanged.
            if state.powering_off {
                self.power_off_at_once();
            }
        }
        if state.location_left() {
            let _ = self.to_host.send(state.location_wanted());
        }
        if state.bluetooth_left() {
            let _ = self.to_host.send(state.bluetooth_used());
            state.tell_agent_bluetooth();
        }
        if state.radio_left() {
            let _ = self.to_host.send(cellular_listening(false));
        }
    }

    /// How many listeners take frames now.
    pub fn listener_count(&self) -> usize {
        self.lock().listeners.len()
    }

    /// How many app tasks the guest has open: those a client has reported and not yet ended.
    pub fn task_count(&self) -> usize {
        self.lock()
            .tasks
            .values()
            .filter(|task| task.updated.is_some())
            .count()
    }

    /// The packages that have an app task open, shown or minimized: their processes are the
    /// user's to see, and their memory is left where it is.
    pub fn task_packages(&self) -> std::collections::BTreeSet<String> {
        self.lock()
            .tasks
            .values()
            .filter(|task| task.updated.is_some() && !task.package.is_empty())
            .map(|task| task.package.clone())
            .collect()
    }

    /// How many app tasks are in use: none while the host shows no window for them, when
    /// they are as idle as if they were closed.
    pub fn tasks_in_use(&self) -> usize {
        if self.lock().screen_off {
            0
        } else {
            self.task_count()
        }
    }

    /// How many of the tasks in use have their window shown on the host: open and not
    /// minimized. Until the host says which windows it shows, every task in use counts as shown.
    pub fn tasks_shown(&self) -> usize {
        let state = self.lock();
        if state.screen_off {
            return 0;
        }
        state
            .tasks
            .iter()
            .filter(|(_, task)| task.updated.is_some())
            .filter(|(id, _)| {
                state
                    .shown_tasks
                    .as_ref()
                    .is_none_or(|shown| shown.contains(id))
            })
            .count()
    }

    /// Passes a frame from the host to every listener.
    pub fn from_host(&self, frame: &[u8]) {
        let body = dsa_protocol::decode(frame).ok().and_then(|e| e.body);
        if let Some(Body::DeveloperMode(mode)) = &body {
            // init starts or stops adbd first; the agent hears of it as well, and has the
            // framework agree.
            self.set_developer_mode(mode.on);
        }
        if let Some(Body::AdbKey(key)) = body {
            self.adb_key(key.public_key);
            return;
        }
        if let Some(Body::DevicePortListening(listening)) = &body {
            // For the daemon alone: the HALs hear of it through the count.
            if listening.port == dsx_files::guest_view::SERVER_PORT {
                if let Some(switch) = &self.file_view {
                    switch();
                }
                return;
            }
            if let Some(switch) = &self.device_port {
                switch(listening.port);
            }
            return;
        }
        if let Some(Body::PowerOff(off)) = &body {
            self.host_stops_android(off.at_once, frame);
            return;
        }
        if let Some(Body::FileSharing(sharing)) = &body {
            // The daemon has the folders mounted; the agent hears of it as well.
            if let Some(switch) = &self.file_sharing {
                switch(sharing);
            }
        }
        if let Some(Body::HostCertificates(certificates)) = &body {
            // The daemon installs them first; the agent hears of a change as well, and has the
            // running apps look their trust anchors up again.
            if let Some(switch) = &self.host_certificates {
                let report = switch(certificates);
                if !self.lock().certificates_changed(&report) {
                    return;
                }
            }
        }
        if let Some(Body::RootElevationConfig(config)) = &body {
            // For the daemon alone: it drives the kernel's su guard.
            if let Some(switch) = &self.root_elevation {
                switch(config);
            }
            return;
        }
        if let (Some(shells), Some(body)) = (&self.shells, &body) {
            // For the daemon alone: it has the shell host run them.
            if shells(body) {
                return;
            }
        }
        if let Some(Body::SuDecision(decision)) = &body {
            // For the daemon alone: it answers a waiting su call.
            if let Some(relay) = &self.su_relay {
                relay.decide(decision);
            }
            return;
        }
        if let Some(Body::AddonImageRead(read)) = &body {
            // For the daemon alone: the image is on the user's disk, which only it reads.
            self.addon_image_read(read);
            return;
        }
        if let Some(body) = &body {
            // For the daemon alone.
            if self.arm_translation_message(body) {
                return;
            }
            if self.gapps_message(body) {
                return;
            }
            if self.gamepad_message(body) {
                return;
            }
        }
        if let Some(Body::TasksShown(shown)) = &body {
            // The agent trims the app of a task the user cannot see; a client that subscribes
            // later is told the last word too.
            let mut state = self.lock();
            state.shown_tasks = Some(shown.task_ids.iter().copied().collect());
            state.tasks_shown_frame = Some(frame.to_vec());
        }
        if body.as_ref().is_some_and(waits_for_agent) && self.hand_to_agent(frame) {
            return;
        }
        let mut state = self.lock();
        match body {
            // The agent settles a task's insets when the task starts, and it starts after the
            // host has said this: a client that subscribes later is told the last word.
            Some(Body::CaptionCompat(_)) => state.caption_compat_frame = Some(frame.to_vec()),
            Some(Body::CaptionGeometry(_)) => state.caption_geometry_frame = Some(frame.to_vec()),
            Some(Body::GraphicsWaits(_)) => state.graphics_waits_frame = Some(frame.to_vec()),
            // The display only grows, so the last size is the largest.
            Some(Body::DisplaySize(_)) => state.display_size_frame = Some(frame.to_vec()),
            Some(Body::ScreenState(screen)) => {
                state.screen_off = !screen.on;
            }
            Some(Body::PowerState(_)) => state.power_state = Some(frame.to_vec()),
            Some(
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
                | Body::BluetoothName(_),
            ) => {
                state.deliver_bluetooth(frame);
                self.tell_host_of_departures(&mut state);
                return;
            }
            // The user's text messages, numbers and SIM: no other process may see them.
            Some(Body::HostCellular(_) | Body::CellularReceived(_) | Body::CellularSent(_)) => {
                state.deliver_cellular(frame);
                self.tell_host_of_departures(&mut state);
                return;
            }
            _ => {}
        }
        state.deliver(frame, None);
        self.tell_host_of_departures(&mut state);
    }

    /// Hands `frame` to the agent alone and returns once it has it. False when no agent is
    /// connected. The host's frames come from one thread, so they stay in order.
    fn hand_to_agent(&self, frame: &[u8]) -> bool {
        let agent: Vec<_> = {
            let state = self.lock();
            let Some(agent) = state.agent else {
                return false;
            };
            state
                .listeners
                .iter()
                .filter(|s| s.peer == agent)
                .map(|s| (s.id, Arc::clone(&s.listener)))
                .collect()
        };
        for (id, listener) in agent {
            match listener.deliver_waiting(frame) {
                Delivery::Delivered => {}
                Delivery::Gone => {
                    self.remove(id);
                }
                Delivery::Failed => eprintln!(
                    "dsa-channeld: the agent did not take a message of {} bytes from the host",
                    frame.len()
                ),
            }
        }
        true
    }

    /// The host stops Android: the agent has it shut down, which lets apps and the system's
    /// services save what they hold. `at_once`, or while no agent is connected, init powers
    /// the guest off with no word to them. `frame` is the host's message.
    fn host_stops_android(&self, at_once: bool, frame: &[u8]) {
        let mut state = self.lock();
        if !at_once {
            let agent = state.agent;
            let mut told = false;
            state.listeners.retain(|s| {
                if Some(s.peer) != agent {
                    return true;
                }
                let delivery = s.listener.deliver(frame);
                told |= delivery == Delivery::Delivered;
                delivery != Delivery::Gone
            });
            state.powering_off = told;
            self.tell_host_of_departures(&mut state);
            if told {
                return;
            }
        }
        drop(state);
        self.power_off_at_once();
    }

    fn power_off_at_once(&self) {
        if let Some(switch) = &self.power_off {
            switch();
        }
    }

    /// Tells a host that has just connected the state of every live task. Frames that were
    /// waiting for the connection go first, so the host ends with the latest state.
    pub fn host_connected(&self) {
        // A host that connects again gives its controllers anew.
        if let Some(devices) = &self.gamepads {
            devices.reset();
        }
        // Its key map's touches go down again.
        if let Some(touchscreen) = &self.key_map_touches {
            touchscreen.host_connected();
        }
        let mut state = self.lock();
        // The host takes the screen to be on when it connects, and says so if not; it says
        // again if it is short of memory.
        state.screen_off = false;
        // It says again which task windows it shows.
        state.shown_tasks = None;
        // It says again what its renderer waits for, if anything: what the last one waited for
        // is taken back.
        if state.graphics_waits_frame.take().is_some() {
            let none = dsa_protocol::encode(&Envelope {
                body: Some(Body::GraphicsWaits(GraphicsWaits::default())),
            });
            state.deliver(&none, None);
            self.tell_host_of_departures(&mut state);
        }
        let _ = self.to_host.send(state.boot_report());
        for frame in state.power_modes.values() {
            let _ = self.to_host.send(frame.clone());
        }
        if !state.location_requests.is_empty() {
            let _ = self.to_host.send(state.location_wanted());
        }
        if !state.bluetooth_uses.is_empty() {
            let _ = self.to_host.send(state.bluetooth_used());
        }
        if state.radio.is_some() {
            // The host before this one is gone, and with it what it had not answered: the HAL hears
            // so by a word about the modem that says nothing, which no host sends.
            state.deliver_cellular(&host_cellular_gone());
            let _ = self.to_host.send(cellular_listening(true));
        }
        for frame in state.apps.values() {
            let _ = self.to_host.send(frame.clone());
        }
        for task in state.tasks.values() {
            let frames = task
                .updated
                .iter()
                .map(|(_, f)| f)
                .chain(task.frames.iter());
            for frame in frames {
                let _ = self.to_host.send(frame.clone());
            }
        }
    }

    /// Passes a frame a guest client sent: to the host, and task bounds and task ends also
    /// to the listeners of every other process.
    pub fn from_guest(&self, sender: Peer, mut frame: Vec<u8>) -> Result<(), SendError> {
        dsa_transport::check_frame_len(frame.len())
            .map_err(|error| SendError::Malformed(error.to_string()))?;
        let mut envelope = dsa_protocol::decode(&frame)
            .map_err(|error| SendError::Malformed(error.to_string()))?;
        // Read before the state is locked: reading a process's mappings takes a moment, and
        // other frames need not wait for it.
        if let (Some(Body::GuestMemory(memory)), Some(read)) =
            (envelope.body.as_mut(), self.dax_share.as_ref())
        {
            if fill_dax_shares(memory, read.as_ref()) {
                frame = dsa_protocol::encode(&envelope);
            }
        }
        // The watch on the Bluetooth HAL's death, once the HAL has spoken: released after the
        // lock is, since releasing it calls into binder.
        let mut hal_watch: Option<Box<dyn Send>> = None;
        let mut state = self.lock();
        match envelope.body {
            None => {
                return Err(SendError::NotAllowed(
                    "the frame carries no message".to_string(),
                ))
            }
            Some(
                Body::Hello(_)
                | Body::HelloAccepted(_)
                | Body::HelloRejected(_)
                | Body::AuthChallenge(_)
                | Body::AuthProof(_),
            ) => {
                return Err(SendError::NotAllowed(
                    "the handshake is the daemon's own; a guest client cannot send its messages"
                        .to_string(),
                ))
            }
            Some(Body::GuestBoot(_)) => {
                return Err(SendError::NotAllowed(
                    "how far the guest has got is the daemon's to say".to_string(),
                ))
            }
            Some(Body::GappsState(_)) => {
                return Err(SendError::NotAllowed(
                    "where the Google apps stand is the daemon's to say".to_string(),
                ))
            }
            Some(Body::AdbKeyInPlace(_)) => {
                return Err(SendError::NotAllowed(
                    "whether adb's key is in place is the daemon's to say".to_string(),
                ))
            }
            Some(Body::ArmTranslationState(_)) => {
                return Err(SendError::NotAllowed(
                    "where ARM translation stands is the daemon's to say".to_string(),
                ))
            }
            Some(Body::AddonImagePart(_)) => {
                return Err(SendError::NotAllowed(
                    "an add-on image on the user's disk is the daemon's to send".to_string(),
                ))
            }
            Some(Body::GoogleDeviceId(answer)) => {
                (self.agent_check)(sender).map_err(|why| {
                    SendError::NotAllowed(format!(
                        "only the agent says the Google Services Framework Android ID: {why}"
                    ))
                })?;
                if answer.id.trim().is_empty() {
                    if let Some(id) = self.google_device_id.as_ref().and_then(|read| read()) {
                        frame = dsa_protocol::encode(&Envelope {
                            body: Some(Body::GoogleDeviceId(GoogleDeviceId { id })),
                        });
                    }
                }
            }
            Some(Body::DataChecked(_)) => {
                (self.agent_check)(sender).map_err(|why| {
                    SendError::NotAllowed(format!(
                        "only the agent says whether Android can use its data: {why}"
                    ))
                })?;
            }
            // The host stores what the backup transport sends as the user's app data, and
            // trusts a passkey request to name the app Android's credential manager says
            // called; both are the agent's alone.
            Some(
                Body::PasskeyRequest(_)
                | Body::BackupUpload(_)
                | Body::BackupCommit(_)
                | Body::BackupDiscard(_)
                | Body::BackupClear(_)
                | Body::BackupQuery(_)
                | Body::BackupFetch(_)
                | Body::BackupRunResult(_),
            ) => {
                (self.agent_check)(sender).map_err(|why| {
                    SendError::NotAllowed(format!(
                        "only the agent speaks for the guest's backups and passkeys: {why}"
                    ))
                })?;
            }
            Some(Body::KeymintRootKeyRequest(_) | Body::KeymintRootKey(_)) => {
                return Err(SendError::NotAllowed(
                    "KeyMint's root key is asked for on a port of its own, by the daemon alone"
                        .to_string(),
                ))
            }
            Some(Body::HostCellular(_) | Body::CellularReceived(_) | Body::CellularSent(_)) => {
                return Err(SendError::NotAllowed(
                    "what the modem says is the host's to send".to_string(),
                ))
            }
            // A message sent costs the user money, and one acknowledged is never handed over
            // again: only the radio HAL, through which the guest's own rules went, says either.
            Some(
                ref body @ (Body::CellularListening(_)
                | Body::CellularAcknowledge(_)
                | Body::CellularRoom(_)
                | Body::CellularSend(_)),
            ) => {
                self.radio_hal_check
                    .as_ref()
                    .map_or_else(
                        || Err("this system has no radio HAL".to_string()),
                        |check| check(sender),
                    )
                    .map_err(|why| {
                        SendError::NotAllowed(format!(
                            "only the radio HAL uses the host's modem: {why}"
                        ))
                    })?;
                match body {
                    Body::CellularListening(it) if it.listening => {
                        if !state.listeners.iter().any(|s| s.peer == sender) {
                            return Err(SendError::NotAllowed(
                                "the radio HAL subscribes before it says it listens".to_string(),
                            ));
                        }
                        state.radio = Some(sender);
                    }
                    _ if state.radio != Some(sender) => {
                        return Err(SendError::NotAllowed(
                            "the radio HAL says it listens before it uses the modem".to_string(),
                        ))
                    }
                    Body::CellularListening(_) => state.radio = None,
                    _ => {}
                }
            }
            Some(Body::DnsQuery(_) | Body::DnsAnswer(_)) => {
                return Err(SendError::NotAllowed(
                    "DNS queries go to the host by the kernel, never over this channel".to_string(),
                ))
            }
            Some(Body::AgentConnected(_)) => {
                if !state.listeners.iter().any(|s| s.peer == sender) {
                    return Err(SendError::NotAllowed(
                        "an agent subscribes before it says it is connected".to_string(),
                    ));
                }
                (self.agent_check)(sender).map_err(|why| {
                    SendError::NotAllowed(format!("only the agent may say it is connected: {why}"))
                })?;
                if state.agent != Some(sender) {
                    // The death of the agent before may not have been heard of yet. Its tasks
                    // stay then, with their windows: this one was told of them as it subscribed,
                    // and ends those that no longer run.
                    state.agent = Some(sender);
                    state.agent_came = true;
                    let _ = self.to_host.send(state.boot_report());
                    // A new agent hears what the stack holds for an app now, nothing included,
                    // or once the HAL that ran when the daemon started has said it.
                    state.agent_heard_bluetooth = false;
                    state.tell_agent_bluetooth();
                }
                return Ok(());
            }
            Some(Body::TaskUpdated(updated)) => {
                let task = state.tasks.entry(updated.task_id).or_default();
                task.updated = Some((sender, frame.clone()));
                task.package = updated.package_name;
                state.deliver(&frame, Some(sender));
            }
            Some(Body::TaskRemoved(removed)) => {
                Self::forget_task(&mut state, removed.task_id);
                state.deliver(&frame, Some(sender));
            }
            Some(Body::AppInfo(app)) => {
                if state.apps.contains_key(&app.package_name) || state.apps.len() < MAX_APPS {
                    state.apps.insert(app.package_name, frame.clone());
                }
            }
            Some(Body::TaskFrames(frames)) => {
                state.tasks.entry(frames.task_id).or_default().frames = Some(frame.clone());
            }
            Some(Body::DiagnosticsFile(_) | Body::DiagnosticsDone(_)) => {
                // The agent's part of the diagnostics goes on the log port, never on the
                // control channel, so a large dump cannot hold up input.
                (self.agent_check)(sender).map_err(|why| {
                    SendError::NotAllowed(format!("only the agent sends diagnostics: {why}"))
                })?;
                let diverted = self
                    .diagnostics
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_ref()
                    .map(|to| to.send(frame).is_ok())
                    .unwrap_or(false);
                if !diverted {
                    return Err(SendError::NotAllowed(
                        "no diagnostics are being gathered".to_string(),
                    ));
                }
                return Ok(());
            }
            Some(
                Body::LogStream(_)
                | Body::LogDump(_)
                | Body::LogRecords(_)
                | Body::CollectDiagnostics(_),
            ) => {
                return Err(SendError::NotAllowed(
                    "the guest's log is the daemon's to send".to_string(),
                ))
            }
            Some(Body::LocationRequest(request)) => {
                // Kept only for a process that listens, so its death can be seen.
                let listens = state.listeners.iter().any(|s| s.peer == sender);
                if request.active && listens {
                    state
                        .location_requests
                        .insert(sender.0, request.interval_ms);
                } else {
                    state.location_requests.remove(&sender.0);
                }
                // The host hears what every process wants together, not this one alone.
                frame = state.location_wanted();
            }
            Some(Body::BluetoothUse(using)) => {
                // The HAL that ran when the daemon started has said what the stack holds: the
                // agent may hear it now, and its death need not be watched any longer.
                if state.bluetooth_hal_unheard.is_some()
                    && self
                        .bluetooth_hal_check
                        .as_ref()
                        .is_some_and(|check| check(sender).is_ok())
                {
                    hal_watch = state.bluetooth_hal_unheard.take();
                }
                // Kept only for a process that listens, so its death can be seen.
                let listens = state.listeners.iter().any(|s| s.peer == sender);
                if (using.radio || using.hal || using.busy) && listens {
                    state.bluetooth_uses.insert(sender.0, using);
                } else {
                    state.bluetooth_uses.remove(&sender.0);
                }
                // The host hears what every process uses together, not this one alone, and so
                // does the agent.
                frame = state.bluetooth_used();
                state.tell_agent_bluetooth();
            }
            Some(Body::PowerHint(hint)) if hint.kind == PowerHintKind::Mode as i32 => {
                if !hint.enabled {
                    state.power_modes.remove(&hint.id);
                } else if state.power_modes.contains_key(&hint.id)
                    || state.power_modes.len() < MAX_POWER_MODES
                {
                    state.power_modes.insert(hint.id, frame.clone());
                }
            }
            Some(_) => {}
        }
        self.tell_host_of_departures(&mut state);
        // Sent with the state locked, so the host gets the frames in the order the state
        // changed. The pump owns the other end for as long as the daemon runs; if it has
        // gone, the daemon is stopping and the frame has nowhere to go.
        let _ = self.to_host.send(frame);
        drop(state);
        drop(hal_watch);
        Ok(())
    }

    /// The Bluetooth HAL was running when the daemon started, so Android's stack may hold an
    /// app's scan, connection or advertisement that only the HAL can tell of. Until the HAL says
    /// what the stack holds (which it does each time it subscribes) or
    /// [`Router::bluetooth_hal_gone`] says it died, the agent hears nothing of Bluetooth, and so
    /// leaves Android's adapter on. Called before any client can reach the daemon. `watch` is
    /// what the platform keeps to hear of the HAL's death; it is dropped once either comes.
    pub fn bluetooth_hal_running(&self, watch: impl Send + 'static) {
        self.lock().bluetooth_hal_unheard = Some(Box::new(watch));
    }

    /// The Bluetooth HAL that was running when the daemon started died before it said what the
    /// stack holds: the stack holds nothing through it, and the agent hears what the others use.
    pub fn bluetooth_hal_gone(&self) {
        let mut state = self.lock();
        let watch = state.bluetooth_hal_unheard.take();
        if watch.is_some() {
            state.tell_agent_bluetooth();
        }
        drop(state);
        drop(watch);
    }

    /// Says whether a caller is the radio HAL, the one process that uses the host's modem.
    pub fn radio_hal_check(
        mut self,
        check: impl Fn(Peer) -> Result<(), String> + Send + Sync + 'static,
    ) -> Router {
        self.radio_hal_check = Some(Box::new(check));
        self
    }

    /// Says whether a caller is the Bluetooth HAL, whose word on what the stack holds ends the
    /// wait [`Router::bluetooth_hal_running`] begins. Without it, no caller ends that wait.
    pub fn bluetooth_hal_check(
        mut self,
        check: impl Fn(Peer) -> Result<(), String> + Send + Sync + 'static,
    ) -> Router {
        self.bluetooth_hal_check = Some(Box::new(check));
        self
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        // A panic while holding the lock leaves the state itself whole; keep routing.
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

/// Sets each listed process's share of the disks the guest maps in place from `read`, never
/// more than its PSS. True when any share changed, so the frame is encoded again.
fn fill_dax_shares(memory: &mut GuestMemory, read: &dyn Fn(i32) -> Option<u64>) -> bool {
    let mut changed = false;
    for process in &mut memory.top_processes {
        let Some(kib) = read(process.pid) else {
            continue;
        };
        let kib = kib.min(process.pss_kb);
        if kib != process.dax_pss_kb {
            process.dax_pss_kb = kib;
            changed = true;
        }
    }
    changed
}
