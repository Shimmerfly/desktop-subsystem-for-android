//! The guest's DNS on the real image, end to end: the service boots the published image with
//! its network on, a name that only the host's resolver knows (an entry the check adds to the
//! runner's hosts file, which no DNS server has) resolves in Android to the same address, and a
//! name that does not exist does not resolve. The queries go from Android's resolver through
//! the control daemon's stub and the DNS port to the host's resolver.
//!
//! Those two alone pass without the packet filter rules that send the guest's queries to the
//! stub: passt's DHCP names a DNS server that passt forwards to the runner's own resolver, which
//! reads the same hosts file. Development build 85 shipped with the rules never installed (the
//! redirect's SELinux domain refused iptables the socket it reads a port with) and this check
//! still passed. So the check also asks a DNS server address nothing answers on (TEST-NET-1),
//! over UDP and over TCP, from the shell: only the redirect, an `OUTPUT` jump to the `dsa_dns`
//! chain and its rules, can bring the host's answer back. And the redirect helper's own report in
//! the kernel log must say the rules are in place, with no failed step of iptables or ip6tables.
//!
//! It needs crosvm, passt and the image (`DSA_CROSVM`, `DSA_WIDGET_TEST_IMAGE`), adb (`DSA_ADB`),
//! and `sudo` without a password to add the hosts file entry, as CI's runners have. Without
//! crosvm or the image it says it skipped.
#![cfg(target_os = "linux")]

mod boot_check;

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use boot_check::adb::Adb;
use boot_check::{lock, Process as Service, Watchdog};
use dsa_host_core::guest_log::LogFilter;
use dsa_host_core::host_api::HostApiClient;

/// The name only the runner's hosts file has, and its address (TEST-NET-2, never routed).
const HOST_ONLY: &str = "dsa-host-only.dns-check.test";
const HOST_ONLY_ADDRESS: &str = "198.51.100.7";
/// A name nothing resolves (RFC 6761 keeps `.invalid` from ever existing).
const NOWHERE: &str = "dsa-nowhere.invalid";
/// A DNS server address no server answers on (TEST-NET-1, RFC 5737, never routed): a query sent
/// there is answered only when the redirect sends it to the stub.
const NO_SERVER: &str = "192.0.2.1";

/// What the redirect helper says in the kernel log when the rules are in place, and before each
/// step of iptables or ip6tables that failed (`dsa-channeld --dns-redirect`).
const REDIRECT_ON: &str = "the guest's DNS queries go to the DNS stub, which asks the host";
const REDIRECT_PROBLEM: &str = "the DNS redirect: ";

const BUDGET: Duration = Duration::from_secs(690);
const OVERRUN: Duration = Duration::from_secs(60);

