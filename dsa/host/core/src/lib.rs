//! The platform-neutral part of the host.
//!
//! Nothing here names a host operating system API. The platform crates under
//! `dsa/host/platform/` supply the pieces that do (the guest launcher and the transport)
//! through the traits defined here and in `dsa-transport`.
//!
//! - [`session`]: one guest's life from start to stop.
//! - [`adb_bridge`]: developer mode's loopback port, whose connections go to the guest's
//!   adbd, and [`adb_discovery`]: how adb on this computer finds that port by itself
//!   (auto-connect to the user's adb server, and the port's mDNS advertisement).
//! - [`accessibility`]: the accessibility tree of a task window, for host accessibility
//!   clients such as screen readers.
//! - [`audio`]: the guest's sound, played on the host's default output device, and
//!   [`app_audio`], each app's sound under its own name and volume in the host's mixer.
//! - [`bootconfig`]: the kernel bootconfig that carries each boot's secret to the guest.
//! - [`disk`]: each user's Android disk (GUID partition tables, bringing the disk to an image
//!   version) and the pstore disk, on the disks a platform opens for it.
//! - [`handshake`]: the control channel's handshake as a session uses it.
//! - [`host_api`]: the local API service, which acts on each caller's own Android, and its
//!   client.
//! - [`host_certificates`]: the root certificates a user or an administrator added to the
//!   host, which Android trusts beside its own.
//! - [`host_config`]: the configuration file's defaults and rules that every host shares.
//! - [`host_paths`]: where the host keeps its files, a port each platform fills in.
//! - [`host_virtualization`]: what keeps the computer's hypervisor from running, as the host
//!   read it, and the words that name only those causes.
//! - [`tasks`]: the guest's app tasks, which the session keeps and hands on.
//! - [`input`]: pointer input in a task's window, as the guest task receives it.
//! - [`keys`]: key input in a task's window.
//! - [`power`]: the host computer's power, which each guest's battery state follows.
//! - [`power_hints`]: the guest's power hints, and how hard the host runs its processors.
//! - [`location`]: the host's location, which the guest's GNSS HAL and its network location
//!   provider give its apps.
//! - [`geocode`]: address lookups of the guest's apps, answered by the host from the
//!   administrative boundaries it keeps ([`boundaries`]).
//! - [`share`]: what the guest's apps share with the host's share UI ("Share on PC").
//! - [`links`]: web links apps in the guest open, which the host opens in its browser.
//! - [`apk_info`]: what an APK on the host says about itself (its name, icon, version,
//!   permissions and signer), read from the file before Android sees it, and
//!   [`apk_bundle`]: split-APK bundles (`.xapk`, `.apks`, `.apkm`) and the splits a device
//!   takes from them.
//! - [`guest_log`]: the guest's log, streamed only while someone reads it, and
//!   [`diagnostics`]: the archive a problem report carries.
//! - [`device_crash`]: a device that ended the process running the VM, left out of every start
//!   until a new build is installed.
//! - [`files`]: host files the user opens or shares in an app in the guest.
//! - [`clipboard`]: the clipboard the host and the guest share, text and images.
//! - [`notifications`]: the notifications of the guest, which the host shows.
//! - [`background`]: the apps that keep running with no window, and their media sessions.
//! - [`widgets`]: the widgets of the guest, which the host places on its desktop.
//! - [`print`]: the documents apps in the guest print, which the host prints.
//! - [`video`]: the guest's video, decoded on the host's hardware decoder.
//! - [`video_keyframe`]: where a video stream may start decoding (its key frames).
//! - [`sensors`]: the host's motion, light and environment sensors, read by the guest's
//!   sensors HAL.
//! - [`camera`]: the host's cameras, used by the apps in the guest.
//! - [`bluetooth`]: the host's Bluetooth, lent to the apps in the guest through the guest's
//!   Bluetooth HAL while they use it.
//! - [`ime`]: text input through the host's input method in a task's window.
//! - [`file_share`]: the user's host folders in the guest's shared storage, and the guest's
//!   shared storage on the host.
//! - [`erofs`]: erofs images, the read-only file systems the host hands the guest as one file.
//! - [`vhdx`]: the disks inside the image's dynamic VHDX files.
//! - [`settings`]: the settings a user changes from the settings app, kept by the service.
//! - [`system_settings`]: the host's time zone, languages, regional format, theme and accent
//!   color, which each user's Android follows.
//! - [`gamepads`]: the host's game controllers, shown to the guest as gamepads.
//! - [`games`]: the Games page's list of apps, games first, and its Select all.
//! - [`app_windows`]: a user's window settings for each app.
//! - [`gapps`]: Google Play for a user who asks for it, downloaded and laid over the guest's
//!   system as an erofs image.
//! - [`memory`]: how much memory a user's Android takes, in the guest and on the host.
//! - [`idle_vm_trim`]: emptying the working set of a VM that has no app window open each time
//!   its guest settles (into Doze, after giving memory back, when a wake in Doze ends, when
//!   frozen), so what the idle
//!   guest does not touch leaves the host's RAM.
//! - [`host_memory`]: the computer's physical memory, which Google Play sees as the device's.
//! - [`window_manager`]: keeping a user's window manager running while their Android runs.
//! - [`compositor`]: platform-neutral graphics stream bookkeeping, renderer interfaces, and
//!   which window each task and each frame goes to.
//! - [`renderer`]: the graphics renderer in a process of its own (`dsa-gfx`), which the
//!   window manager starts, supervises and starts again when it ends.
//! - [`loaded_modules`]: which libraries a process loaded at each stage of its start, for its
//!   log.
//! - [`host_keys`]: the secrets the host's credential store keeps for each user, and
//!   [`backup`], [`passkeys`] and [`keymint_root`], the system services that use them: app data
//!   backups in an encrypted folder of the user's, passkeys through the host's authenticator,
//!   and the root key of the guest's KeyMint.
//! - [`ui_language`]: the fourteen languages DSA's own user interface is shown in, and how the
//!   system's display language picks one.
//! - [`ui_text`]: the words the host shows itself, kept with the policy they belong to.
//! - [`vsock_ports`]: every vsock port of the guest's VM, and whether the service, the user's
//!   session or the guest listens on it and dials it.
//! - [`accept_wait`]: what an accept loop waits for after its listener failed for itself: what
//!   the listener knows ends the failure (another VM), or one of the connections it handed out
//!   ending, never a timer.

