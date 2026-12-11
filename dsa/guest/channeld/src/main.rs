//! `dsa-channeld`: the guest's control channel daemon, as init starts it.
//!
//!     dsa-channeld [--port <port>] [--log-port <port>] [--bootconfig <path>] [--cid <cid>]
//!     dsa-channeld --keymint-key
//!     dsa-channeld --cacerts-setup
//!     dsa-channeld --dns-redirect
//!     dsa-channeld --memory-report
//!     dsa-channeld --page-cache-files
//!     dsa-channeld --data-itable
//!     dsa-channeld --data-template <host numbers>
//!     dsa-channeld --data-space <host numbers>
//!
//! It reads the boot's secret from the kernel's bootconfig, connects to the host over
//! vsock, and keeps the connection, connecting again whenever it is lost. While the host
//! asks for Android's log, it reads logd and sends the records on the log port, a vsock port
//! of its own. It exits only
//! when it cannot work at all: no secret, or a host that refuses this guest for good.
//! With `--keymint-key` it only fetches KeyMint's root key from the host and exits. With
//! `--cacerts-setup` it only copies Android's system certificates into the folders init binds
//! over them, so the host's roots can be added beside them later, and exits. With
//! `--dns-redirect` (as root) it only makes the packet filter rules that send the guest's DNS
//! queries to its DNS stub match `vendor.dsa.dns`, and exits.
//! With `--memory-report` it only writes what the guest kernel's memory is made of (as root,
//! when the shell asks) and exits. With `--page-cache-files`, which the memory report runs, it
//! only writes to standard output what the page cache holds of each file and loop device, and
//! exits. With `--data-itable` (as root, before `/data` is mounted) it only gives back the
//! zeroed, unused part of `/data`'s inode tables (`ext4_groups`) and exits. With
//! `--data-template` (as root, before `/data` is mounted) it only lays the small ext4 the image
//! carries on a wiped `/data` partition, when the host gave its numbers for `/data`
//! (`data_template`), and exits. With `--data-space` (at `post-fs-data`) it only hands the
//! host's numbers for `/data` to its ext4 (`data_disk::data_space`) and exits.
//! Messages go to standard error, which init sends to the kernel log.

#[cfg(any(target_os = "linux", target_os = "android"))]
fn main() {
    std::process::exit(daemon::run());
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn main() {
    eprintln!("dsa-channeld runs only in the Linux guest");
    std::process::exit(2);
}

/// Writes one message line to standard error in a single write. The kernel log makes a
/// record of every write, so a line written in pieces arrives cut into pieces.
#[cfg(any(target_os = "linux", target_os = "android"))]
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write;
        let line = format!("dsa-channeld: {}\n", format_args!($($arg)*));
        let _ = std::io::stderr().lock().write_all(line.as_bytes());
    }};
}

#[cfg(any(target_os = "linux", target_os = "android"))]
mod daemon {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::thread;

    use dsa_guest_channeld::arm_translation::{self, ArmTranslation, BootFacts};
    use dsa_guest_channeld::data_disk::DataDisk;
    use dsa_guest_channeld::gamepad::{uinput::Uinput, GamepadDevices};
    use dsa_guest_channeld::gapps::{self, Gapps, GuestFacts};
    use dsa_guest_channeld::key_map_touch::KeyMapTouchscreen;
    use dsa_guest_channeld::logbridge::{
        files_in, DiagnosticFiles, LogBridge, LogPackets, LogSource, PortConnector,
    };
    use dsa_guest_channeld::logd::{LogdSocket, LOGDR_SOCKET};
    use dsa_guest_channeld::router::{Peer, Router};
    use dsa_guest_channeld::su_relay::{ConfigApplier, SuRelay};
    use dsa_guest_channeld::{ChannelEvent, Credentials, RetryPolicy};
    use dsa_guest_transport::vsock::{VsockConnector, VMADDR_CID_HOST};
    use dsa_protocol::auth::{secret_from_bootconfig, BOOTCONFIG_KEY};
    use dsa_protocol::control::{MemoryReportReason, Role};
    use dsa_protocol::handshake::{guest_connect, local_hello};
    use dsa_transport::Connector;

    /// The host's control channel port unless the command line names another. The host's
    /// configuration has the same default.
    const DEFAULT_PORT: u32 = 5000;
    /// The host's log port unless the command line names another; the host's configuration
    /// has the same default.
    const DEFAULT_LOG_PORT: u32 = 5001;
    const DEFAULT_BOOTCONFIG: &str = "/proc/bootconfig";

    /// logd's reader socket.
    struct Logd;

    struct LogdPackets(LogdSocket);

    impl LogPackets for LogdPackets {
        fn next(&mut self, timeout: std::time::Duration) -> Result<Option<Vec<u8>>, String> {
            let millis = timeout.as_millis().min(i32::MAX as u128) as i32;
            self.0.next(millis).map_err(|e| e.to_string())
        }
    }

    impl LogSource for Logd {
        fn open(&self, request: &str) -> Result<Box<dyn LogPackets>, String> {
            LogdSocket::open(LOGDR_SOCKET, request)
                .map(|socket| Box::new(LogdPackets(socket)) as Box<dyn LogPackets>)
                .map_err(|e| format!("{LOGDR_SOCKET}: {e}"))
        }
    }

    /// What the kernel kept of the boot before, in pstore: the last kernel log of a guest that
    /// crashed, and Android's last log lines.
    struct Pstore;

    const PSTORE: &str = "/sys/fs/pstore";

    impl DiagnosticFiles for Pstore {
        /// With pstore, the guest's `/proc/meminfo` as the archive is made, so the memory
        /// snapshot has the kernel's own counts of the same moment, and `/proc/vmstat` twice,
        /// ten seconds apart, so the page cache's churn between them can be read.
        fn files(&self) -> Vec<(String, Result<Vec<u8>, String>)> {
            use dsa_guest_channeld::memory_report::vmstat_files;
            let mut files = files_in(std::path::Path::new(PSTORE), "android/pstore");
            files.push((
                "android/proc-meminfo.txt".to_string(),
                std::fs::read("/proc/meminfo").map_err(|e| format!("/proc/meminfo: {e}")),
            ));
            files.extend(vmstat_files(
                &|| std::fs::read("/proc/vmstat").map_err(|e| format!("/proc/vmstat: {e}")),
                &thread::sleep,
            ));
            files
        }

        /// Asks init for the kernel memory report (slab, vmalloc by caller, threads, page
        /// tables, what the processes read and wrote), which root writes to the kernel's log.
        /// Developer mode is not needed for this one: only this daemon may set the property.
        fn prepare(&self) -> bool {
            use dsa_guest_channeld::memory_report::SNAPSHOT_PROPERTY;
            let now = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |since| since.as_secs());
            match set_property(SNAPSHOT_PROPERTY, &now.to_string()) {
                Ok(()) => true,
                Err(why) => {
                    say!("could not ask for the kernel memory report: {why}");
                    false
                }
            }
        }

        /// The last whole kernel memory report in the kernel's log.
        fn kernel_log_files(&self, log: &[String]) -> Vec<(String, Result<Vec<u8>, String>)> {
            use dsa_guest_channeld::memory_report::{last_report, REPORT_FILE};
            let report = last_report(log).map(String::into_bytes).ok_or_else(|| {
                "no whole report in the kernel's log (init did not run it, or the log does \
                 not keep the kernel's messages)"
                    .to_string()
            });
            vec![(REPORT_FILE.to_string(), report)]
        }