fn scratch() -> PathBuf {
    // Short: the service's socket goes inside, and a socket's path has at most 107 bytes.
    let dir = std::env::temp_dir().join(format!("dns-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Fails the test with what the service printed and the guest log's last lines.
fn fail(why: String, service: &Service, log: &Mutex<Vec<String>>) -> ! {
    let tail = {
        let log = lock(log);
        let _ = std::fs::write(service.log.with_file_name("guest.log"), log.join("\n"));
        log[log.len().saturating_sub(300)..].join("\n")
    };
    panic!(
        "{why}\n--- the service's output ---\n{}\n--- the guest log's last lines ---\n{tail}",
        service.log(),
    )
}

fn client(socket: &Path, wait: Duration) -> HostApiClient {
    boot_check::client(socket, "dns-test", wait)
}

/// The hosts file entry, added for the check and removed when it ends.
struct HostsEntry;

impl HostsEntry {
    fn add() -> Result<HostsEntry, String> {
        let line = format!("{HOST_ONLY_ADDRESS} {HOST_ONLY}");
        let status = Command::new("sudo")
            .args([
                "-n",
                "sh",
                "-c",
                &format!("printf '%s\\n' '{line}' >> /etc/hosts"),
            ])
            .status()
            .map_err(|e| format!("sudo: {e}"))?;
        if !status.success() {
            return Err(format!(
                "sudo could not add {line} to /etc/hosts ({status})"
            ));
        }
        Ok(HostsEntry)
    }
}

impl Drop for HostsEntry {
    fn drop(&mut self) {
        let _ = Command::new("sudo")
            .args([
                "-n",
                "sed",
                "-i",
                &format!("/ {}$/d", HOST_ONLY.replace('.', "\\.")),
                "/etc/hosts",
            ])
            .status();
    }
}

/// What Android's resolver gives for `name`: the address `ping` names, or `None` when it says
/// the host is unknown. `ping` resolves through netd like any app does.
fn resolve_in_android(adb: &Adb, name: &str) -> Result<Option<String>, String> {
    let output = adb.shell(&format!("ping -c 1 -W 1 {name} 2>&1; true"))?;
    if output.contains("unknown host") {
        return Ok(None);
    }
    let first = output
        .lines()
        .find(|l| l.starts_with("PING "))
        .ok_or_else(|| {
            format!("ping said neither an address nor an unknown host for {name}: {output}")
        })?;
    let address = first
        .split('(')
        .nth(1)
        .and_then(|rest| rest.split(')').next())
        .map(str::to_string);
    Ok(address)
}

/// A DNS query for the IPv4 address of `name`, as it goes on the wire (recursion desired).
fn dns_query(name: &str) -> Vec<u8> {
    // The ID, the flags, one question and no other records.
    let mut query = vec![0x44, 0x53, 0x01, 0x00, 0, 1, 0, 0, 0, 0, 0, 0];
    for label in name.split('.') {
        query.push(label.len() as u8);
        query.extend_from_slice(label.as_bytes());
    }
    // The root, type A, class IN.
    query.extend_from_slice(&[0, 0, 1, 0, 1]);
    query
}

/// `bytes` as `printf` writes them from octal escapes: the shell has no other way to make a
/// binary DNS query.
fn octal_escapes(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("\\{b:03o}")).collect()
}

/// The bytes `od -An -v -tx1` printed.
fn od_bytes(printed: &str) -> Vec<u8> {
    printed
        .split_whitespace()
        .filter_map(|hex| u8::from_str_radix(hex, 16).ok())
        .collect()
}

/// Whether a DNS answer (over TCP, after its two length bytes) answers [`dns_query`]'s ID and
/// carries `address`.
fn answers_with(answer: &[u8], address: &str) -> bool {
    let Ok(address) = address.parse::<std::net::Ipv4Addr>() else {
        return false;
    };
    let id = [0x44, 0x53];
    let carries = answer.windows(4).any(|w| w == address.octets());
    let answered = answer.windows(2).take(3).any(|w| w == id);
    answered && carries
}

/// Asks [`NO_SERVER`] for [`HOST_ONLY`] from the shell, over UDP or TCP, and returns the
/// answer's bytes: none unless the redirect sent the query to the stub.
fn ask_no_server(adb: &Adb, tcp: bool) -> Result<Vec<u8>, String> {
    let message = dns_query(HOST_ONLY);
    let query = if tcp {
        // DNS over TCP puts the message's length before it.
        let mut framed = (message.len() as u16).to_be_bytes().to_vec();
        framed.extend_from_slice(&message);
        framed
    } else {
        message
    };
    let udp = if tcp { "" } else { "-u " };
    // -w bounds the connection, -W an idle wait for the answer, -q the wait after the query is
    // sent: without the redirect nothing ever answers, and the command ends after 3 s.
    let command = format!(
        "printf '{}' | nc {udp}-w 3 -W 3 -q 3 {NO_SERVER} 53 | od -An -v -tx1; true",
        octal_escapes(&query)
    );
    Ok(od_bytes(&adb.shell(&command)?))
}

/// What the redirect helper's lines in the kernel log say went wrong: each failed step of
/// iptables or ip6tables, and a log without a run that put the rules in place.
fn redirect_problems(kernel_log: &str) -> Vec<String> {
    let mut problems: Vec<String> = kernel_log
        .lines()
        .filter(|line| {
            line.contains(REDIRECT_PROBLEM)
                || line.contains("the DNS redirect could not be switched on")
        })
        .map(|line| format!("the DNS redirect helper failed: {}", line.trim()))
        .collect();
    if !kernel_log.contains(REDIRECT_ON) {
        problems.push(format!(
            "the DNS redirect helper never said \"{REDIRECT_ON}\" in the kernel log"
        ));
    }
    problems
}

#[test]
fn fr28_a_redirect_whose_rules_failed_fails_the_dns_check() {
    // What development build 85's kernel log said: the property was on, and the rules never went
    // in.
    let failed = "\
[   14.542136] dsa-channeld: the DNS redirect: /system/bin/iptables -w -t nat -A dsa_dns ! -d 127.0.0.0/8 -p udp --dport 53 -j REDIRECT --to-ports 5553: iptables v1.8.11 (legacy): Port \"53\" does not resolve to anything.
[   14.542136] Try `iptables -h' or 'iptables --help' for more information.
[   14.542144] dsa-channeld: the DNS redirect: /system/bin/ip6tables -w -t nat -A dsa_dns ! -d ::1/128 -p udp --dport 53 -j REDIRECT --to-ports 5553: ip6tables v1.8.11 (legacy): Port \"53\" does not resolve to anything.
[   14.542148] dsa-channeld: the DNS redirect could not be switched on; the guest keeps asking its network's DNS servers
";
    let problems = redirect_problems(failed);
    assert_eq!(problems.len(), 4, "{problems:?}");
    assert!(problems.iter().any(|p| p.contains("ip6tables")));
    assert!(problems.last().unwrap().contains("never said"));

    let worked = format!("[   14.5] dsa-channeld: {REDIRECT_ON}\n");
    assert_eq!(redirect_problems(&worked), Vec::<String>::new());
    // Only an IPv6 failure still fails the check: the IPv6 rules matter as much.
    let ipv6 = format!(
        "{worked}[   14.6] dsa-channeld: the DNS redirect: /system/bin/ip6tables -w -t nat -N dsa_dns: refused\n"
    );
    assert_eq!(redirect_problems(&ipv6).len(), 1);
}

#[test]
fn fr28_the_check_reads_the_hosts_answer_from_a_server_nothing_answers_on() {
    let query = dns_query(HOST_ONLY);
    // dsa-host-only.dns-check.test: 13, 9 and 4 letters, each with its length.
    assert_eq!(query.len(), 12 + 1 + 13 + 1 + 9 + 1 + 4 + 1 + 4);
    assert_eq!(&query[..2], &[0x44, 0x53]);
    assert_eq!(octal_escapes(&[0, 0x44, 255]), "\\000\\104\\377");
    // An answer: the header with the query's ID, the question, and an A record.
    let mut answer = vec![0x44, 0x53, 0x81, 0x80, 0, 1, 0, 1, 0, 0, 0, 0];
    answer.extend_from_slice(&query[12..]);
    answer.extend_from_slice(&[0xc0, 0x0c, 0, 1, 0, 1, 0, 0, 0, 60, 0, 4, 198, 51, 100, 7]);
    let printed: String = answer.iter().map(|b| format!(" {b:02x}")).collect();
    assert!(answers_with(&od_bytes(&printed), HOST_ONLY_ADDRESS));
    // Over TCP, after the length.
    let mut tcp = (answer.len() as u16).to_be_bytes().to_vec();
    tcp.extend_from_slice(&answer);
    assert!(answers_with(&tcp, HOST_ONLY_ADDRESS));
    // Nothing came back, or another address did.
    assert!(!answers_with(&[], HOST_ONLY_ADDRESS));
    assert!(!answers_with(&answer, "198.51.100.8"));
}

#[test]
fn fr28_android_resolves_names_through_the_host() {
    let (Some(crosvm), Some(image)) = (
        std::env::var_os("DSA_CROSVM").map(PathBuf::from),
        std::env::var_os("DSA_WIDGET_TEST_IMAGE").map(PathBuf::from),
    ) else {
        eprintln!("skipped: DSA_CROSVM and DSA_WIDGET_TEST_IMAGE name no crosvm and image");
        return;
    };
    let kernel = std::env::var_os("DSA_WIDGET_TEST_KERNEL").map(PathBuf::from);
    let adb_program = std::env::var_os("DSA_ADB")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("adb"));
    let started = Instant::now();
    let deadline = started + BUDGET;
    let _watchdog = Watchdog::start("the DNS check", BUDGET + OVERRUN);
    let _entry = HostsEntry::add().expect("the hosts file entry only the host knows");
    let dir = scratch();
    let socket = dir.join("host.sock");
    let config = dir.join("dsa-hostd.json");
    let settings = serde_json::json!({
        "image_dir": image,
        "kernel": kernel,
        "crosvm": crosvm,
        "socket": socket,
        "machine_dir": dir.join("machine"),
        "network": true,
        "memory_mb": 4096,
        "processors": 2,
        "data_disk_size_gb": 8,
    });
    std::fs::write(&config, settings.to_string()).unwrap();
    let service = Service::spawn(
        Command::new(env!("CARGO_BIN_EXE_dsa-linux-hostd"))
            .arg("--config")
            .arg(&config),
        dir.join("hostd.log"),
    );
    let _compositor = Service::spawn(
        Command::new(env!("CARGO_BIN_EXE_dsa-compositor")).env("DSA_SOCKET", &socket),
        dir.join("compositor.log"),
    );
    let _devices = Service::spawn(
        Command::new(env!("CARGO_BIN_EXE_dsa-devices"))
            .arg("--socket")
            .arg(&socket),
        dir.join("devices.log"),
    );
    let mut api = client(&socket, Duration::from_secs(30));
    let log: Arc<Mutex<Vec<String>>> = Arc::default();
    {
        let reader = client(&socket, Duration::from_secs(10))
            .watch_log(&LogFilter::default(), false)
            .expect("reading the guest log");
        let log = Arc::clone(&log);
        std::thread::spawn(move || {
            let mut reader = reader;
            loop {
                match reader.next(Duration::from_secs(5)) {
                    Ok(Some(batch)) => {
                        let mut log = lock(&log);
                        for entry in batch.entries {
                            log.push(entry.threadtime());
                        }
                    }
                    Ok(None) => {}
                    Err(_) => return,
                }
            }
        });
    }
    let boot = deadline.saturating_duration_since(Instant::now()) - Duration::from_secs(180);
    if let Err(why) = api.ensure_running(
        boot,
        || client(&socket, Duration::from_secs(10)).watch_status(),
        |state| {
            eprintln!("{} s: Android is {state:?}", started.elapsed().as_secs());
        },
    ) {
        fail(
            format!("Android did not become ready: {why}"),
            &service,
            &log,
        );
    }

    // Developer mode, so adb reaches the guest through the service's loopback port.
    let mut wanted = match api.settings() {
        Ok(report) => report.settings,
        Err(why) => fail(format!("reading the settings: {why}"), &service, &log),
    };
    wanted.developer_mode = true;
    wanted.adb_auto_connect = false;
    let port = wanted.adb_port;
    if let Err(why) = api.set_settings(&wanted) {
        fail(format!("turning developer mode on: {why}"), &service, &log);
    }
    let adb = Adb {
        program: adb_program,
        serial: format!("127.0.0.1:{port}"),
        blank_screencaps: RefCell::default(),
    };
    if let Err(why) = adb.connect(Duration::from_secs(120)) {
        fail(
            format!("adb did not reach the guest: {why}"),
            &service,
            &log,
        );
    }

    // The redirect goes on once the daemon reaches the host's DNS port, and Android's network
    // comes up by DHCP from passt; both are waited for.
    let wait = Instant::now() + Duration::from_secs(120);
    let mut last;
    let resolved = loop {
        let switch = adb.shell("getprop vendor.dsa.dns").unwrap_or_default();
        match resolve_in_android(&adb, HOST_ONLY) {
            Ok(Some(address)) if switch.trim() == "on" => break address,
            Ok(other) => {
                last = format!("vendor.dsa.dns is {:?}, ping gave {other:?}", switch.trim())
            }
            Err(why) => last = why,
        }
        if Instant::now() >= wait {
            let redirect = adb
                .shell("dumpsys connectivity | grep -i dns | head -20")
                .unwrap_or_default();
            fail(
                format!("{HOST_ONLY}, which only the host's hosts file has, did not resolve in Android: {last}\n{redirect}"),
                &service,
                &log,
            );
        }
        std::thread::sleep(Duration::from_secs(3));
    };
    if resolved != HOST_ONLY_ADDRESS {
        fail(
            format!("{HOST_ONLY} resolved to {resolved} in Android, not to the host's {HOST_ONLY_ADDRESS}"),
            &service,
            &log,
        );
    }
    eprintln!("{HOST_ONLY} resolved in Android to {resolved}, as the host's resolver says");

    match resolve_in_android(&adb, NOWHERE) {
        Ok(None) => eprintln!("{NOWHERE} does not resolve in Android either"),
        Ok(Some(address)) => fail(
            format!("{NOWHERE}, which the host's resolver does not know, resolved in Android to {address}"),
            &service,
            &log,
        ),
        Err(why) => fail(why, &service, &log),
    }

    // The redirect helper runs when the property turns on: logcat follows the kernel log and
    // ends at its last word (on, or could not), so nothing here waits on a timer. adb's own
    // bound ends it should the helper never run; the log read after it says so.
    let _ = adb.shell(
        "logcat -b kernel -m 1 -e 'DNS stub, which asks the host|DNS redirect could not be switched on'",
    );
    let kernel_log = adb.shell("logcat -d -b kernel").unwrap_or_default();
    let problems = redirect_problems(&kernel_log);
    if !problems.is_empty() {
        fail(problems.join("\n"), &service, &log);
    }
    // The rules themselves: only the jump from OUTPUT to dsa_dns and the chain's rules bring the
    // host's answer back from an address no DNS server is on, over UDP and over TCP alike.
    for tcp in [false, true] {
        let over = if tcp { "TCP" } else { "UDP" };
        match ask_no_server(&adb, tcp) {
            Ok(answer) if answers_with(&answer, HOST_ONLY_ADDRESS) => eprintln!(
                "a DNS query over {over} to {NO_SERVER}, where no server is, got the host's answer: \
                 the packet filter sends it to the stub"
            ),
            Ok(answer) => fail(
                format!(
                    "a DNS query over {over} to {NO_SERVER}, where no server is, did not come back \
                     with the host's {HOST_ONLY_ADDRESS} for {HOST_ONLY} ({} bytes came back): the \
                     packet filter does not send the guest's DNS queries to the stub",
                    answer.len()
                ),
                &service,
                &log,
            ),
            Err(why) => fail(why, &service, &log),
        }
    }
    let service_log = service.log();
    if !service_log.contains("the guest's DNS queries are answered by this host's resolver") {
        fail(
            "the service never said it answered the guest's DNS queries".into(),
            &service,
            &log,
        );
    }
}