pub mod accept_wait;
pub mod accessibility;
pub mod adb_bridge;
pub mod adb_discovery;
pub mod adb_keys;
pub mod addon_disk;
pub mod alt_stores;
pub mod android_presence;
pub mod apk;
pub mod apk_bundle;
pub mod apk_info;
pub mod app_audio;
pub mod app_windows;
pub mod apps;
pub mod arm_translation;
pub mod audio;
pub mod awake;
pub mod background;
pub mod backup;
pub mod bluetooth;
pub mod boot;
pub mod boot_files;
pub mod boot_signs;
pub mod bootconfig;
pub mod boundaries;
pub mod camera;
pub mod clipboard;
pub mod clock_trace;
pub mod color;
pub mod compositor;
pub mod computer_identity;
pub mod console_log;
pub mod data_reset;
pub mod device_crash;
pub mod device_identity;
pub mod diagnostics;
pub mod direct_mapped;
pub mod direct_mapped_disk;
pub mod disk;
pub mod dns;
pub mod drag;
pub mod erofs;
pub mod file_share;
pub mod file_write;
pub mod files;
pub mod files_door;
pub mod flyout;
pub mod follower;
pub mod gamepads;
pub mod games;
pub mod gapps;
pub mod geocode;
pub mod graphics_memory;
pub mod graphics_state;
pub mod guest_crash;
pub mod guest_display;
pub mod guest_log;
pub mod guest_log_api;
pub mod guest_refresh;
pub mod handshake;
pub mod hex;
pub mod host_api;
#[cfg(feature = "conformance")]
pub mod host_api_conformance;
pub mod host_certificates;
pub mod host_config;
pub mod host_facts;
pub mod host_keys;
pub mod host_memory;
pub mod host_paths;
pub mod host_virtualization;
pub mod idle_vm_trim;
pub mod image_files;
pub mod ime;
pub mod input;
pub mod input_relay;
pub mod input_trace;
pub mod install_policy;
pub mod key_map;
pub mod key_map_follow;
pub mod key_map_overlay;
pub mod key_map_windows;
pub mod keymint_root;
pub mod keys;
pub mod language;
pub mod links;
pub mod loaded_modules;
pub mod location;
pub mod log_file;
pub mod memory;
pub mod native_abi;
pub mod notifications;
pub mod org_policy;
pub mod owner_proof;
pub mod passkeys;
pub mod percent;
pub mod pin_questions;
pub mod png;
pub mod pointer_lock;
pub mod power;
pub mod power_hints;
pub mod print;
pub mod print_follower;
pub mod print_region;
pub mod queue;
pub mod render_gpu;
pub mod renderer;
pub mod resize_trace;
pub mod root_approval;
pub mod root_elevation;
pub mod root_requester;
pub mod screenshot;
pub mod sensors;
pub mod session;
pub mod settings;
pub mod share;
pub mod start_button;
pub mod start_failure;
pub mod still_frames;
pub mod system_settings;
pub mod tasks;
pub mod text_edit;
pub mod touch_gestures;
pub mod ui_language;
pub mod ui_text;
pub mod update;
pub mod verified_boot;
pub mod vhdx;
pub mod video;
pub mod video_keyframe;
pub mod video_layout;
pub mod video_restore;
pub mod video_slots;
pub mod virtualization_fix;
pub mod vsock_ports;
pub mod widevine;
pub mod widget_stacks;
pub mod widget_windows;
pub mod widgets;
pub mod window_manager;
