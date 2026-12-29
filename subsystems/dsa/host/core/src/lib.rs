//! The platform-neutral part of the host.
//!
//! Nothing here names a host operating system API. The platform crates under
//! `subsystems/dsa/host/platform/` supply the pieces that do (the guest launcher and the transport)
//! through the traits defined here and in `dsa-transport`.
//!
//! - [`session`]: one guest's life from start to stop.
//! - [`adb_bridge`]: developer mode's loopback port, whose connections go to the guest's
//!   adbd, and [`adb_discovery`]: how adb on this computer finds that port by itself
//!   (auto-connect to the user's adb server, and the port's mDNS advertisement), and
//!   [`adb_links`]: how the bridge reaches an adbd that only the guest can open a way to.
//! - [`accessibility`]: the accessibility tree of a task window, for host accessibility
//!   clients such as screen readers.
//! - [`audio`]: the guest's sound, played on the host's default output device, and
//!   [`app_audio`], each app's sound under its own name and volume in the host's mixer.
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
//! - [`first_boot`]: whether Android has ever opened the data in a user's disk.
//! - [`tasks`]: the guest's app tasks, which the session keeps and hands on.
//! - [`localhost_ports`]: the ports of Android's apps the user opened at the host's localhost.
//! - [`input`]: pointer input in a task's window, as the guest task receives it.
//! - [`keys`]: key input in a task's window.
//! - [`power`]: the host computer's power, which each guest's battery state follows.
//! - [`power_hints`]: the guest's power hints, and how hard the host runs its processors.
//! - [`location`]: the host's location, which the guest's GNSS HAL and its network location
//!   provider give its apps.
//! - [`geocode`]: address lookups of the guest's apps, answered by the host from the
//!   administrative boundaries it keeps ([`boundaries`]).
//! - [`notices`]: what the user is told while something of Android waits for the internet, shown by their window
//!   manager.
//! - [`share`]: what the guest's apps share with the host's share UI ("Share on PC").
//! - [`links`]: web links apps in the guest open, which the host opens in its browser.
//! - [`image_apps`]: the apps an Android image comes with, as a list beside its disks says them
//!   before Android runs.
//! - [`apk_info`]: what an APK on the host says about itself (its name, icon, version,
//!   permissions and signer), read from the file before Android sees it, and
//!   [`apk_bundle`]: split-APK bundles (`.xapk`, `.apks`, `.apkm`) and the splits a device
//!   takes from them.
//! - [`guest_log`]: the guest's log, streamed only while someone reads it, and
//!   [`diagnostics`]: the archive a problem report carries.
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
//!   shared storage on the host; [`kernel_shares`]: those folders where Android's kernel is a
//!   program of the host, whose files the service opens for it with the user's rights;
//!   [`folder_keeper`]: a program of the user's session opening them instead, where the host asks
//!   the user first.
//! - [`direct_mapped`] and [`direct_mapped_disk`]: the image's system disk as the host keeps it,
//!   uncompressed, so the guest maps its read-only files from the host's cache instead of keeping
//!   a copy of its own; [`vhdx`]: the disks inside the image's dynamic VHDX files, which that copy
//!   is made from; [`gpt`]: the GUID partition tables on those disks.
//! - [`boot_initrd`]: the initrd written for one boot, with that boot's bootconfig.
//! - [`verified_boot`]: the host's check of the image's signed disks before each boot, as a
//!   phone's bootloader checks them; [`bootconfig`]: the kernel bootconfig appended to the
//!   initrd, which carries each boot's secret and the host's facts to the guest.
//! - [`erofs`]: erofs images, the read-only file systems the host hands the guest as one file.
//! - [`erofs_read`]: reading the erofs file systems of Android's image, through [`read_at`].
//! - [`host_volume`]: when Android has to hear that the host volume of its data changed.
//! - [`settings`]: the settings a user changes from the settings app, kept by the service.
//! - [`system_settings`]: the host's time zone, languages, regional format, theme and accent
//!   color, which each user's Android follows.
//! - [`gamepads`]: the host's game controllers, shown to the guest as gamepads.
//! - [`games`]: the Games page's list of apps, games first, and its Select all.
//! - [`app_windows`]: a user's window settings for each app.
//! - [`gapps`]: Google Play for a user who asks for it, downloaded and laid over the guest's
//!   system as an erofs image.
//! - [`memory`]: how much memory a user's Android takes, in the guest and on the host.
//! - [`host_memory`]: the memory the computer is installed with, which Android advertises.
//! - [`hosted_boot`]: the disks and kernel command line Android boots with when its kernel is a
//!   program of the host.
//! - [`service_trees`]: the accessibility trees of a user's tasks, as a window reads them through
//!   the service.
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
//!   system's display language picks one (the shared core's).
//! - [`ui_text`]: the words the host shows itself, kept with the policy they belong to.
//! - [`vm_leftovers`]: removing what only Android's VM of earlier releases used.
//! - [`device_names`]: the names the guest finds the programs of the host by.
//! - [`accept_wait`]: what an accept loop waits for after its listener failed for itself: what
//!   the listener knows ends the failure, or one of the connections it handed out
//!   ending, never a timer.