        /// Unlinking a pstore file erases its record from the pstore disk. Android's init
        /// leaves the folder to system, this daemon's user, without write access (0550), so
        /// the daemon gives itself that first.
        fn delivered(&self, names: &[String]) {
            use std::os::unix::fs::PermissionsExt;
            if names.is_empty() {
                return;
            }
            let dir = std::path::Path::new(PSTORE);
            let writable = std::fs::Permissions::from_mode(0o750);
            if let Err(why) = std::fs::set_permissions(dir, writable) {
                eprintln!("dsa-channeld: {PSTORE} cannot be cleared: {why}");
                return;
            }
            for name in names {
                let Some(file) = name.strip_prefix("android/pstore/") else {
                    continue;
                };
                let path = std::path::Path::new(PSTORE).join(file);
                if let Err(why) = std::fs::remove_file(&path) {
                    eprintln!("dsa-channeld: {} was not cleared: {why}", path.display());
                }
            }
        }
    }

    struct Options {
        port: u32,
        log_port: u32,
        bootconfig: String,
        /// The host's vsock address; another only for a test over vsock loopback.
        cid: u32,
    }

    fn options() -> Result<Options, String> {
        let mut options = Options {
            port: DEFAULT_PORT,
            log_port: DEFAULT_LOG_PORT,
            bootconfig: DEFAULT_BOOTCONFIG.into(),
            cid: VMADDR_CID_HOST,
        };
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            let mut value = || args.next().ok_or(format!("{arg} needs a value"));
            match arg.as_str() {
                "--port" => {
                    let text = value()?;
                    options.port = text
                        .parse()
                        .map_err(|_| format!("--port {text} is not a port number"))?;
                }
                "--log-port" => {
                    let text = value()?;
                    options.log_port = text
                        .parse()
                        .map_err(|_| format!("--log-port {text} is not a port number"))?;
                }
                "--bootconfig" => options.bootconfig = value()?,
                "--cid" => {
                    let text = value()?;
                    options.cid = text
                        .parse()
                        .map_err(|_| format!("--cid {text} is not a vsock address"))?;
                }
                other => return Err(format!("unknown argument {other}")),
            }
        }
        Ok(options)
    }

    /// Registers the binder service the guest's clients call. Without it the daemon still
    /// holds the connection, so the host sees the guest, but no app task gets a window.
    #[cfg(target_os = "android")]
    fn serve_clients(router: &Arc<Router>) {
        match dsa_guest_channeld::binder::serve(Arc::clone(router)) {
            Ok(()) => say!(
                "serving {} to the guest's clients",
                dsa_guest_channeld::aidl::INSTANCE
            ),
            Err(why) => say!("the guest's clients cannot reach the daemon: {why}"),
        }
    }

    /// A Linux system other than Android has no servicemanager to register with.
    #[cfg(target_os = "android")]
    fn check_agent(peer: Peer) -> Result<(), String> {
        dsa_guest_channeld::binder::check_agent(peer)
    }

    /// A Linux system other than Android has no agent.
    #[cfg(not(target_os = "android"))]
    fn check_agent(_peer: Peer) -> Result<(), String> {
        Err("this system has no agent".to_string())
    }

    #[cfg(target_os = "android")]
    fn check_bluetooth_hal(peer: Peer) -> Result<(), String> {
        dsa_guest_channeld::binder::check_bluetooth_hal(peer)
    }

    /// A Linux system other than Android has no Bluetooth HAL.
    #[cfg(not(target_os = "android"))]
    fn check_bluetooth_hal(_peer: Peer) -> Result<(), String> {
        Err("this system has no Bluetooth HAL".to_string())
    }

    #[cfg(not(target_os = "android"))]
    fn serve_clients(_router: &Arc<Router>) {
        say!("no binder service off Android; only the connection runs");
    }

    /// Sets a system property through bionic, which hands it to init.
    #[cfg(target_os = "android")]
    fn set_property(name: &str, value: &str) -> Result<(), String> {
        use std::ffi::{c_char, c_int, CString};
        extern "C" {
            fn __system_property_set(name: *const c_char, value: *const c_char) -> c_int;
        }
        let (c_name, c_value) = (
            CString::new(name).map_err(|e| e.to_string())?,
            CString::new(value).map_err(|e| e.to_string())?,
        );
        // SAFETY: both are valid NUL-terminated strings that outlive the call.
        match unsafe { __system_property_set(c_name.as_ptr(), c_value.as_ptr()) } {
            0 => Ok(()),
            code => Err(format!("init refused {name}={value} ({code})")),
        }
    }

    /// Off Android there are no properties to set.
    #[cfg(not(target_os = "android"))]
    fn set_property(name: &str, _value: &str) -> Result<(), String> {
        Err(format!("there is no property {name} off Android"))
    }

    /// The daemon's side of the Google device ID exchange: the property the root helper
    /// answers through (`dsa-channeld.rc` runs it when the daemon sets the request).
    fn google_device_id_source() -> dsa_guest_channeld::google_device_id::DeviceIdSource {
        use dsa_guest_channeld::google_device_id::{DeviceIdSource, PROPERTY};
        DeviceIdSource::new(
            || read_property(PROPERTY),
            |value| {
                if let Err(why) = set_property(PROPERTY, value) {
                    say!("could not ask for the Google device ID: {why}");
                }
            },
        )
    }

    /// `--google-device-id`: says the Google Services Framework Android ID, which init runs as
    /// root in a domain of its own because the services' files are no one else's to read.
    fn google_device_id() -> i32 {
        dsa_guest_channeld::google_id_reader::run(
            std::path::Path::new(dsa_guest_channeld::google_id_reader::CHECKIN_PREFERENCES),
            &set_property,
        )
    }

    /// Tells the router once Android has finished booting. Init sets the property the daemon
    /// may read when `sys.boot_completed` is set (`dsa-channeld.rc`). The property lasts for
    /// the boot, and the daemon restarts within it, so a late look still sees it.
    #[cfg(target_os = "android")]
    fn watch_boot(router: Arc<Router>) {
        wait_for_property(c"vendor.dsa.boot_completed", |value| value == "1");
        say!("Android has finished booting");
        router.boot_completed();
    }

    /// Returns once `done` holds for the value of the property `name`, waking only when the
    /// property changes (or, while it does not exist yet, when any property changes), never on
    /// a timer.
    #[cfg(target_os = "android")]
    fn wait_for_property(name: &std::ffi::CStr, done: impl Fn(&str) -> bool) {
        wait_for_property_until(name, done, None);
    }

    /// As [`wait_for_property`], but gives up once `limit` has passed: `true` when `done`
    /// held, `false` when the time ran out first. A change of the property ends the wait at
    /// once; nothing wakes it in between.
    #[cfg(target_os = "android")]
    fn wait_for_property_until(
        name: &std::ffi::CStr,
        done: impl Fn(&str) -> bool,
        limit: Option<std::time::Duration>,
    ) -> bool {
        use std::ffi::{c_char, c_void};
        extern "C" {
            fn __system_property_find(name: *const c_char) -> *const c_void;
            fn __system_property_serial(info: *const c_void) -> u32;
            fn __system_property_area_serial() -> u32;
            fn __system_property_wait(
                info: *const c_void,
                old_serial: u32,
                new_serial: *mut u32,
                timeout: *const c_void,
            ) -> bool;
        }
        let text = name.to_string_lossy();
        let deadline = limit.map(|limit| std::time::Instant::now() + limit);
        loop {
            // The serial is taken before the value is read, so a change in between still ends
            // the wait at once. While the property does not exist, its creation changes the
            // serial of the whole area, which is taken before looking for it.
            // SAFETY: bionic's property calls, with a NUL-terminated name.
            let area = unsafe { __system_property_area_serial() };
            let info = unsafe { __system_property_find(name.as_ptr()) };
            let serial = if info.is_null() {
                area
            } else {
                // SAFETY: `info` came from bionic and lives as long as the process.
                unsafe { __system_property_serial(info) }
            };
            if done(&read_property(&text)) {
                return true;
            }
            let left = match deadline {
                None => None,
                Some(at) => match at.checked_duration_since(std::time::Instant::now()) {
                    Some(left) if !left.is_zero() => Some(libc::timespec {
                        tv_sec: left.as_secs() as libc::time_t,
                        tv_nsec: left.subsec_nanos() as libc::c_long,
                    }),
                    _ => return false,
                },
            };
            let timeout = left.as_ref().map_or(std::ptr::null(), |left| {
                left as *const libc::timespec as *const c_void
            });
            let mut changed = 0u32;
            // SAFETY: a null `info` waits on the area's serial; a null timeout waits until a
            // change, and otherwise `timeout` points at a timespec that outlives the call.
            unsafe { __system_property_wait(info, serial, &mut changed, timeout) };
        }
    }

    /// Counts a device port the host has just started listening on, where the guest's HALs
    /// wait for it (`dsa_guest_channeld::device_ports`).
    #[cfg(target_os = "android")]
    fn count_device_port(port: u32) {
        use dsa_guest_channeld::device_ports::{next_count, PROPERTY};
        let value = next_count(&read_property(PROPERTY));
        match set_property(PROPERTY, &value) {
            Ok(()) => {
                say!("the host listens on device port {port}; the HALs may connect ({value})")
            }
            Err(why) => say!("could not tell the HALs the host listens on port {port}: {why}"),
        }
    }

    /// Gives the count of the host's device ports a value when it has none, so the HALs that
    /// started before the daemon wait on it rather than on every property.
    #[cfg(target_os = "android")]
    fn start_device_port_count() {
        use dsa_guest_channeld::device_ports::{first_value, PROPERTY};
        if let Some(value) = first_value(&read_property(PROPERTY)) {
            if let Err(why) = set_property(PROPERTY, value) {
                say!("could not start the count of the host's device ports: {why}");
            }
        }
    }

    /// Off Android there is no HAL to tell.
    #[cfg(not(target_os = "android"))]
    fn count_device_port(_port: u32) {}

    #[cfg(not(target_os = "android"))]
    fn start_device_port_count() {}

    /// A Linux system other than Android has no such property.
    #[cfg(not(target_os = "android"))]
    fn watch_boot(_router: Arc<Router>) {}

    /// Tells the agent each value the property `name` takes (`agent_properties`), waking only
    /// when it changes.
    #[cfg(target_os = "android")]
    fn watch_agent_property(router: Arc<Router>, name: &'static str) {
        let Ok(c_name) = std::ffi::CString::new(name) else {
            return;
        };
        let mut last = read_property(name);
        router.agent_property(name, &last);
        loop {
            let seen = std::cell::RefCell::new(String::new());
            wait_for_property(&c_name, |value| {
                let changed = value != last;
                if changed {
                    *seen.borrow_mut() = value.to_string();
                }
                changed
            });
            last = seen.into_inner();
            router.agent_property(name, &last);
        }
    }

    /// A Linux system other than Android has no such properties.
    #[cfg(not(target_os = "android"))]
    fn watch_agent_property(_router: Arc<Router>, _name: &'static str) {}

    /// Has init start adbd (developer mode on) or stop it (`dsa-channeld.rc`). Only init may
    /// start a service; the daemon sets the property it watches.
    #[cfg(target_os = "android")]
    fn switch_adb(on: bool) {
        let value = if on { "1" } else { "0" };
        match set_property("vendor.dsa.adb", value) {
            Ok(()) => say!(
                "developer mode is {}",
                if on { "on: adbd starts" } else { "off" }
            ),
            Err(why) => say!("could not switch adbd for developer mode: {why}"),
        }
    }

    /// Reads a system property through bionic; empty when it is unset.
    #[cfg(target_os = "android")]
    fn read_property(name: &str) -> String {
        use std::ffi::{c_char, c_int, CStr, CString};
        extern "C" {
            fn __system_property_get(name: *const c_char, value: *mut c_char) -> c_int;
        }
        /// bionic's `PROP_VALUE_MAX`.
        const VALUE_MAX: usize = 92;
        let Ok(name) = CString::new(name) else {
            return String::new();
        };
        let mut value = [0 as c_char; VALUE_MAX];
        // SAFETY: a NUL-terminated name and a buffer of the size bionic writes at most.
        unsafe { __system_property_get(name.as_ptr(), value.as_mut_ptr()) };
        // SAFETY: bionic leaves a NUL-terminated string there, empty if the property is unset.
        unsafe { CStr::from_ptr(value.as_ptr()) }
            .to_string_lossy()
            .into_owned()
    }

    /// A Linux system other than Android has no system properties.
    #[cfg(not(target_os = "android"))]
    fn read_property(_name: &str) -> String {
        String::new()
    }

    /// Off Android there is no adbd to switch.
    #[cfg(not(target_os = "android"))]
    fn switch_adb(_on: bool) {}

    #[cfg(target_os = "android")]
    fn switch_su_helper(on: bool) -> Result<(), String> {
        set_property("vendor.dsa.root_elevation", if on { "1" } else { "0" })
    }

    #[cfg(not(target_os = "android"))]
    fn switch_su_helper(_on: bool) -> Result<(), String> {
        Err("Android init is not available".into())
    }

    /// Has init mount the host's folders the host shares and take the others away
    /// (`dsa-channeld.rc` runs `dsa-channeld --share-mount` as root when the property changes).
    #[cfg(target_os = "android")]
    fn switch_shares(sharing: &dsa_protocol::control::FileSharing) {
        use dsa_guest_channeld::share_mount::{property_value, PROPERTY};
        let value = property_value(sharing);
        match set_property(PROPERTY, &value) {
            Ok(()) => say!("the host's shared folders: {value}"),
            Err(why) => say!("could not have the host's folders mounted: {why}"),
        }
    }

    #[cfg(not(target_os = "android"))]
    fn switch_shares(_sharing: &dsa_protocol::control::FileSharing) {}

    /// Has init serve the shared storage to the host (`dsa-channeld.rc` restarts the files
    /// service when the property changes).
    #[cfg(target_os = "android")]
    fn switch_android_files(files: &dsa_protocol::control::AndroidFiles) {
        use dsa_guest_channeld::android_files::{property_value, PROPERTY};
        let value = property_value(files);
        match set_property(PROPERTY, &value) {
            Ok(()) => say!(
                "Android's files are {}",
                if value == "off" {
                    "not served"
                } else {
                    "served to the host"
                }
            ),
            Err(why) => say!("could not serve Android's files: {why}"),
        }
    }

    #[cfg(not(target_os = "android"))]
    fn switch_android_files(_files: &dsa_protocol::control::AndroidFiles) {}

    /// Makes Android's system certificates hold the root certificates the host added, and no
    /// other of the host's: in the tmpfs folders `dsa-cacerts.rc` binds over Android's, so
    /// every app sees the change at once.
    #[cfg(target_os = "android")]
    fn install_host_certificates(certificates: &dsa_protocol::control::HostCertificates) {
        use dsa_guest_channeld::cacerts::Installer;
        let wanted = if certificates.enabled {
            certificates.certificates.clone()
        } else {
            Vec::new()
        };
        let report = Installer::of_system().install(&wanted);
        say!(
            "the host's root certificates: {} added, {} kept, {} taken away, {} already trusted",
            report.added.len(),
            report.kept.len(),
            report.removed.len(),
            report.already_trusted
        );
        for problem in &report.problems {
            say!("the host's root certificates: {problem}");
        }
    }

    /// Off Android there are no system certificate folders to add to.
    #[cfg(not(target_os = "android"))]
    fn install_host_certificates(_certificates: &dsa_protocol::control::HostCertificates) {}

    /// Has init hand the kernel where the memory the host shares for decoded video pictures is
    /// (`dsa-memory.rc`): only init may write the driver's parameter.
    #[cfg(target_os = "android")]
    fn map_shared_memory(region: &dsa_protocol::control::GuestSharedMemory) {
        use dsa_guest_channeld::shared_memory::{
            print_property_value, property_value, GraphicsRegions, GRAPHICS_PROPERTY,
            PRINT_PROPERTY, PROPERTY,
        };
        // The graphics memory comes as two regions, which the kernel takes in one value.
        if GraphicsRegions::is_graphics(region) {
            static GRAPHICS: std::sync::Mutex<Option<GraphicsRegions>> =
                std::sync::Mutex::new(None);
            let value = GRAPHICS
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_or_insert_with(GraphicsRegions::default)
                .take(region);
            if let Some(value) = value {
                match set_property(GRAPHICS_PROPERTY, &value) {
                    Ok(()) => say!("the host shares graphics memory: {value}"),
                    Err(why) => {
                        say!(
                            "host-visible graphics memory comes through the graphics stream: {why}"
                        )
                    }
                }
            }
            return;
        }
        if let Some(value) = print_property_value(region) {
            match set_property(PRINT_PROPERTY, &value) {
                Ok(()) => say!(
                    "the host shares {} MiB for print documents at {:#x}",
                    region.length >> 20,
                    region.guest_physical_address
                ),
                Err(why) => say!("print documents come through the control channel: {why}"),
            }
            return;
        }
        let Some(value) = property_value(region) else {
            say!(
                "the host shares memory named {:?}, which this guest does not use",
                region.name
            );
            return;
        };
        match set_property(PROPERTY, &value) {
            Ok(()) => say!(
                "the host shares {} MiB for decoded video pictures at {:#x}",
                region.length >> 20,
                region.guest_physical_address
            ),
            Err(why) => say!("decoded video pictures come through the video port: {why}"),
        }
    }

    #[cfg(not(target_os = "android"))]
    fn map_shared_memory(_region: &dsa_protocol::control::GuestSharedMemory) {}

    /// Hands idle memory back to the host: every so often, decides whether the guest should
    /// reclaim now (see `reclaim`), and has init do it. Only init may write the
    /// kernel's memory controls; the daemon only asks.
    #[cfg(target_os = "android")]
    fn reclaim_idle_memory(router: Arc<Router>) {
        use dsa_guest_channeld::pageout::Status;
        use dsa_guest_channeld::reclaim::system::MemoryWakes;
        use dsa_guest_channeld::reclaim::{
            file_refaults_kb, memory_pressure, next_look, package_running, reclaim_outcome_line,
            trim_counters_line, MemInfo, ReadFailures, Reason, ReclaimPolicy, Reclaimer,
            VmCounters, EXIT_WAIT_LIMIT, OUTCOME_WAIT_LIMIT, RECLAIM_PROPERTY,
            RECLAIM_STEP_PROPERTY, TRIM_PROPERTY, TRIM_SIZE_PROPERTY, TRIM_SWAPPINESS_PROPERTY,
        };
        // The processes of `packages` that run now, each as a pidfd that becomes readable the
        // moment the process exits, with the app memory it has resident, in KiB.
        fn package_processes(
            failures: &mut ReadFailures,
            packages: &[String],
        ) -> Vec<(std::os::fd::OwnedFd, u64)> {
            use std::os::fd::FromRawFd;
            let listing = std::fs::read_dir("/proc");
            if let Some(line) = failures.note(
                "/proc",
                &listing,
                "a closed app's memory is reclaimed without waiting for its processes to exit",
            ) {
                say!("{line}");
            }
            let Ok(entries) = listing else {
                return Vec::new();
            };
            entries
                .flatten()
                .filter_map(|e| e.file_name().to_str()?.parse::<libc::pid_t>().ok())
                .filter(|pid| {
                    std::fs::read(format!("/proc/{pid}/cmdline")).is_ok_and(|bytes| {
                        let line = [String::from_utf8_lossy(&bytes).into_owned()];
                        packages.iter().any(|p| package_running(&line, p))
                    })
                })
                .filter_map(|pid| {
                    // pidfd_open's number, the same on every architecture since Linux 5.1.
                    const SYS_PIDFD_OPEN: libc::c_long = 434;
                    // SAFETY: pidfd_open takes a pid and flags and returns a new descriptor.
                    let fd = unsafe { libc::syscall(SYS_PIDFD_OPEN, pid, 0) };
                    if fd < 0 {
                        // ESRCH: it has exited already.
                        let error = std::io::Error::last_os_error();
                        if error.raw_os_error() != Some(libc::ESRCH) {
                            say!(
                                "cannot watch process {pid} for its exit ({error}): the reclaim \
                                 does not wait for it"
                            );
                        }
                        return None;
                    }
                    // SAFETY: the descriptor was just made and nothing else owns it.
                    let fd = unsafe { std::os::fd::OwnedFd::from_raw_fd(fd as i32) };
                    let held_kb = std::fs::read_to_string(format!("/proc/{pid}/status"))
                        .map_or(0, |text| Status::parse(&text).rss_anon_kb);
                    Some((fd, held_kb))
                })
                .collect()
        }
        // Waits until every one of `processes` has exited, or `limit` has passed, and says how
        // much app memory those that exited had resident, in KiB.
        fn wait_for_exits(
            mut processes: Vec<(std::os::fd::OwnedFd, u64)>,
            limit: std::time::Duration,
        ) -> u64 {
            use std::os::fd::AsRawFd;
            let mut freed_kb = 0u64;
            let deadline = std::time::Instant::now() + limit;
            while !processes.is_empty() {
                let left = deadline.saturating_duration_since(std::time::Instant::now());
                if left.is_zero() {
                    return freed_kb;
                }
                let mut fds: Vec<libc::pollfd> = processes
                    .iter()
                    .map(|(fd, _)| libc::pollfd {
                        fd: fd.as_raw_fd(),
                        events: libc::POLLIN,
                        revents: 0,
                    })
                    .collect();
                let millis = left.as_millis().clamp(1, i32::MAX as u128) as i32;
                // SAFETY: the vector lives through the call and its length is passed with it.
                let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, millis) };
                if n < 0 {
                    if std::io::Error::last_os_error().raw_os_error() == Some(libc::EINTR) {
                        continue;
                    }
                    return freed_kb;
                }
                let exited: Vec<bool> = fds.iter().map(|fd| fd.revents != 0).collect();
                let mut exited = exited.into_iter();
                processes.retain(|(_, held_kb)| {
                    let exited = exited.next().unwrap_or(false);
                    if exited {
                        freed_kb = freed_kb.saturating_add(*held_kb);
                    }
                    !exited
                });
            }
            freed_kb
        }
        // SAFETY: sysconf has no preconditions.
        let page_kb = (unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64) / 1024;
        let start = std::time::Instant::now();
        let mut reclaimer = Reclaimer::new(ReclaimPolicy::default()).paced_by_events();
        let mut failures = ReadFailures::default();
        let mut closed = router.apps_closed();
        // The second zram device's size last asked for, so init is asked only on a change.
        let mut zram_extra = ZramExtra::default();
        // What /proc/vmstat counted at the last trim, so each trim's line says what was read
        // back and swapped since.
        let mut last_trim_counters: Option<VmCounters> = None;
        // Whether the loop devices have been logged since Android booted, and whether the last
        // look let a due trim wait (logged once a stretch).
        let mut loops_logged = false;
        let mut trim_waiting = false;
        // Between looks the thread sleeps on the router's events and the kernel's I/O stall
        // trigger, without a limit unless a decision waits for time (see `next_look`).
        let mut wait: Box<dyn FnMut(Option<std::time::Duration>) -> bool> =
            match MemoryWakes::open(&router) {
                Ok(mut wakes) => {
                    for note in wakes.take_notes() {
                        say!("{note}");
                    }
                    Box::new(move |timeout| {
                        let event = wakes.wait(timeout);
                        for note in wakes.take_notes() {
                            say!("{note}");
                        }
                        event
                    })
                }
                Err(error) => {
                    say!(
                        "WARNING: cannot make the reclaim's eventfd ({error}): it waits on the \
                         router's events alone, and cache the system's own processes read waits \
                         for the next task or app event"
                    );
                    let router = Arc::clone(&router);
                    let mut seen = router.memory_changes();
                    Box::new(move |timeout| {
                        let now = router.wait_for_memory_change(
                            seen,
                            dsa_guest_channeld::router::MemoryFollow::Memory,
                            timeout,
                        );
                        let event = now != seen;
                        seen = now;
                        event
                    })
                }
            };
        let mut last_look: Option<std::time::Duration> = None;
        // The first look comes at once.
        let mut event = true;
        loop {
            let now = start.elapsed();
            let app_closed = router.apps_closed() != closed;
            // An app's last window closing is looked at the moment it comes; anything else at
            // the reclaim's pace, and only when something happened or a decision is due.
            if !app_closed {
                let next = next_look(now, last_look, event, reclaimer.next_due());
                if next.is_none_or(|at| at > now) {
                    if wait(next.map(|at| at - now)) {
                        event = true;
                    }
                    continue;
                }
            }
            event = false;
            last_look = Some(now);
            // What a closed app's processes held, once they have exited.
            let mut freed_by_exit_kb = 0;
            if app_closed {
                closed = router.apps_closed();
                // An app's last window closed: the agent ends its processes, and what they
                // held and the cache they read go back to the host now, not at the next look.
                // The reclaim starts the moment the processes have exited, so it frees what
                // they held; one that the agent keeps (a widget, a foreground service) holds
                // it back by EXIT_WAIT_LIMIT at most.
                let packages = router.take_closed_packages();
                let waited = std::time::Instant::now();
                freed_by_exit_kb =
                    wait_for_exits(package_processes(&mut failures, &packages), EXIT_WAIT_LIMIT);
                say!(
                    "{} closed: returning its memory to the host ({} ms after its window)",
                    packages.join(", "),
                    waited.elapsed().as_millis()
                );
            }
            let memory = match std::fs::read_to_string("/proc/meminfo") {
                Ok(text) => MemInfo::parse(&text),
                Err(error) => {
                    say!("cannot read /proc/meminfo, so idle memory is not reclaimed: {error}");
                    return;
                }
            };
            ask_for_zram_extra(&memory, &mut zram_extra);
            let tasks = router.tasks_in_use();
            reclaimer.host_short(router.host_memory_low());
            // Pressure stall information is optional in the kernel: unreadable counts as busy.
            let psi = std::fs::read_to_string("/proc/pressure/memory");
            if let Some(line) = failures.note(
                "/proc/pressure/memory",
                &psi,
                "the guest counts as under memory pressure and the gradual trim never runs",
            ) {
                say!("{line}");
            }
            let pressure = psi.map(|text| memory_pressure(&text, 5.0)).unwrap_or(true);
            // Evicted cache read back says the working set is larger than the trim assumed.
            let vmstat = std::fs::read_to_string("/proc/vmstat");
            if let Some(line) = failures.note(
                "/proc/vmstat",
                &vmstat,
                "the trim cannot tell when it evicted cache the guest still uses",
            ) {
                say!("{line}");
            }
            // What Android reads back while it boots and settles is not an app's working set.
            let booted = read_property("vendor.dsa.boot_completed") == "1";
            reclaimer.booted(booted);
            // Once Android has booted, every loop device it uses is set up (the APEX images):
            // say which read their backing file with direct I/O, since a backing file read
            // without it is cached a second time.
            if booted && !loops_logged {
                loops_logged = true;
                let mountinfo = std::fs::read_to_string("/proc/self/mountinfo").unwrap_or_default();
                say!(
                    "{}",
                    dsa_guest_channeld::loop_devices::summary_line(
                        &dsa_guest_channeld::loop_devices::read(),
                        &mountinfo
                    )
                );
            }
            let learnt_before = reclaimer.learns_working_set();
            // Nor is what an app reads while it starts; a minimized task keeps less cache.
            let launching_before = reclaimer.launching();
            reclaimer.tasks_seen(start.elapsed(), tasks, router.tasks_shown());
            if reclaimer.launching() != launching_before {
                say!(
                    "{}",
                    if reclaimer.launching() {
                        "an app is starting: the trim waits until it has started, and what it \
                         reads back for the next minute does not raise the working set target"
                    } else {
                        "the app has started: evicted page cache read back raises the working \
                         set target again"
                    }
                );
            }
            let vmstat = vmstat.ok();
            let backoff_before = reclaimer.trim_backoff();
            if let Some(refaults) = vmstat
                .as_deref()
                .and_then(|text| file_refaults_kb(text, page_kb))
            {
                reclaimer.refaults(refaults);
            }
            if reclaimer.trim_backoff() > backoff_before {
                say!(
                    "the last trim is being read back ({tasks} tasks in use): the next trim waits \
                     {} s after it, working set target {} MiB",
                    reclaimer.trim_backoff().as_secs(),
                    reclaimer.working_set_target_kb() / 1024
                );
            }
            if let Some(learnt) = reclaimer.take_read_back_learnt() {
                say!(
                    "most of the last trim came back within a minute ({} of its {} MiB, {tasks} \
                     tasks in use): the apps use {} MiB of page cache, working set target {} MiB",
                    learnt.back_kb / 1024,
                    learnt.took_kb / 1024,
                    learnt.need_kb / 1024,
                    reclaimer.working_set_target_kb() / 1024
                );
            }
            if reclaimer.learns_working_set() != learnt_before {
                say!(
                    "Android has settled after its boot: evicted page cache read back now raises \
                     the working set target (now {} MiB)",
                    reclaimer.working_set_target_kb() / 1024
                );
            }
            let reason = if app_closed {
                reclaimer.app_closed(start.elapsed(), tasks, &memory)
            } else {
                reclaimer.decide_under(start.elapsed(), tasks, &memory, pressure)
            };
            // A due trim that waits because its cache is being read back: said once a stretch,
            // with what was read from the disks since the last trim, so the log shows the trim
            // that did not run as well as those that did.
            match reclaimer.trim_skipped() {
                Some(skip) if !trim_waiting => {
                    trim_waiting = true;
                    let since = vmstat
                        .as_deref()
                        .map(|text| {
                            trim_counters_line(
                                last_trim_counters.as_ref(),
                                &VmCounters::parse(text, page_kb),
                            )
                        })
                        .unwrap_or_else(|| "nothing read back is known".to_string());
                    say!(
                        "the trim waits ({tasks} tasks in use): {} MiB of evicted page cache was \
                         read back in the last minute, at least half of the {} MiB it would take \
                         down to the working set target of {} MiB; {since}",
                        skip.read_back_kb / 1024,
                        skip.would_take_kb / 1024,
                        skip.target_kb / 1024
                    );
                }
                Some(_) => {}
                None => trim_waiting = false,
            }
            if let Some(reason) = reason {
                let property = if reason == Reason::Gradual {
                    let size = reclaimer.trim_mib().to_string();
                    let swappiness = reclaimer.trim_swappiness();
                    let counters = vmstat
                        .as_deref()
                        .map(|text| VmCounters::parse(text, page_kb));
                    let since = counters
                        .map(|now| trim_counters_line(last_trim_counters.as_ref(), &now))
                        .unwrap_or_else(|| "nothing read back is known".to_string());
                    if counters.is_some() {
                        last_trim_counters = counters;
                    }
                    say!(
                        "trimming {size} MiB of cold page cache (working set target {} MiB, \
                         swappiness {swappiness}, wait between trims {} s); {since}",
                        reclaimer.working_set_target_kb() / 1024,
                        reclaimer.trim_backoff().as_secs()
                    );
                    if let Err(why) = set_property(TRIM_SIZE_PROPERTY, &size) {
                        say!("could not size the trim: {why}");
                        continue;
                    }
                    if let Err(why) =
                        set_property(TRIM_SWAPPINESS_PROPERTY, &swappiness.to_string())
                    {
                        say!("could not set the trim's swappiness: {why}");
                        continue;
                    }
                    TRIM_PROPERTY
                } else {
                    // 0 while tasks are open, unless the host is short and the cache is already
                    // down to their working set: init drops the cache and moves nothing to zram.
                    let step = reclaimer
                        .anonymous_step_mib(reason, tasks, &memory)
                        .to_string();
                    if let Err(why) = set_property(RECLAIM_STEP_PROPERTY, &step) {
                        say!("could not size the reclaim: {why}");
                        continue;
                    }
                    if step == "0" {
                        say!("the reclaim takes page cache only; no app memory goes to zram");
                    }
                    RECLAIM_PROPERTY
                };
                // A repeat in an idle stretch says what low it grew from, so the log shows how
                // often the idle reclaim runs again and what each run costs.
                let repeat = match (reason, reclaimer.idle_grew_from_kb()) {
                    (Reason::Idle, Some(floor)) => format!(
                        "; again in this idle stretch, {} MiB reclaimable grown from a low of {} \
                         MiB, first found grown back {} s after the last reclaim; the next repeat \
                         waits at least {} s",
                        memory.reclaimable_kb() / 1024,
                        floor / 1024,
                        reclaimer
                            .idle_regrown_after()
                            .map_or(0, |after| after.as_secs()),
                        reclaimer.idle_repeat_wait().as_secs()
                    ),
                    // So does a repeat while the host stays short.
                    (Reason::HostShort, _) => match reclaimer.host_short_regrown_after() {
                        Some(after) => format!(
                            "; again while the host is short, first found grown back {} s after \
                             the last reclaim; the next repeat waits at least {} s",
                            after.as_secs(),
                            reclaimer.host_short_wait().as_secs()
                        ),
                        None => String::new(),
                    },
                    _ => String::new(),
                };
                say!(
                    "reclaiming the guest's memory ({reason:?}, {tasks} tasks in use): {} MiB \
                     droppable and {} MiB anonymous of {} MiB in use{repeat}",
                    memory.droppable_kb() / 1024,
                    memory.anon_pages_kb / 1024,
                    memory.used_kb() / 1024
                );
                let before = reading(memory);
                let asked = std::time::Instant::now();
                if let Err(why) = set_property(property, "1") {
                    say!("could not ask init to reclaim: {why}");
                    continue;
                }
                // init sets the property back to 0 once every step has run; then what each
                // step returned shows in the numbers. The property's change ends the wait.
                match std::ffi::CString::new(property) {
                    Ok(name) => {
                        wait_for_property_until(
                            &name,
                            |value| value != "1",
                            Some(OUTCOME_WAIT_LIMIT),
                        );
                    }
                    Err(why) => say!("cannot wait for {property}: {why}"),
                }
                let Ok(text) = std::fs::read_to_string("/proc/meminfo") else {
                    continue;
                };
                let after = reading(MemInfo::parse(&text));
                let what = if reason == Reason::Gradual {
                    "the working set trim".to_string()
                } else {
                    format!("the reclaim ({reason:?})")
                };
                say!(
                    "{}",
                    reclaim_outcome_line(&what, &before, &after, asked.elapsed())
                );
                // The memory is back with the guest's free memory: the host hears it now, and
                // may take back what it added.
                report_memory_now(
                    &router,
                    MemoryReportReason::Reclaim,
                    freed_by_exit_kb.saturating_add(before.given_back_kb(&after)),
                );
                // What went to zram may go on to its backing device: the writeback looks again.
                router.reclaimed();
            } else if app_closed {
                // A closed app's processes have exited and nothing more is reclaimed: what
                // they held is free now.
                report_memory_now(&router, MemoryReportReason::AppExit, freed_by_exit_kb);
            }
        }
    }

    /// What the daemon has asked of the second zram device and said of the first.
    #[cfg(target_os = "android")]
    #[derive(Default)]
    struct ZramExtra {
        /// The second device's size last asked for, so init is asked only on a change.
        asked: Option<u64>,
        /// zram0's size has been logged.
        told_zram0: bool,
        /// When the daemon last looked whether zram1 is larger than needed and empty.
        looked_at_zram1: Option<std::time::Instant>,
    }

    /// Asks init for a second zram device when the guest has more memory than zram0 was sized
    /// for at boot, and for none when it is back (see `zram_grow`), and again, once a minute at
    /// most, while zram1 is larger than needed and has emptied. zram0 not yet on asks nothing.
    #[cfg(target_os = "android")]
    fn ask_for_zram_extra(memory: &dsa_guest_channeld::reclaim::MemInfo, state: &mut ZramExtra) {
        use dsa_guest_channeld::zram_grow::{
            ask_again, extra_mib, stored_bytes, REASK_INTERVAL, ZRAM_EXTRA_PROPERTY, ZRAM_PERCENT,
        };
        const ZRAM1: &str = "/sys/devices/virtual/block/zram1";
        let zram0 = std::fs::read_to_string("/sys/devices/virtual/block/zram0/disksize")
            .ok()
            .and_then(|v| v.trim().parse::<u64>().ok())
            .unwrap_or(0);
        if zram0 == 0 {
            return;
        }
        if !state.told_zram0 {
            state.told_zram0 = true;
            say!(
                "zram0 swaps {} MiB, {ZRAM_PERCENT}% of the memory it was sized for; the guest has {} MiB",
                zram0 / (1024 * 1024),
                memory.mem_total_kb / 1024
            );
        }
        let target = extra_mib(memory.mem_total_kb, zram0);
        let asked = &mut state.asked;
        if *asked == Some(target) || (asked.is_none() && target == 0) {
            // Nothing new to ask. The helper leaves a zram1 larger than the target while it holds
            // pages; once it is empty it is asked again, and a daemon started again finds a zram1
            // its last run asked for the same way.
            if state
                .looked_at_zram1
                .is_some_and(|at| at.elapsed() < REASK_INTERVAL)
            {
                return;
            }
            state.looked_at_zram1 = Some(std::time::Instant::now());
            let zram1_mib = std::fs::read_to_string(format!("{ZRAM1}/disksize"))
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(0)
                / (1024 * 1024);
            if zram1_mib == 0 {
                return;
            }
            let stored = std::fs::read_to_string(format!("{ZRAM1}/mm_stat"))
                .map(|text| stored_bytes(&text))
                .unwrap_or(u64::MAX);
            if !ask_again(target, zram1_mib, stored) {
                return;
            }
            say!(
                "zram1 swaps {zram1_mib} MiB and holds {} KiB, where {target} MiB is needed: asking \
                 init again to cut it back",
                stored / 1024
            );
            if let Err(why) = set_property(ZRAM_EXTRA_PROPERTY, &target.to_string()) {
                say!("could not ask init for zram1: {why}");
            } else {
                *asked = Some(target);
            }
            return;
        }
        say!(
            "the guest has {} MiB, zram0 swaps {} MiB: asking for a second zram device of {target} MiB",
            memory.mem_total_kb / 1024,
            zram0 / (1024 * 1024)
        );
        match set_property(ZRAM_EXTRA_PROPERTY, &target.to_string()) {
            Ok(()) => *asked = Some(target),
            Err(why) => say!("could not ask init for zram1: {why}"),
        }
    }

    /// The readings around a reclaim: `memory`, with zram's and free page reporting's own
    /// numbers when they can be read.
    #[cfg(target_os = "android")]
    fn reading(
        memory: dsa_guest_channeld::reclaim::MemInfo,
    ) -> dsa_guest_channeld::reclaim::ReclaimReading {
        use dsa_guest_channeld::reclaim::ReclaimCounters;
        use dsa_guest_channeld::writeback::{ZramStat, ZRAM};
        let mm_stat = std::fs::read_to_string(format!("{ZRAM}/mm_stat")).unwrap_or_default();
        let zram = ZramStat::parse(&mm_stat).map(|stat| (stat.orig_kb, stat.mem_used_kb));
        // SAFETY: sysconf has no preconditions.
        let page_kb = (unsafe { libc::sysconf(libc::_SC_PAGESIZE) }.max(4096) as u64) / 1024;
        let counters = std::fs::read_to_string("/proc/vmstat")
            .ok()
            .map(|vmstat| ReclaimCounters::parse(&vmstat, &mm_stat, page_kb));
        let reported_kb =
            std::fs::read_to_string("/sys/module/page_reporting/parameters/reported_kb")
                .ok()
                .and_then(|text| text.trim().parse().ok());
        dsa_guest_channeld::reclaim::ReclaimReading {
            memory,
            zram,
            reported_kb,
            counters,
        }
    }

    /// Off Android there is no init to ask, and the host is not Hyper-V.
    #[cfg(not(target_os = "android"))]
    fn reclaim_idle_memory(_router: Arc<Router>) {}

    /// Pages an app that no window shows back out to zram a few seconds after something woke
    /// it (see `pageout`), instead of leaving what the wake read back resident until the next
    /// idle reclaim. Logs what each pageout returned. Starts once Android has booted, so the
    /// boot's own work is left alone, and stops for good if the kernel or the policy refuses it.
    /// Between looks it sleeps until an app's process starts, exits, freezes, thaws or runs
    /// where it is (the CPU stall trigger on its group), or a decision falls due, and without a
    /// limit while none is.
    #[cfg(target_os = "android")]
    fn page_out_after_wakes(router: Arc<Router>) {
        use dsa_guest_channeld::pageout::system::{
            page_out, samples, samples_of, KernelWakes, Refused,
        };
        use dsa_guest_channeld::pageout::{
            is_resident_service, watch, Pageout, PageoutPolicy, Wake, SAMPLE_INTERVAL,
        };
        use std::ops::ControlFlow;
        // The daemon runs ahead of apps so pointer events never wait; a pageout is work that
        // may wait for them, so this thread runs behind them.
        // SAFETY: setpriority on this thread's own id has no other effect.
        unsafe {
            libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, 10);
        }
        wait_for_property(c"vendor.dsa.boot_completed", |value| value == "1");
        let start = std::time::Instant::now();
        let mut pageout = Pageout::new(PageoutPolicy::default());
        let mut unreadable = false;
        let mut wakes = KernelWakes::open();
        for note in wakes.take_notes() {
            say!("{note}");
        }
        // What the batch of pageouts under way gave back so far.
        let mut given_back_kb = 0u64;
        let mut look = |pageout: &mut Pageout,
                        unreadable: &mut bool,
                        wake: &Wake|
         -> ControlFlow<(), Option<std::time::Duration>> {
            // An app's process started, exited, froze, thawed or ran: what it did may have
            // grown the guest's memory, so the reclaim and the writeback look again. A wake
            // for a decision falling due here moved nothing.
            if !matches!(wake, Wake::Due) {
                router.memory_changed();
            }
            if let Wake::Ran(pids) = wake {
                // Only these processes ran where they were: read them alone. Their quiet period
                // starts now, and the look it falls due at pages them out.
                let ran = samples_of(pids);
                let now = start.elapsed();
                pageout.ran(now, &ran, &router.task_packages());
                return ControlFlow::Continue(pageout.next_look(now));
            }
            let looked = match samples() {
                Ok(looked) => {
                    *unreadable = false;
                    looked
                }
                Err(error) => {
                    if !*unreadable {
                        say!("cannot list the processes, so no app is paged out after it wakes: {error}");
                        *unreadable = true;
                    }
                    // Listing /proc failing is not an event the kernel tells of: try again.
                    return ControlFlow::Continue(Some(SAMPLE_INTERVAL));
                }
            };
            let windows = router.task_packages();
            let now = start.elapsed();
            for target in pageout.look(now, &looked, &windows) {
                let resident = is_resident_service(&target.name);
                match page_out(&target) {
                    Ok(done) => {
                        given_back_kb += done.before.paged_out_kb(&done.after);
                        pageout.paged(target.pid, done.after.rss_anon_kb);
                        // The wait grows while each wake reads back all a pageout took.
                        let wait = pageout
                            .interval(target.pid)
                            .map_or(0, |wait| wait.as_secs());
                        say!(
                            "paged out {} (pid {}, oom_score_adj {}{}) after it woke: resident \
                             anonymous {} -> {} MiB, swapped out {} -> {} MiB, {} MiB asked for, \
                             {} ranges refused, {} ms; the next pageout of it waits at least \
                             {wait} s",
                            target.name,
                            target.pid,
                            target.oom_score_adj,
                            if resident {
                                ", resident service"
                            } else if target.google_play {
                                ", Google Play services"
                            } else {
                                ""
                            },
                            done.before.rss_anon_kb / 1024,
                            done.after.rss_anon_kb / 1024,
                            done.before.swap_kb / 1024,
                            done.after.swap_kb / 1024,
                            done.advised_bytes / (1024 * 1024),
                            done.refused_ranges,
                            done.took.as_millis()
                        );
                    }
                    Err(Refused::Skipped(_)) => {}
                    Err(Refused::NotAllowed(why)) if resident => {
                        // The resident services run under other users and SELinux domains than
                        // the apps: a refusal for one says nothing about the apps.
                        say!(
                            "WARNING: {why}. The resident services stay resident after they wake \
                             until the next idle reclaim; apps are still paged out."
                        );
                        pageout.stop_resident_services();
                    }
                    Err(Refused::NotAllowed(why)) => {
                        say!(
                            "WARNING: {why}. Apps woken in the background stay resident until \
                             the next idle reclaim; no pageout is tried again until the daemon \
                             restarts."
                        );
                        if given_back_kb > 0 {
                            report_memory_now(&router, MemoryReportReason::Pageout, given_back_kb);
                        }
                        return ControlFlow::Break(());
                    }
                }
            }
            if given_back_kb > 0 && pageout.batch_over(now) {
                // What woke settled and went back to zram, the last of those due now: the host
                // hears the memory that came free, and may empty the idle VM's working set of
                // what the wakes touched.
                report_memory_now(
                    &router,
                    MemoryReportReason::Pageout,
                    std::mem::take(&mut given_back_kb),
                );
            }
            ControlFlow::Continue(pageout.next_look(now))
        };
        struct Logged<'a>(&'a mut KernelWakes);
        impl dsa_guest_channeld::pageout::Wakes for Logged<'_> {
            fn wait(&mut self, timeout: Option<std::time::Duration>) -> Option<Wake> {
                let woke = self.0.wait(timeout);
                for note in self.0.take_notes() {
                    say!("{note}");
                }
                woke
            }
        }
        watch(&mut Logged(&mut wakes), |wake| {
            look(&mut pageout, &mut unreadable, wake)
        });
    }

    /// Off Android there are no app processes to page out.
    #[cfg(not(target_os = "android"))]
    fn page_out_after_wakes(_router: Arc<Router>) {}

    /// Writes what stays cold in zram on to its backing device while no app is in use (see
    /// `writeback`): every so often decides whether a run is due, gives the run its budget and
    /// age, has init start the helper that runs it (`zram_backing`), and logs and counts what it
    /// wrote. Only the helper writes zram's files; the daemon only asks and reads. Stops for good
    /// when zram has no backing device.
    #[cfg(target_os = "android")]
    fn write_back_cold_zram(router: Arc<Router>) {
        use dsa_guest_channeld::router::MemoryFollow;
        use dsa_guest_channeld::writeback::{
            day_of, describe_backing, has_backing_device, BackingStat, Day, Run, Writeback,
            WritebackPolicy, ZramStat, PAGE_KB, RUN_WAIT_LIMIT, WRITEBACK_AFTER_PROPERTY,
            WRITEBACK_AGE_PROPERTY, WRITEBACK_DAY_PROPERTY, WRITEBACK_PAGES_PROPERTY,
            WRITEBACK_PROPERTY, WRITEBACK_RUN_AGE_PROPERTY, ZRAM,
        };
        fn today() -> u64 {
            day_of(
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map_or(0, |d| d.as_secs()),
            )
        }
        fn zram_stat() -> Option<ZramStat> {
            ZramStat::parse(&std::fs::read_to_string(format!("{ZRAM}/mm_stat")).ok()?)
        }
        fn backing_stat() -> Option<BackingStat> {
            BackingStat::parse(&std::fs::read_to_string(format!("{ZRAM}/bd_stat")).ok()?)
        }
        fn io() -> Option<u64> {
            dsa_guest_channeld::writeback::zram_io(
                &std::fs::read_to_string(format!("{ZRAM}/stat")).ok()?,
            )
        }
        // How long the day has left by the wall clock, when the next day's budget starts.
        fn until_tomorrow() -> std::time::Duration {
            let secs = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_secs());
            std::time::Duration::from_secs(86_400 - secs % 86_400)
        }
        wait_for_property(c"vendor.dsa.boot_completed", |value| value == "1");
        match std::fs::read_to_string(format!("{ZRAM}/backing_dev")) {
            Ok(name) if has_backing_device(&name) => say!("{}", describe_backing(&name)),
            Ok(name) => {
                say!(
                    "{}: the host attached no disk for it, or the helper could not set it up \
                     (look for \"zram has no backing device this boot\" in the kernel's log)",
                    describe_backing(&name)
                );
                return;
            }
            Err(error) => {
                say!(
                    "cannot read zram's backing device (reading {ZRAM}/backing_dev: {error}), so \
                     what stays cold in zram stays in memory"
                );
                return;
            }
        }
        let policy = WritebackPolicy::with_times(
            &read_property(WRITEBACK_AFTER_PROPERTY),
            &read_property(WRITEBACK_AGE_PROPERTY),
        );
        let start = std::time::Instant::now();
        // What zram's backing device took this boot counts against the boot's budget, so a
        // daemon started again within the boot does not get the budget twice. Earlier boots'
        // files went with them, and what they wrote counts only against the day's cap.
        let boot_written = backing_stat().map_or(0, |stat| stat.written_kb / PAGE_KB);
        let mut writeback = Writeback::new(
            policy,
            today(),
            Day::parse(&read_property(WRITEBACK_DAY_PROPERTY)),
        )
        .with_boot_written(boot_written);
        say!(
            "zram writes what no one has used for {} s (up to {} s while what it wrote comes \
             back) to its backing device once no app has been in use for {} s, every {} s until \
             its store is down to {} MiB and every {} s after that, at most {} MiB a run, {} MiB \
             a boot and {} MiB a day ({} MiB left this boot, {} MiB left today)",
            policy.age.as_secs(),
            policy.max_age.as_secs(),
            policy.idle_after.as_secs(),
            policy.drain_gap.as_secs(),
            policy.target_store_kb / 1024,
            policy.gap.as_secs(),
            policy.run_pages * PAGE_KB / 1024,
            policy.boot_pages * PAGE_KB / 1024,
            policy.daily_pages * PAGE_KB / 1024,
            writeback.boot_left_pages() * PAGE_KB / 1024,
            writeback.day_left_pages() * PAGE_KB / 1024
        );
        // What the backing device had read back when the last run ended.
        let mut last_reads = backing_stat().map_or(0, |stat| stat.read_kb);
        // Between looks the thread sleeps until a task changes, the guest's memory moves (an
        // app's process, a stall, a reclaim) or a decision falls due, and without a limit while
        // none is. While an app is in use only a task's change can let a run come.
        let mut seen = router.memory_changes();
        let mut looked = false;
        loop {
            let tasks = router.tasks_in_use();
            if looked {
                let now = start.elapsed();
                let timeout = writeback
                    .next_due(now, until_tomorrow())
                    .map(|at| at.saturating_sub(now));
                if timeout != Some(std::time::Duration::ZERO) {
                    let follow = if tasks > 0 {
                        MemoryFollow::Tasks
                    } else {
                        MemoryFollow::All
                    };
                    seen = router.wait_for_memory_change(seen, follow, timeout);
                }
            }
            looked = true;
            let Some(before) = zram_stat() else {
                say!("cannot read zram's statistics, so what stays cold in zram stays in memory");
                return;
            };
            if let Some(io) = io() {
                writeback.note_io(start.elapsed(), io);
            }
            let backing_before = backing_stat().unwrap_or_default();
            let plan = writeback.decide(
                start.elapsed(),
                today(),
                router.tasks_in_use(),
                &before,
                &backing_before,
            );
            if let Some(change) = writeback.take_age_change() {
                say!("{}", change.line());
            }
            let Some(plan) = plan else {
                continue;
            };
            if let Err(why) = set_property(WRITEBACK_PAGES_PROPERTY, &plan.pages.to_string())
                .and_then(|()| {
                    set_property(WRITEBACK_RUN_AGE_PROPERTY, &plan.age.as_secs().to_string())
                })
            {
                say!("could not give the zram writeback its budget: {why}");
                // The run counts as tried: the next comes after the wait.
                writeback.ran(&before, None);
                continue;
            }
            let began = std::time::Instant::now();
            if let Err(why) = set_property(WRITEBACK_PROPERTY, "1") {
                say!("could not ask init for the zram writeback: {why}");
                writeback.ran(&before, None);
                continue;
            }
            // The helper sets the property back to 0 when it is done; its change ends the wait.
            wait_for_property_until(
                c"vendor.dsa.memory.writeback",
                |value| value != "1",
                Some(RUN_WAIT_LIMIT),
            );
            // A helper that never said it was done leaves the property set, and setting it to
            // 1 again would start nothing: it goes back to 0 here.
            if read_property(WRITEBACK_PROPERTY) == "1" {
                say!(
                    "the zram writeback did not finish within {} s",
                    RUN_WAIT_LIMIT.as_secs()
                );
                let _ = set_property(WRITEBACK_PROPERTY, "0");
            }
            let backing_after = backing_stat().unwrap_or(backing_before);
            let after = zram_stat().unwrap_or(before);
            let run = Run {
                before,
                after,
                backing_before,
                backing_after,
                took: began.elapsed(),
                read_back_kb: backing_before.read_kb.saturating_sub(last_reads),
                age: plan.age,
                boot_left_pages: 0,
                boot_pages: policy.boot_pages,
                left_pages: 0,
                daily_pages: policy.daily_pages,
            };
            last_reads = backing_after.read_kb;
            if run.written_pages() > 0 {
                // zram's backing disk is a file on the host's volume, beside the guest's disk:
                // what the run wrote is room the host's last word for /data did not count.
                router.disk_written_elsewhere();
                // What it wrote left zram's memory: the host hears the memory that came free,
                // and may empty the idle VM's working set of what the run read.
                report_memory_now(&router, MemoryReportReason::Writeback, run.given_back_kb());
            }
            let day = writeback.wrote(run.written_pages(), &backing_after);
            writeback.ran(&after, io());
            if let Err(why) = set_property(WRITEBACK_DAY_PROPERTY, &day.to_property()) {
                say!("could not keep what the zram writeback wrote today: {why}");
            }
            say!(
                "{}",
                Run {
                    boot_left_pages: writeback.boot_left_pages(),
                    left_pages: writeback.day_left_pages(),
                    ..run
                }
                .line()
            );
        }
    }

    /// Off Android there is no zram backing file.
    #[cfg(not(target_os = "android"))]
    fn write_back_cold_zram(_router: Arc<Router>) {}

    /// Names, from the package manager's list, the apps that see the computer's memory as the
    /// device's (the Play Store and Google Play services) in `vendor.dsa.host_memory.uids`, and
    /// the apps that see the VM's own size (DSA's agent) in `vendor.dsa.host_memory.real_uids`,
    /// again whenever one is installed or removed. Every other app sees the memory the VM may
    /// grow to. init hands the lists to the kernel (`dsa-memory.rc`), and the framework reads
    /// the kernel's parameters itself.
    ///
    /// The list is read again only when it changes: an inotify watch on it wakes the thread
    /// when the package manager writes a new one. A first boot writes the list while it boots,
    /// so a list that is not there yet is looked for again once Android has booted. Only when
    /// it cannot be watched is it read every [`POLL`](dsa_guest_channeld::host_memory::POLL).
    #[cfg(target_os = "android")]
    fn name_host_memory_apps() {
        use dsa_guest_channeld::host_memory::{
            HostMemoryApps, ListWatch, APPS, POLL, PROPERTY, REAL_SIZE_APPS, REAL_SIZE_PROPERTY,
        };
        use dsa_guest_channeld::su_relay::PACKAGES_LIST;
        let mut lists = [
            (
                HostMemoryApps::for_apps(&APPS),
                PROPERTY,
                "apps that see the computer's memory",
                "Google Play sees the memory the VM may grow to",
            ),
            (
                HostMemoryApps::for_apps(&REAL_SIZE_APPS),
                REAL_SIZE_PROPERTY,
                "apps that see the VM's own memory",
                "the agent reports the memory the VM may grow to as the guest's",
            ),
        ];
        let path = std::path::Path::new(PACKAGES_LIST);
        let mut watch: Option<ListWatch> = None;
        // Whether the list was looked for after the boot, and whether the clock was said.
        let (mut booted, mut told) = (false, false);
        loop {
            // The watch goes on before the list is read, so a change in between wakes it.
            if watch.is_none() {
                match ListWatch::new(path) {
                    Ok(made) => watch = Some(made),
                    Err(why) if why.kind() == std::io::ErrorKind::NotFound && !booted => {
                        wait_for_property(c"vendor.dsa.boot_completed", |value| value == "1");
                        booted = true;
                        continue;
                    }
                    Err(why) if !told => {
                        say!(
                            "cannot watch {PACKAGES_LIST} ({why}); it is read every {} seconds \
                             instead",
                            POLL.as_secs()
                        );
                        told = true;
                    }
                    Err(_) => {}
                }
            }
            let text = std::fs::read_to_string(PACKAGES_LIST).ok();
            for (apps, property, what, otherwise) in &mut lists {
                if let Some(value) = apps.look(text.as_deref()) {
                    match set_property(property, &value) {
                        Ok(()) => {
                            say!("{what} (uids): {value}");
                            apps.set(value);
                        }
                        Err(why) => say!("could not name the {what}, so {otherwise}: {why}"),
                    }
                }
            }
            match watch.as_mut().map(|watch| watch.wait(None)) {
                Some(Ok(_)) => {}
                // Watched again from the top; one that cannot be made falls back to the clock.
                Some(Err(why)) => {
                    say!("the watch on {PACKAGES_LIST} ended ({why}); watching it again");
                    watch = None;
                }
                None => thread::sleep(POLL),
            }
        }
    }

    /// A Linux system other than Android has no package list.
    #[cfg(not(target_os = "android"))]
    fn name_host_memory_apps() {}

    /// Waits on /data's free space watch, which the disk thread arms a step below the room
    /// /data has after each of the host's messages, and tells the host how /data stands each time
    /// the kernel says Android's writes went below it. The thread sleeps in poll until then:
    /// while Android writes nothing, Doze included, it never wakes.
    fn watch_data_free_space(router: Arc<Router>) {
        use dsa_guest_channeld::data_disk::system::{free_watch_path, FreeWatch};
        use dsa_guest_channeld::data_disk::DIR;
        let watch = match free_watch_path(std::path::Path::new(DIR))
            .and_then(|path| FreeWatch::open(&path))
        {
            Ok(watch) => watch,
            Err(why) => {
                say!(
                    "disk: cannot wait on /data's free space watch ({why}); the host is asked \
                     only at its own events"
                );
                return;
            }
        };
        loop {
            if let Err(why) = watch.wait() {
                say!("disk: the wait on /data's free space watch ended: {why}");
                return;
            }
            router.disk_free_space_taken();
        }
    }

    /// Tells the host how much memory the guest has, so it can add memory before the guest
    /// runs out and take it back once the guest no longer needs it (see `pressure`): woken by
    /// the kernel's stall trigger and by app processes exiting, and otherwise asleep. The
    /// reclaim reports what it returned itself (`report_memory_now`).
    fn report_memory_pressure(router: Arc<Router>) {
        use dsa_guest_channeld::app_cgroups::system::AppCgroups;
        use dsa_guest_channeld::pressure::system::{arm_stall_trigger, KernelEvents};
        use dsa_guest_channeld::pressure::watch;
        match arm_stall_trigger() {
            Ok((trigger, armed)) => {
                let exits = match AppCgroups::open(false) {
                    Ok(mut cgroups) => {
                        for why in cgroups.take_failures() {
                            say!("{why}: memory freed when that app's processes exit is reported at the next stall or reclaim");
                        }
                        Some(cgroups)
                    }
                    Err(error) => {
                        say!(
                            "cannot watch the apps' cgroups ({error}): memory freed when an app's \
                             processes exit is reported at the next stall or reclaim"
                        );
                        None
                    }
                };
                say!("memory pressure: the kernel wakes the daemon on a stall ({armed} on /proc/pressure/memory)");
                let mut events = KernelEvents::new(trigger, exits);
                watch(&mut events, &LAST_MEMORY_REPORT, |report| {
                    router.to_host(report.frame());
                    // A stall or an app's exit moved the guest's memory: the reclaim and the
                    // writeback look again.
                    router.memory_changed();
                });
                say!("memory pressure: the kernel took the stall trigger away; sampling every {} s instead", dsa_guest_channeld::pressure::SAMPLE_INTERVAL.as_secs());
            }
            Err(error) => say!(
                "memory pressure: cannot arm a stall trigger on /proc/pressure/memory ({error}); \
                 sampling every {} s instead",
                dsa_guest_channeld::pressure::SAMPLE_INTERVAL.as_secs()
            ),
        }
        sample_memory_pressure(&router);
    }

    /// The guest's memory as the last report said it, for every thread that reports.
    static LAST_MEMORY_REPORT: dsa_guest_channeld::pressure::LastReport =
        dsa_guest_channeld::pressure::LastReport::new();

    /// Reads the guest's memory now and reports it to the host: everything that returns memory
    /// calls it once it has (the reclaim and the trim, an app closing, a pageout after a wake, a
    /// zram writeback run), the moment the host may take it back, with what it was and how much
    /// came free. The host also takes a report of some memory given back, while the guest dozes
    /// with no app window open, as the guest having settled, and empties the VM's working set of
    /// what it touched meanwhile.
    #[cfg(target_os = "android")]
    fn report_memory_now(router: &Router, reason: MemoryReportReason, given_back_kb: u64) {
        use dsa_guest_channeld::pressure::{Report, Sample};
        let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") else {
            return;
        };
        let psi = std::fs::read_to_string("/proc/pressure/memory").unwrap_or_default();
        let sample = Sample::parse(&meminfo, &psi);
        LAST_MEMORY_REPORT.sent(&sample);
        let report = Report {
            sample,
            reason,
            given_back_kb,
        };
        router.to_host(report.frame());
    }

    /// The pressure reports where the kernel offers no stall trigger: a sample every
    /// [`SAMPLE_INTERVAL`](dsa_guest_channeld::pressure::SAMPLE_INTERVAL), as before the trigger.
    fn sample_memory_pressure(router: &Router) {
        use dsa_guest_channeld::pressure::{PressureReporter, Report, Sample, SAMPLE_INTERVAL};
        let mut reporter = PressureReporter::default();
        loop {
            thread::sleep(SAMPLE_INTERVAL);
            let Ok(meminfo) = std::fs::read_to_string("/proc/meminfo") else {
                continue;
            };
            let psi = std::fs::read_to_string("/proc/pressure/memory").unwrap_or_default();
            let sample = Sample::parse(&meminfo, &psi);
            if reporter.due(&sample, std::time::Instant::now()) {
                router.to_host(Report::of(sample, MemoryReportReason::Sample).frame());
            }
        }
    }

    /// This process's user, groups and SELinux context, as the kernel reports them, for a
    /// message about a file it could not read.
    fn who_am_i() -> String {
        let status = std::fs::read_to_string("/proc/self/status").unwrap_or_default();
        let field = |name: &str| {
            status
                .lines()
                .find_map(|line| line.strip_prefix(name))
                .map(|value| value.split_whitespace().collect::<Vec<_>>().join(" "))
                .unwrap_or_else(|| "unknown".into())
        };
        let context = std::fs::read_to_string("/proc/self/attr/current")
            .map(|text| text.trim_end_matches(['\0', '\n']).to_string())
            .unwrap_or_else(|_| "unknown".into());
        format!(
            "uid {}, gid {}, groups {}, context {context}",
            field("Uid:"),
            field("Gid:"),
            field("Groups:")
        )
    }

    /// `--keymint-key`: KeyMint's root key from the host, into the tmpfs file only KeyMint
    /// reads. init runs it once, early in boot, as KeyMint's user (`dsa-channeld.rc`).
    fn keymint_key() -> i32 {
        use dsa_guest_channeld::keymint_key::{self, Retry};
        let bootconfig = match std::fs::read_to_string(DEFAULT_BOOTCONFIG) {
            Ok(text) => Some(text),
            Err(error) => {
                say!(
                    "KeyMint's key helper cannot read {DEFAULT_BOOTCONFIG}: {error} ({})",
                    who_am_i()
                );
                None
            }
        };
        let secret = bootconfig.as_deref().and_then(secret_from_bootconfig);
        if let (Some(text), None) = (bootconfig.as_deref(), secret.as_ref()) {
            say!(
                "KeyMint's key helper read {} bytes of {DEFAULT_BOOTCONFIG}, without {BOOTCONFIG_KEY} ({})",
                text.len(),
                who_am_i()
            );
        }
        // Before the key file, which KeyMint waits for, so KeyMint finds it when it applies.
        let upgrade = bootconfig
            .as_deref()
            .is_some_and(keymint_key::unlocked_boot_keys_from_bootconfig);
        let dir = std::path::Path::new(keymint_key::DIR);
        if let Err(error) = keymint_key::store_unlocked_boot_keys(dir, upgrade) {
            say!(
                "KeyMint is not told whether it may upgrade the keys made before the images \
                 were signed ({error}); it upgrades none"
            );
        } else if upgrade {
            say!("KeyMint may upgrade the keys made before the images were signed");
        }
        let hello = local_hello(
            Role::Guest,
            concat!("dsa-channeld ", env!("CARGO_PKG_VERSION"), " (keymint)"),
        );
        let mut connector = VsockConnector {
            cid: VMADDR_CID_HOST,
            port: keymint_key::PORT,
        };
        keymint_key::run(
            &mut connector,
            &hello,
            secret.as_ref(),
            dir,
            &Retry::default(),
            &|line: &str| say!("{line}"),
        )
    }

    /// Switches the packet filter rules that send the guest's DNS queries to the stub: init
    /// runs `dsa-channeld --dns-redirect` when the property changes (`dsa-channeld.rc`).
    #[cfg(target_os = "android")]
    fn switch_dns(on: bool) {
        use dsa_guest_channeld::dns_stub::PROPERTY;
        if let Err(why) = set_property(PROPERTY, if on { "on" } else { "off" }) {
            say!("could not switch the guest's DNS to the host's resolver: {why}");
        }
    }

    /// Off Android there is no init to set the packet filter.
    #[cfg(not(target_os = "android"))]
    fn switch_dns(_on: bool) {}

    /// The guest's DNS, answered by the host's resolver: the stub on the loopback addresses,
    /// and the connection to the host's DNS port it hands each query to, past the same
    /// handshake as the control channel. The redirect to the stub is on only while the host
    /// answers, so the guest keeps its network's DNS servers otherwise.
    fn serve_dns(credentials: &Credentials, cid: u32) {
        use dsa_guest_channeld::dns_stub::{self, Stub, Tunnel};
        let stub = match Stub::bind(dns_stub::STUB_PORT) {
            Ok(stub) => stub,
            Err(why) => {
                say!(
                    "the DNS stub cannot listen ({why}); the guest asks its network's DNS \
                     servers"
                );
                switch_dns(false);
                return;
            }
        };
        let credentials = credentials.clone();
        let connect: Box<dns_stub::DnsConnector> = Box::new(move || {
            let mut connection = VsockConnector {
                cid,
                port: dns_stub::PORT,
            }
            .connect(std::time::Duration::from_secs(5))
            .map_err(|e| e.to_string())?;
            guest_connect(
                connection.as_mut(),
                &credentials.hello,
                &credentials.secret,
                std::time::Duration::from_secs(10),
            )
            .map_err(|e| e.to_string())?;
            Ok(connection)
        });
        let tunnel = Arc::new(Tunnel::new(connect, Box::new(switch_dns)));
        stub.serve(Arc::clone(&tunnel), Arc::new(|line: &str| say!("{line}")));
        let spawned = thread::Builder::new()
            .name("dsa-dns-host".into())
            .spawn(move || {
                let stop = AtomicBool::new(false);
                tunnel.run(&stop, &|line| say!("{line}"));
            });
        if let Err(why) = spawned {
            say!(
                "the guest's DNS cannot reach the host ({why}); it asks its network's DNS servers"
            );
            switch_dns(false);
        }
    }

    /// `--dns-redirect`: makes the packet filter send the guest's DNS queries to the stub, or
    /// stop sending them, as `vendor.dsa.dns` says. init runs it as root.
    fn dns_redirect() -> i32 {
        let run = |program: &str, args: &[String]| -> Result<(), String> {
            let output = std::process::Command::new(program)
                .args(args)
                .output()
                .map_err(|e| e.to_string())?;
            if output.status.success() {
                return Ok(());
            }
            let said = String::from_utf8_lossy(&output.stderr).trim().to_string();
            Err(if said.is_empty() {
                format!("it ended with {}", output.status)
            } else {
                said
            })
        };
        dsa_guest_channeld::dns_redirect::run(&read_property, &run, &|line| say!("{line}"))
    }

    pub fn run() -> i32 {
        // The two jobs init runs this program for besides the daemon: mounting the host's
        // folders (as root), and serving the shared storage to the host (as media_rw).
        let say_line = |line: &str| say!("{line}");
        if std::env::args().nth(1).as_deref() == Some("--su-relay") {
            return match dsa_guest_channeld::su_helper::run() {
                Ok(()) => 0,
                Err(error) => {
                    say!("su helper failed: {error}");
                    1
                }
            };
        }
        if std::env::args().nth(1).as_deref() == Some("--share-mount") {
            return dsa_guest_channeld::share_mount::run(&read_property, &say_line);
        }
        if std::env::args().nth(1).as_deref() == Some("--android-files") {
            return dsa_guest_channeld::android_files::run(&read_property, &say_line);
        }
        if std::env::args().nth(1).as_deref() == Some("--keymint-key") {
            return keymint_key();
        }
        if std::env::args().nth(1).as_deref() == Some("--google-device-id") {
            return google_device_id();
        }
        if std::env::args().nth(1).as_deref() == Some("--dns-redirect") {
            return dns_redirect();
        }
        if std::env::args().nth(1).as_deref() == Some("--cacerts-setup") {
            use dsa_guest_channeld::cacerts::{setup, FOLDERS, ROOT};
            let problems = setup(std::path::Path::new(ROOT), &FOLDERS);
            for problem in &problems {
                say!("Android's system certificates: {problem}");
            }
            // A folder that could not be copied is not there, so init's bind of it fails and
            // Android's own folder stays in use.
            return 0;
        }
        if std::env::args().nth(1).as_deref() == Some("--zram-extra") {
            use dsa_guest_channeld::zram_grow;
            let target = read_property(zram_grow::ZRAM_EXTRA_PROPERTY)
                .parse()
                .unwrap_or(0);
            return zram_grow::run(target, &say_line);
        }
        if std::env::args().nth(1).as_deref() == Some(dsa_guest_channeld::ext4_groups::MODE) {
            use dsa_guest_channeld::ext4_groups::{self, system::Device};
            // Runs before /data is mounted (dsa-channeld.rc); the open fails while it is.
            return match Device::open_unmounted(ext4_groups::system::USERDATA) {
                Ok(mut device) => ext4_groups::run(Ok(&mut device), &say_line),
                Err(e) => ext4_groups::run(Err(e), &say_line),
            };
        }
        if std::env::args().nth(1).as_deref() == Some(dsa_guest_channeld::data_template::MODE) {
            use dsa_guest_channeld::data_template;
            use dsa_guest_channeld::ext4_groups::system::{Device, USERDATA};
            // Runs before /data is mounted (dsa-channeld.rc); the open fails while it is.
            let numbers = std::env::args().nth(2).unwrap_or_default();
            return data_template::run(
                &numbers,
                || std::fs::File::open(data_template::TEMPLATE),
                || Device::open_unmounted(USERDATA),
                &say_line,
            );
        }
        if std::env::args().nth(1).as_deref()
            == Some(dsa_guest_channeld::data_disk::DATA_SPACE_MODE)
        {
            use dsa_guest_channeld::data_disk::{self, system::SystemVolume};
            let numbers = std::env::args().nth(2).unwrap_or_default();
            return data_disk::data_space(&mut SystemVolume::of_system(), &numbers, &say_line);
        }
        if std::env::args().nth(1).as_deref() == Some("--zram-backing") {
            return dsa_guest_channeld::zram_backing::setup(&say_line);
        }
        if std::env::args().nth(1).as_deref() == Some("--zram-writeback") {
            use dsa_guest_channeld::writeback::{
                WritebackPolicy, WRITEBACK_PAGES_PROPERTY, WRITEBACK_PROPERTY,
                WRITEBACK_RUN_AGE_PROPERTY,
            };
            // No budget writes nothing; no age takes only the oldest pages.
            let pages = read_property(WRITEBACK_PAGES_PROPERTY).parse().unwrap_or(0);
            let age = read_property(WRITEBACK_RUN_AGE_PROPERTY)
                .parse()
                .unwrap_or_else(|_| WritebackPolicy::default().max_age.as_secs());
            let status = dsa_guest_channeld::zram_backing::run(pages, age, &say_line);
            // The daemon waits for this to say the run is over.
            if let Err(why) = set_property(WRITEBACK_PROPERTY, "0") {
                say!("could not say the zram writeback is over: {why}");
            }
            return status;
        }
        if std::env::args().nth(1).as_deref() == Some("--memory-report") {
            return dsa_guest_channeld::memory_report::run(&say_line);
        }
        if std::env::args().nth(1).as_deref() == Some(dsa_guest_channeld::page_cache_files::MODE) {
            return dsa_guest_channeld::page_cache_files::run();
        }
        let options = match options() {
            Ok(options) => options,
            Err(why) => {
                say!("{why}");
                return 2;
            }
        };
        // init gives the daemon CAP_DAC_OVERRIDE for the apps' cgroups alone: the pageout thread
        // opens each app process group's cpu.pressure, which is root's, to arm a CPU stall
        // trigger, and the cgroup watches reach a group libprocessgroup has made but not yet
        // handed to its owner. It is taken out of effect here, before any thread starts, so no
        // thread reaches past a file's mode; those calls put it in effect only around each one.
        if let Err(error) = dsa_guest_channeld::app_cgroups::system::lower_capability(
            dsa_guest_channeld::app_cgroups::system::CAP_DAC_OVERRIDE,
        ) {
            say!("cannot take CAP_DAC_OVERRIDE out of effect: {error}");
        }
        // CAP_SYS_ADMIN likewise, for one call alone: the disk trim's FITRIM, once for each
        // build, on the data disk thread.
        if let Err(error) = dsa_guest_channeld::app_cgroups::system::lower_capability(
            dsa_guest_channeld::app_cgroups::system::CAP_SYS_ADMIN,
        ) {
            say!("cannot take CAP_SYS_ADMIN out of effect: {error}");
        }
        let secret = match std::fs::read_to_string(&options.bootconfig) {
            Ok(text) => match secret_from_bootconfig(&text) {
                Some(secret) => secret,
                None => {
                    say!(
                        "{} has no {BOOTCONFIG_KEY}; the host did not start this \
                         boot, so there is nothing to connect to",
                        options.bootconfig
                    );
                    return 1;
                }
            },
            Err(error) => {
                say!("could not read {}: {error}", options.bootconfig);
                return 1;
            }
        };
        let credentials = Credentials {
            hello: local_hello(
                Role::Guest,
                concat!("dsa-channeld ", env!("CARGO_PKG_VERSION")),
            ),
            secret,
        };
        let mut connector = VsockConnector {
            cid: options.cid,
            port: options.port,
        };

        // The guest's clients (the agent and the hwcomposer) reach the daemon over binder.
        // Frames they send go to the host through `to_host`; the host's frames go to them.
        let (to_host, from_guest) = dsa_guest_channeld::to_host::channel();
        // The host's game controllers become uinput gamepads, whose rumble goes to the host.
        let gamepads = Arc::new(GamepadDevices::new(Box::new(Uinput), to_host.clone()));
        // Root elevation: the host's config drives the kernel's su guard, on connect and on
        // every change, and the host's decisions answer the su calls the relay holds.
        let su_relay = Arc::new(SuRelay::new());
        let su_config = ConfigApplier::of_system_with_host(
            Arc::clone(&su_relay),
            to_host.clone(),
            Box::new(switch_su_helper),
            |line| say!("{line}"),
        );
        // Until the host says otherwise, su exists for no app, whatever the image holds.
        su_config.hide_all();
        let data_disk_to_host = to_host.clone();
        // The host's key map touches on a touchscreen of their own, made now, before Android's
        // framework starts: one that came later would change every app's configuration.
        let key_map_touches = match dsa_guest_channeld::key_map_touch::uinput::make() {
            Ok(device) => Some(Arc::new(KeyMapTouchscreen::new(device))),
            Err(why) => {
                say!("could not make the key map's touchscreen ({why}); the key map touches as fingers");
                None
            }
        };
        // The mouse the host's wheel comes from, made now for the same reason, and kept until
        // the daemon ends. Without it the wheel still scrolls, from no device of its own.
        let _guest_mouse = match dsa_guest_channeld::guest_mouse::uinput::make() {
            Ok(mouse) => Some(mouse),
            Err(why) => {
                say!("could not make the guest's mouse ({why}); the wheel scrolls without a device of its own");
                None
            }
        };
        // The keyboard the host's keys come from, made now for the same reason, and kept until
        // the daemon ends. Without it the keys still reach the apps, from the virtual keyboard.
        let _guest_keyboard = match dsa_guest_channeld::guest_keyboard::uinput::make() {
            Ok(keyboard) => Some(keyboard),
            Err(why) => {
                say!("could not make the guest's keyboard ({why}); keys come from the virtual keyboard");
                None
            }
        };
        let router = Arc::new(
            Router::new(to_host, check_agent)
                .bluetooth_hal_check(check_bluetooth_hal)
                .on_developer_mode(switch_adb)
                .on_device_port(count_device_port)
                .on_file_sharing(switch_shares)
                .on_android_files(switch_android_files)
                .on_host_certificates(install_host_certificates)
                .on_shared_memory(map_shared_memory)
                .on_arm_translation(Arc::new(ArmTranslation::new(
                    arm_translation::DIR,
                    BootFacts::of_system(|| read_property("ro.product.cpu.abilist")),
                )))
                .on_gapps(Arc::new(Gapps::new(
                    gapps::DIR,
                    GuestFacts::of_system(read_property),
                )))
                .on_google_device_id({
                    let source = google_device_id_source();
                    move || source.read()
                })
                // The mounts are read each time: an image mounted in place later (the Google
                // apps' or the ARM translator's) counts too.
                .on_dax_share(|pid| {
                    let pid = u32::try_from(pid).ok()?;
                    let mappings = dsa_guest_channeld::smaps::read_mappings(pid)?;
                    let mounts = dsa_guest_channeld::smaps::read_mounts();
                    Some(dsa_guest_channeld::smaps::process_shares(&mappings, &mounts).dax_kib)
                })
                .on_gamepads(gamepads)
                .on_key_map_touches(key_map_touches)
                // /data as large as the host's volume, its free space the volume's.
                // Its boot trims the disk once for each build, which the build's time and
                // number name (a fingerprint can be longer than a property read returns).
                .on_data_disk(Arc::new(DataDisk::new(
                    Box::new(dsa_guest_channeld::data_disk::system::SystemVolume::of_system()),
                    dsa_guest_channeld::data_disk::build_name(
                        &read_property("ro.build.version.incremental"),
                        &read_property("ro.build.date.utc"),
                    ),
                    data_disk_to_host,
                    |line| say!("{line}"),
                )))
                .on_root_elevation(Arc::clone(&su_relay), move |config| {
                    su_config.apply(config);
                }),
        );
        let (to_guest, from_host) = mpsc::channel::<Vec<u8>>();
        // The guest's log goes on a port of its own, past the same handshake as the control
        // channel, and only while the host asks for it.
        let connect_log: Arc<PortConnector> = {
            let (credentials, cid, port) = (credentials.clone(), options.cid, options.log_port);
            Arc::new(move || {
                let mut connection = VsockConnector { cid, port }
                    .connect(std::time::Duration::from_secs(10))
                    .map_err(|e| e.to_string())?;
                guest_connect(
                    connection.as_mut(),
                    &credentials.hello,
                    &credentials.secret,
                    std::time::Duration::from_secs(10),
                )
                .map_err(|e| e.to_string())?;
                Ok(connection)
            })
        };
        let bridge = {
            let router = Arc::clone(&router);
            Arc::new(LogBridge::new(
                Arc::new(Logd),
                Arc::new(Pstore),
                connect_log,
                Arc::new(move || router.agent_connected()),
            ))
        };
        router.divert_diagnostics(bridge.agent_frames());
        {
            let (router, bridge) = (Arc::clone(&router), Arc::clone(&bridge));
            thread::spawn(move || {
                for frame in from_host {
                    if !bridge.from_host(&frame) {
                        router.from_host(&frame);
                    }
                }
            });
        }
        serve_clients(&router);
        serve_dns(&credentials, options.cid);
        {
            let router = Arc::clone(&router);
            thread::spawn(move || reclaim_idle_memory(router));
        }
        {
            let router = Arc::clone(&router);
            thread::spawn(move || page_out_after_wakes(router));
        }
        {
            let router = Arc::clone(&router);
            thread::spawn(move || write_back_cold_zram(router));
        }
        {
            let router = Arc::clone(&router);
            thread::spawn(move || report_memory_pressure(router));
        }
        {
            let router = Arc::clone(&router);
            thread::spawn(move || watch_data_free_space(router));
        }
        {
            let router = Arc::clone(&router);
            thread::spawn(move || watch_boot(router));
        }
        for name in dsa_guest_channeld::agent_properties::WATCHED {
            let router = Arc::clone(&router);
            thread::spawn(move || watch_agent_property(router, name));
        }
        start_device_port_count();
        thread::spawn(name_host_memory_apps);
        let (events, event_rx) = mpsc::channel();
        thread::spawn(move || {
            for event in event_rx {
                match event {
                    ChannelEvent::Connected { host_build } => {
                        say!("connected to the host ({host_build})");
                        // A host that connects again, or a new host, learns the tasks the
                        // guest already has; the clients report a task only when it changes.
                        router.host_connected();
                    }
                    ChannelEvent::Lost(why) => {
                        // Nobody reads the log until a host asks again.
                        bridge.host_lost();
                        // No window of that host lifts a key map touch any more.
                        router.host_lost();
                        say!("lost the host ({why}); connecting again")
                    }
                }
            }
        });

        say!("connecting to the host on vsock port {}", options.port);
        let stop = dsa_transport::Stop::new();
        let ended = dsa_guest_channeld::run(
            &mut connector,
            &credentials,
            RetryPolicy::default(),
            &to_guest,
            &from_guest,
            &events,
            &stop,
        );
        say!("{ended}");
        1
    }
}
