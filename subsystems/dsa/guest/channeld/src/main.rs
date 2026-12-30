//! `dsa-channeld`: the guest's control channel daemon, as init starts it.
//!
//!     dsa-channeld [--bootconfig <path>]
//!     dsa-channeld --keymint-key
//!     dsa-channeld --cacerts-setup
//!     dsa-channeld --apk-hashes
//!     dsa-channeld --memory-report
//!     dsa-channeld --page-cache-files
//!     dsa-channeld --data-itable
//!     dsa-channeld --data-template
//!     dsa-channeld --data-fill
//!
//! It reads the boot's secret from the kernel's bootconfig, connects to the host through the
//! kernel's device for it, and keeps the connection, connecting again whenever it is lost. While
//! the host asks for Android's log, it reads logd and sends the records on a connection of their
//! own. It exits only when it cannot work at all: no secret, or a host that refuses this guest
//! for good.
//! With `--keymint-key` it only fetches KeyMint's root key from the host and exits. With
//! `--cacerts-setup` it only copies Android's system certificates into the folders init binds
//! over them, so the host's roots can be added beside them later, and exits.
//! With `--apk-hashes` it only writes the hashes of the image's own apps where Android's
//! network watchlist looks for them (`apk_hashes`), and exits.
//! With `--memory-report` it only writes what the guest kernel's memory is made of (as root,
//! when the shell asks) and exits. With `--page-cache-files`, which the memory report runs, it
//! only writes to standard output what the page cache holds of each file and loop device, and
//! exits. With `--data-itable` (as root, before `/data` is mounted) it only gives back the
//! zeroed, unused part of `/data`'s inode tables (`ext4_groups`) and exits. With
//! `--data-template` (as root, before `/data` is mounted) it only lays the small ext4 the image
//! carries on a wiped `/data` partition (`data_template`), and exits.
//! With `--data-fill` (as root, after `/data` is mounted) it only grows `/data`'s file system to
//! its partition (`data_fill`), and exits.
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
    #[cfg(target_os = "android")]
    use std::os::android::net::SocketAddrExt;
    #[cfg(target_os = "linux")]
    use std::os::linux::net::SocketAddrExt;
    use std::os::unix::net::{SocketAddr, UnixStream};
    use std::sync::mpsc;
    use std::sync::Arc;
    use std::thread;

    use dsa_guest_channeld::adb_link::{self, AdbLink};
    use dsa_guest_channeld::arm_translation::{self, ArmTranslation, BootFacts};
    use dsa_guest_channeld::gamepad::{uinput::Uinput, GamepadDevices};
    use dsa_guest_channeld::gapps::{self, Gapps, GuestFacts};
    use dsa_guest_channeld::key_map_touch::KeyMapTouchscreen;
    use dsa_guest_channeld::logbridge::{
        files_in, DiagnosticFiles, End, LogBridge, LogPackets, LogSource, PortConnector,
    };
    use dsa_guest_channeld::logd::{LogdSocket, LOGDR_SOCKET};
    use dsa_guest_channeld::router::{Peer, Router};
    use dsa_guest_channeld::su_relay::{ConfigApplier, SuRelay};
    use dsa_guest_channeld::{ChannelEvent, Credentials, RetryPolicy};
    use dsa_protocol::auth::{secret_from_bootconfig, BOOTCONFIG_KEY};
    use dsa_protocol::control::Role;
    use dsa_protocol::handshake::{guest_connect, local_hello};
    use dsa_transport::{host_link, Connection, Connector, TransportError};

    const DEFAULT_BOOTCONFIG: &str = "/proc/bootconfig";

    /// Connects to the host's program of this name.
    struct HostConnector(&'static str);

    impl Connector for HostConnector {
        fn connect(
            &mut self,
            _timeout: std::time::Duration,
        ) -> Result<Box<dyn Connection>, TransportError> {
            match host_link::link(self.0)? {
                Some(link) => Ok(host_link::framed(link)),
                None => Err(TransportError::Unsupported(format!(
                    "the kernel has no device for the host's {}",
                    self.0
                ))),
            }
        }
    }

    /// logd's reader socket.
    struct Logd;

    struct LogdPackets(LogdSocket);

    impl LogPackets for LogdPackets {
        fn next(
            &mut self,
            timeout: Option<std::time::Duration>,
        ) -> Result<Option<Vec<u8>>, String> {
            let millis = timeout.map_or(-1, |limit| limit.as_millis().min(i32::MAX as u128) as i32);
            self.0.next(millis).map_err(|e| e.to_string())
        }

        fn end(&self) -> Result<End, String> {
            let end = self.0.end().map_err(|e| e.to_string())?;
            Ok(Box::new(end))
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

    /// The file the boot's secret is read from: the kernel's bootconfig, unless a test names
    /// another.
    fn bootconfig_path() -> Result<String, String> {
        let mut path = DEFAULT_BOOTCONFIG.to_string();
        let mut args = std::env::args().skip(1);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--bootconfig" => path = args.next().ok_or("--bootconfig needs a value")?,
                other => return Err(format!("unknown argument {other}")),
            }
        }
        Ok(path)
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

    #[cfg(target_os = "android")]
    fn check_radio_hal(peer: Peer) -> Result<(), String> {
        dsa_guest_channeld::binder::check_radio_hal(peer)
    }

    /// A Linux system other than Android has no radio HAL.
    #[cfg(not(target_os = "android"))]
    fn check_radio_hal(_peer: Peer) -> Result<(), String> {
        Err("this system has no radio HAL".to_string())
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
    /// may read when `sys.boot_completed` is set (`init.rc`). The property lasts for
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

    /// Has init start the server of Android's files again. Until Android has booted there is
    /// nothing to do: init starts it then.
    #[cfg(target_os = "android")]
    fn start_file_server() {
        use dsa_guest_channeld::{device_ports::next_count, guest_files::PROPERTY};
        if read_property("vendor.dsa.boot_completed") != "1" {
            return;
        }
        if let Err(why) = set_property(PROPERTY, &next_count(&read_property(PROPERTY))) {
            say!("could not have the server of Android's files start: {why}");
        }
    }

    #[cfg(not(target_os = "android"))]
    fn start_file_server() {}

    /// A Linux system other than Android has no such property.
    #[cfg(not(target_os = "android"))]
    fn watch_boot(_router: Arc<Router>) {}

    /// Has init start adbd (developer mode on) or stop it (`dsa-channeld.rc`). Only init may
    /// start a service; the daemon sets the property it watches.
    /// Where the kernel is a program of the host, the way from the host's adb to adbd follows.
    #[cfg(target_os = "android")]
    fn switch_adb(link: &AdbLink, on: bool) {
        link.switch(on);
        let value = if on { "1" } else { "0" };
        match set_property("vendor.dsa.adb", value) {
            Ok(()) => say!(
                "developer mode is {}",
                if on { "on: adbd starts" } else { "off" }
            ),
            Err(why) => say!("could not switch adbd for developer mode: {why}"),
        }
    }

    /// Has init shut Android down: it ends every process, unmounts /data and powers the guest
    /// off. Asked while it already does, init goes on as it was.
    #[cfg(target_os = "android")]
    fn power_off() {
        match set_property("sys.powerctl", "shutdown") {
            Ok(()) => say!("the host stops Android: init powers it off"),
            Err(why) => say!("could not have init power Android off: {why}"),
        }
    }

    /// Off Android there is no init to ask.
    #[cfg(not(target_os = "android"))]
    fn power_off() {}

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

    /// Leaves the user's adb key for init, which alone may write where adbd reads keys, and waits
    /// for init's word that it is there (`dsa-adb.rc`).
    #[cfg(target_os = "android")]
    fn put_adb_key(key: &str) -> Result<(), String> {
        use dsa_guest_channeld::adb_key::{FILE, IN_PLACE, IN_PLACE_PROPERTY, PROPERTY};
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicU32, Ordering};
        static KEYS: AtomicU32 = AtomicU32::new(0);
        std::fs::write(FILE, key).map_err(|why| format!("{FILE}: {why}"))?;
        std::fs::set_permissions(FILE, std::fs::Permissions::from_mode(0o644))
            .map_err(|why| format!("{FILE}: {why}"))?;
        // Another value than any before it, those of a daemon before this one too, so an older
        // word of init is not taken for this key's.
        let turn = format!(
            "{}.{}",
            std::process::id(),
            KEYS.fetch_add(1, Ordering::Relaxed)
        );
        set_property(PROPERTY, &turn)?;
        // Less than the host waits, so the host hears why.
        let limit = std::time::Duration::from_secs(4);
        if !wait_for_property_until(IN_PLACE_PROPERTY, |value| value == turn, Some(limit)) {
            return Err("init did not put it in place".into());
        }
        // init answers also when the copy failed, as on a full disk.
        match std::fs::read_to_string(IN_PLACE) {
            Ok(there) if there == key => {}
            Ok(_) => return Err(format!("{IN_PLACE} does not hold it")),
            Err(why) => return Err(format!("{IN_PLACE}: {why}")),
        }
        say!("adbd accepts the user's adb key the host sent");
        Ok(())
    }

    #[cfg(not(target_os = "android"))]
    fn put_adb_key(_key: &str) -> Result<(), String> {
        Err("there is no adbd off Android".into())
    }

    /// Off Android there is no adbd to switch.
    #[cfg(not(target_os = "android"))]
    fn switch_adb(_link: &AdbLink, _on: bool) {}

    /// The way from the host's adb to adbd.
    fn adb_link() -> AdbLink {
        AdbLink::new(
            Box::new(|| Ok(host_link::link("adb")?.map(UnixStream::from))),
            Box::new(|| {
                UnixStream::connect_addr(&SocketAddr::from_abstract_name(adb_link::ADBD_SOCKET)?)
            }),
        )
    }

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

    /// Makes Android's system certificates hold the root certificates the host added, and no
    /// other of the host's: in the tmpfs folders `dsa-cacerts.rc` binds over Android's, so
    /// every app sees the change at once. Says what changed.
    #[cfg(target_os = "android")]
    fn install_host_certificates(
        certificates: &dsa_protocol::control::HostCertificates,
    ) -> dsa_guest_channeld::cacerts::Report {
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
        report
    }

    /// Off Android there are no system certificate folders to add to.
    #[cfg(not(target_os = "android"))]
    fn install_host_certificates(
        _certificates: &dsa_protocol::control::HostCertificates,
    ) -> dsa_guest_channeld::cacerts::Report {
        Default::default()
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
        let mut connector = HostConnector("keymint");
        keymint_key::run(
            &mut connector,
            &hello,
            secret.as_ref(),
            dir,
            &Retry::default(),
            &|line: &str| say!("{line}"),
        )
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
        if std::env::args().nth(1).as_deref() == Some("--shell-host") {
            let socket = std::env::args_os().nth(2);
            let socket = socket.unwrap_or(dsa_guest_channeld::shell_host::SOCKET.into());
            return match dsa_guest_channeld::shell_host::run(socket.as_ref()) {
                Ok(()) => 0,
                Err(error) => {
                    say!("shell host failed: {error}");
                    1
                }
            };
        }
        if std::env::args().nth(1).as_deref() == Some("--share-mount") {
            return dsa_guest_channeld::share_mount::run(&read_property, &say_line);
        }
        if std::env::args().nth(1).as_deref() == Some("--share-unmount") {
            return dsa_guest_channeld::share_mount::run_unmount(&say_line);
        }
        if std::env::args().nth(1).as_deref() == Some("--guest-files") {
            return dsa_guest_channeld::guest_files::run(&say_line);
        }
        if std::env::args().nth(1).as_deref() == Some("--keymint-key") {
            return keymint_key();
        }
        if std::env::args().nth(1).as_deref() == Some("--google-device-id") {
            return google_device_id();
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
        if std::env::args().nth(1).as_deref() == Some(dsa_guest_channeld::apk_hashes::MODE) {
            return dsa_guest_channeld::apk_hashes::run(&say_line);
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
            return data_template::run(
                || std::fs::File::open(data_template::TEMPLATE),
                || Device::open_unmounted(USERDATA),
                &say_line,
            );
        }
        if std::env::args().nth(1).as_deref() == Some(dsa_guest_channeld::data_fill::MODE) {
            use dsa_guest_channeld::data_fill::{self, system::SystemData};
            // Runs after /data is mounted (dsa-channeld.rc).
            return data_fill::run(&mut SystemData, &say_line);
        }
        if std::env::args().nth(1).as_deref() == Some("--memory-report") {
            return dsa_guest_channeld::memory_report::run(&say_line);
        }
        if std::env::args().nth(1).as_deref() == Some(dsa_guest_channeld::page_cache_files::MODE) {
            return dsa_guest_channeld::page_cache_files::run();
        }
        let bootconfig = match bootconfig_path() {
            Ok(path) => path,
            Err(why) => {
                say!("{why}");
                return 2;
            }
        };
        let secret = match std::fs::read_to_string(&bootconfig) {
            Ok(text) => match secret_from_bootconfig(&text) {
                Some(secret) => secret,
                None => {
                    say!(
                        "{} has no {BOOTCONFIG_KEY}; the host did not start this \
                         boot, so there is nothing to connect to",
                        bootconfig
                    );
                    return 1;
                }
            },
            Err(error) => {
                say!("could not read {}: {error}", bootconfig);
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
        let mut connector = HostConnector("control");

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
        // The host's terminal: its shells run in the shell host, which init starts while one
        // is open, each on a connection of its own past the control channel's handshake.
        let terminals = dsa_guest_channeld::shell_host::Terminals::new(
            to_host.clone(),
            Box::new(|on| {
                set_property(
                    dsa_guest_channeld::shell_host::PROPERTY,
                    if on { "1" } else { "0" },
                )
            }),
            {
                let credentials = credentials.clone();
                Box::new(move || {
                    let limit = std::time::Duration::from_secs(10);
                    let socket = host_link::link("shell")
                        .map_err(|e| e.to_string())?
                        .ok_or("the kernel has no device for the host's shells")?;
                    let mut connection = host_link::borrowed(&socket).map_err(|e| e.to_string())?;
                    guest_connect(
                        &mut *connection,
                        &credentials.hello,
                        &credentials.secret,
                        limit,
                    )
                    .map_err(|e| e.to_string())?;
                    Ok(socket)
                })
            },
            dsa_guest_channeld::shell_host::listener(),
            dsa_guest_channeld::shell_host::SHELL_UID,
        );
        // The host's key map touches on a touchscreen of their own, made now, before Android's
        // framework starts: one that came later would change every app's configuration.
        let key_map_touches = match dsa_guest_channeld::key_map_touch::uinput::make() {
            Ok(device) => Some(Arc::new(KeyMapTouchscreen::new(device))),
            Err(why) => {
                say!("could not make the key map's touchscreen ({why}); the key map touches as fingers");
                None
            }
        };
        // The mouse the host's mouse moves, made now for the same reason. Without it the
        // agent is refused, and the mouse does nothing in the guest.
        let guest_mouse = match dsa_guest_channeld::guest_mouse::uinput::make() {
            Ok(device) => Some(Arc::new(dsa_guest_channeld::guest_mouse::GuestMouse::new(
                device,
            ))),
            Err(why) => {
                say!("could not make the guest's mouse ({why}); the host's mouse does not reach Android");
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
        let adb = adb_link();
        let router = Arc::new(
            Router::new(to_host, check_agent)
                .bluetooth_hal_check(check_bluetooth_hal)
                .radio_hal_check(check_radio_hal)
                .on_developer_mode(move |on| switch_adb(&adb, on))
                .on_adb_key(Arc::new(dsa_guest_channeld::adb_key::AdbKeys::new(
                    put_adb_key,
                )))
                .on_device_port(count_device_port)
                .on_file_view(start_file_server)
                .on_power_off(power_off)
                .on_file_sharing(switch_shares)
                .on_host_certificates(install_host_certificates)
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
                .on_guest_mouse(guest_mouse)
                .on_shells(move |body| terminals.from_host(body))
                .on_root_elevation(Arc::clone(&su_relay), move |config| {
                    su_config.apply(config);
                }),
        );
        let (to_guest, from_host) = mpsc::channel::<Vec<u8>>();
        // The guest's log goes on a connection of its own, past the same handshake as the control
        // channel, and only while the host asks for it.
        let connect_log: Arc<PortConnector> = {
            let credentials = credentials.clone();
            Arc::new(move || {
                let mut connection = HostConnector("log")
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
        {
            let router = Arc::clone(&router);
            thread::spawn(move || watch_boot(router));
        }
        start_device_port_count();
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

        say!("connecting to the host");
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