// These moved to the shared core and keep their old paths here until their users name it.
pub use dsa_protocol::queue;
pub use dsa_transport::accept_wait;
pub use dsx_base::{clock_trace, color, hex, loaded_modules, percent, png};
pub use dsx_files::paths as host_paths;
pub use dsx_files::{file_share, file_write, held_folders};
// The settings store moved to the shared core; it keeps its old path here.
pub use dsx_api::settings;
// The organization's policy moved to the shared core; it keeps its old path here.
pub use dsx_api::org_policy;
pub use dsx_hal::{
    audio, boundaries, connection, graphics_link, graphics_memory, graphics_state,
    host_certificates, print, print_link, print_region, render_gpu, sensors, video, video_keyframe,
    video_layout, video_restore, video_slots,
};
pub use dsx_memory::host_facts;
pub use dsx_window::{
    drag, ime, input, keys, pointer_lock, screenshot, still_frames, text_edit, touch_gestures,
    window_manager,
};

/// The resize trace (the shared core's), and the environment variable that turns its
/// per-stage lines on in DSA's processes.
pub mod resize_trace {
    pub use dsx_base::resize_trace::*;

    /// The environment variable that turns on the per-stage lines: any value but empty or `0`.
    pub const DETAIL_ENV: &str = "DSA_RESIZE_TRACE";
}

/// The input trace (the shared core's), the environment variable that turns its host lines on
/// in DSA's processes, and the boot setting that turns Android's own lines on.
pub mod input_trace {
    pub use dsx_base::input_trace::*;

    /// The environment variable that turns the host's lines on: any value but empty or `0`. The
    /// `input_trace` setting turns them on too.
    pub const DETAIL_ENV: &str = "DSA_INPUT_TRACE";

    /// The kernel command line setting that turns the guest's input trace on, which the clock
    /// lines pair with.
    pub const GUEST_INPUT_TRACE: &str = "androidboot.hardware.dsa_input_trace=1";

    /// Whether a guest booted with `cmdline` writes the input trace.
    pub fn guest_traces_input(cmdline: &str) -> bool {
        cmdline
            .split_whitespace()
            .any(|word| word == GUEST_INPUT_TRACE)
    }
}

/// The names DSA goes by, which the shared core shows for it: in messages that name the
/// guest, in the host's mixer and prompts, and to a Linux desktop's portals.
pub const IDENTITY: dsx_base::identity::Identity = dsx_base::identity::Identity {
    guest: "Android",
    product: "Desktop Subsystem for Android",
    short: "DSA",
    desktop_id: "dsa",
};

/// Android's numbers for the windows of its tasks, which the shared core's window layer works
/// with.
pub const DISPLAY_MODEL: dsx_window::compositor::display_model::DisplayModel =
    dsx_window::compositor::display_model::DisplayModel {
        // Android's default density (mdpi): a length in dp is `dp x density / 160` pixels.
        base_density: 160,
        // Android's density per unit of monitor scale, before rounding: 131 dpi at 100%.
        //
        // Android sizes a desktop monitor's touch target at 48 dp for 10.4 mm, so its desktop
        // dp is 10.4 / 48 mm, or 1/117.23 inch (the default density of Android's external
        // displays). A host DIP is 1/96 inch at a scale of 100% and 1/96 inch times the scale
        // `s` at `s`. A dp is then `density / 160` pixels of a monitor of `96 x s` pixels per
        // inch when `density = 96 x s x (10.4 / 25.4) x (160 / 48) = 131.0 x s`, and 1 dp =
        // 0.819 DIP. An app's buttons, icons and margins come out at the size of a host app's:
        // the phone's dp (1/160 inch) makes them too small, and one dp per DIP (WSA) leaves
        // them at their touch size. Text follows the same ratio, so Android's font scale is
        // the host's text size alone.
        density_per_scale: 131,
        // Android's density on a monitor at a scale of 100%: the density for 96 dpi.
        density_at_base_dpi: 130,
        // The smallest task Android's own freeform windows let a user make.
        min_client_dp: 220,
        // The splash background of a day theme that sets none: white, as Android uses.
        day_background: 0xFFFF_FFFF,
        // The splash background of a night theme that sets none, as Android uses.
        night_background: 0xFF20_2124,
        // The size Android's splash screen shows an app's masked launcher icon at, and the
        // agent's starting window with it.
        icon_dp: 160,
        // Chrome's tab strip (see there why).
        app_drawn_band_dp: app_windows::APP_DRAWN_BAND_DP,
    };

/// What Android says of its apps to the shared core's window layer: its rule for a package
/// name, and the apps that take another default than the rest.
pub const APP_MODEL: dsx_window::guest_model::AppModel = dsx_window::guest_model::AppModel {
    is_package: compositor::window_hosts::is_android_package,
    system_scaled_by_default: app_windows::SYSTEM_SCALED_BY_DEFAULT,
    title_bar_contract_by_default: app_windows::TITLE_BAR_CONTRACT_BY_DEFAULT,
    desktop_caption_apps: app_windows::DESKTOP_CAPTION_APPS,
    below_title_bar_by_default: app_windows::BELOW_TITLE_BAR_BY_DEFAULT,
    // DSA's image carries the framework change that gives a task a new density without
    // relaunching its activity.
    forced_density: true,
};

/// Everything Android gives the shared core's window layer: its name, its display's numbers
/// and what it says of its apps.
pub const GUEST_MODEL: dsx_window::guest_model::GuestModel = dsx_window::guest_model::GuestModel {
    name: IDENTITY.guest,
    // As a window's title shows it, with the trademark sign.
    product: "Desktop Subsystem for Android\u{2122}",
    system_app: compositor::window_hosts::SYSTEM_PACKAGE,
    display: DISPLAY_MODEL,
    apps: APP_MODEL,
    // Android knows a task's size and nothing of where its window is.
    follows_windows: false,
    fractional_scales: false,
    apps_own_buffers: false,
    gives_icons: false,
    types_itself: false,
    apps_decide_to_close: false,
    menu: compositor::window_menu::GuestMenu::WHOLE,
};

pub use dsx_process::awake;

/// What the programs that follow the user's Android for a host share: the shared core's
/// followers, and the watch of the status through the local API.
pub mod follower {
    pub use dsx_api::follow_status::follow_status;
    pub use dsx_process::follower::*;
}

pub mod accessibility;
pub mod adb_bridge;
pub mod adb_discovery;
pub mod adb_keys;
pub mod adb_links;
pub mod addon_disk;
pub mod alt_stores;
pub mod android_api;
pub mod android_policy;
pub mod android_presence;
pub mod android_settings;
pub mod apk;
pub mod apk_bundle;
pub mod apk_info;
pub mod app_audio;
pub mod app_programs;
pub mod app_windows;
pub mod apps;
pub mod arm_translation;
pub mod background;
pub mod backup;
pub mod bluetooth;
pub mod boot_initrd;
pub mod boot_signs;
pub mod bootconfig;
pub mod camera;
pub mod cellular;
pub mod clipboard;
pub mod compositor;
pub mod computer_identity;
pub mod console_log;
pub mod console_record;
pub mod crash_record;
pub mod data_disk;
pub mod data_reset;
pub mod device_identity;
pub mod device_names;
pub mod diagnostics;
pub mod direct_mapped;
pub mod direct_mapped_disk;
pub mod erofs;
pub mod erofs_read;
pub mod files;
pub mod first_boot;
pub mod first_setup;
pub mod folder_keeper;
pub mod host_volume;
pub use dsx_window::flyout;
pub mod gamepads;
pub mod games;
pub mod gapps;
pub mod geocode;
pub mod gpt;
pub mod guest_crash;
pub mod guest_display;
pub mod guest_log;
pub mod guest_log_api;
pub mod guest_refresh;
pub mod handshake;
pub mod host_api;
#[cfg(feature = "conformance")]
pub mod host_api_conformance;
pub mod host_config;
pub mod host_keys;
pub mod host_lock;
pub mod host_memory;
pub mod host_virtualization;
pub mod hosted_boot;
pub mod image_apps;
pub mod image_files;
pub mod input_relay;
pub mod install_policy;
pub mod kernel_boot;
pub mod kernel_launch;
pub mod kernel_record;
pub mod kernel_shares;
pub mod key_map;
pub mod key_map_follow;
#[cfg(feature = "conformance")]
pub mod test_guest;
// How the key map's HUD, icons and designs look, and how a host paints it on the CPU, are the
// shared core's as they are.
pub use dsx_window::{key_map_hud, key_map_icons, key_map_overlay, key_map_theme};
pub mod key_map_windows;
pub mod key_transfer;
pub mod keymint_root;
pub mod language;
pub mod links;
pub mod location;
pub mod lz4;
pub use dsx_base::log_file;
pub mod localhost_ports;
pub mod memory;
pub mod native_abi;
pub mod notices;
pub mod notifications;
pub mod owner_proof;
pub mod passkeys;
pub mod pin_questions;
pub mod pmsg;
pub mod portable;
pub mod power;
pub mod power_hints;
pub mod print_follower;
pub mod read_at;
pub mod renderer;
pub mod root_approval;
pub mod root_elevation;
pub mod root_requester;
pub mod service_trees;
pub mod session;
pub mod share;
pub mod stack_tray;
pub mod start_button;
pub mod start_failure;
pub mod system_settings;
pub mod tasks;
pub mod terminal;
pub use dsx_base::ui_language;
pub mod ui_text;
pub mod unverified_boot;
pub mod update;
pub mod verified_boot;
pub mod vhdx;
pub mod virtualization_fix;
pub mod vm_leftovers;
pub mod wanted_fetch;
pub mod widevine;
pub mod widget_stacks;
pub mod widget_windows;
pub mod widgets;
