//! `/data` on the real image, in the host's room: the service boots the published image with
//! the host volume's numbers a Windows host hands the guest (`test_data_space`), on a new data
//! disk, and the guest's kernel must show them, grow `/data` as it fills and stop it at the
//! room. A second boot without them must leave `/data` as Android formats it.
//!
//! With the host's numbers, in one boot, each step named as the check it is:
//! - the small file system is laid on the new disk, and `statfs` shows the host volume as the
//!   size and the room as free (`nfr9_statfs_shows_the_host_volume`);
//! - a burst of writes that leaves less than the grow line free grows the file system ahead of
//!   the writes (`nfr9_a_write_burst_grows_the_file_system`);
//! - small files until the inodes run out grow it too, and no file fails
//!   (`nfr9_running_out_of_inodes_grows_the_file_system`);
//! - an allocation larger than the file system has free, within the room, grows it where the
//!   allocation would fail (`nfr9_fallocate_beyond_the_file_system_grows_it`);
//! - the reserved blocks keep their count through each growth
//!   (`nfr9_growth_keeps_the_reserved_blocks`);
//! - writes past the room end with "no space left", for the shell the reserved blocks before
//!   it and for root at it, and the kernel logs no file system or I/O error
//!   (`nfr9_writes_stop_at_the_host_room`).
//!
//! It needs crosvm and the image (`DSA_CROSVM`, `DSA_WIDGET_TEST_IMAGE`), adb (`DSA_ADB`), and
//! `sudo` without a password to switch root elevation on (root's write past the room), as CI's
//! runners have. Without crosvm or the image it says it skipped. Each boot has a data disk of its
//! own, a sparse copy of the image's, in a folder that goes with the check; the check writes
//! about 5 GiB of it.
#![cfg(target_os = "linux")]

mod boot_check;

use std::cell::RefCell;
use std::os::unix::fs::PermissionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use boot_check::adb::Adb;
use boot_check::{lock, Process as Service, Watchdog};
use dsa_host_core::disk::gpt;
use dsa_host_core::guest_log::LogFilter;
use dsa_host_core::host_api::HostApiClient;

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;

/// What the host hands the guest: a volume far larger than the data disk, as a host drive is,
/// and a room smaller than the image's 64 GiB disk, so the room and not the disk is what stops
/// the writes.
const VOLUME: u64 = 1024 * GIB;
const ROOM: u64 = 28 * GIB;
const GROW_BELOW: u64 = 4 * GIB;
const GROW_STEP: u64 = 8 * GIB;
/// The reserved blocks the image's fstab gives `/data` (`reservedsize=128M`).
const RESERVED: u64 = 128 * MIB;

/// What the guest says in the kernel log when it laid the small file system, when it handed
/// `/data` the host's numbers, and when the kernel grew `/data`.
const LAID: &str = "disk: laid a 8192 MiB file system on the wiped /data";
const HANDED: &str = "disk: /data shows the host volume's";
const GREW: &str = "grew on demand from";
/// What the kernel log must never say while `/data` fills.
const FAULTS: [&str; 4] = [
    "EXT4-fs error",
    "I/O error",
    "Delayed block allocation failed",
    "This should not happen",
];

/// Where the check writes: the shell's own folder on `/data`.
const SCRATCH: &str = "/data/local/tmp/disk-check";

const BUDGET: Duration = Duration::from_secs(1500);
const UPSTREAM_BUDGET: Duration = Duration::from_secs(600);
const OVERRUN: Duration = Duration::from_secs(60);

fn scratch(name: &str) -> PathBuf {
    // Short: the service's socket goes inside, and a socket's path has at most 107 bytes.
    let dir = std::env::temp_dir().join(format!("disk-test-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// A new data disk, which the service makes from the image's template. Its folder is under
/// `/var/tmp`, which is on a disk where `/tmp` may be in memory, and is deleted with this.
struct DataDisk(PathBuf);

impl DataDisk {
    fn new(name: &str) -> DataDisk {
        let dir = Path::new("/var/tmp").join(format!("disk-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        DataDisk(dir)
    }

    fn path(&self) -> PathBuf {
        self.0.join("data.img")
    }

    /// The size of the partition `/data` is on, from the disk's partition table.
    fn userdata_bytes(&self) -> Result<u64, String> {
        let path = self.path();
        let read = std::fs::File::open(&path).and_then(|mut disk| gpt::partitions(&mut disk));
        read.map_err(|e| format!("reading {}: {e}", path.display()))?
            .iter()
            .find(|partition| partition.name == "userdata")
            .map(|partition| partition.len)
            .ok_or_else(|| format!("{} has no userdata partition", path.display()))
    }
}

impl Drop for DataDisk {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn client(socket: &Path, wait: Duration) -> HostApiClient {
    boot_check::client(socket, "disk-test", wait)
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

/// `/data` as `statfs` shows it to an app, in bytes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Statfs {
    total: u64,
    free: u64,
    available: u64,
}

impl Statfs {
    /// What `stat -f -c '%s %b %f %a'` printed: the block size, then the total, free and
    /// available blocks.
    fn parse(printed: &str) -> Result<Statfs, String> {
        let numbers: Vec<u64> = printed
            .split_whitespace()
            .map(str::parse)
            .collect::<Result<_, _>>()
            .map_err(|_| format!("stat -f printed no numbers: {printed:?}"))?;
        let [block, total, free, available] = numbers[..] else {
            return Err(format!("stat -f printed no four numbers: {printed:?}"));
        };
        Ok(Statfs {
            total: block * total,
            free: block * free,
            available: block * available,
        })
    }

    /// The blocks only root may use: what is free less what is available.
    fn reserved(&self) -> u64 {
        self.free.saturating_sub(self.available)
    }
}

fn statfs(adb: &Adb) -> Result<Statfs, String> {
    Statfs::parse(&adb.shell("stat -f -c '%s %b %f %a' /data/local/tmp")?)
}

fn kernel_log(adb: &Adb) -> String {
    adb.shell("logcat -d -b kernel").unwrap_or_default()
}

/// How often the kernel grew `/data` so far.
fn growths(adb: &Adb) -> usize {
    kernel_log(adb).matches(GREW).count()
}

/// The kernel log's lines that say a file system or I/O error.
fn faults(kernel_log: &str) -> Vec<String> {
    kernel_log
        .lines()
        .filter(|line| FAULTS.iter().any(|fault| line.contains(fault)))
        .map(|line| line.trim().to_string())
        .collect()
}

/// Waits for the kernel to say it grew `/data` more than `before` times: a growth below the
/// line runs on a work item, after the write that called for it. logcat reads the kernel log
/// from its start, follows it and ends at that many growths; adb's own bound ends it should
/// the growth never come.
fn wait_for_growth(adb: &Adb, before: usize) -> bool {
    let _ = adb.shell(&format!("logcat -b kernel -m {} -e '{GREW}'", before + 1));
    growths(adb) > before
}

/// `fallocate` of `bytes` at `file`, as the shell or (with `root`) as root through su: its
/// output and whether it succeeded. adb ends with the last command's status, so `true` keeps
/// a refused `fallocate` from looking like an adb that failed.
fn fallocate(adb: &Adb, file: &str, bytes: u64, root: bool) -> Result<(bool, String), String> {
    let command = format!("fallocate -l {bytes} {file} 2>&1 && echo allocated");
    let output = if root {
        adb.shell(&format!("su -c '{command}'; true"))?
    } else {
        adb.shell(&format!("{command}; true"))?
    };
    Ok((output.contains("allocated"), output))
}

fn no_space(output: &str) -> bool {
    output.contains("No space left on device")
}

/// The service's settings as an administrator: switching root elevation on takes one, so the
/// check runs this test itself through sudo.
fn set_root_elevation(socket: &Path) -> Result<(), String> {
    let executable = std::env::current_exe().map_err(|e| e.to_string())?;
    let output = Command::new("sudo")
        .arg("-n")
        .arg("env")
        .arg(format!("DSA_DISK_TEST_SOCKET={}", socket.display()))
        .arg(executable)
        .args(["--exact", "nfr9_set_root_elevation_as_admin", "--nocapture"])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "switching root elevation on: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    Ok(())
}

#[test]
fn nfr9_set_root_elevation_as_admin() {
    let Some(socket) = std::env::var_os("DSA_DISK_TEST_SOCKET") else {
        return;
    };
    let mut api = client(Path::new(&socket), Duration::from_secs(10));
    let mut settings = api.settings().unwrap().settings;
    settings.root_elevation = true;
    api.set_settings(&settings).unwrap();
}

/// A booted guest: the programs the check started, the guest log, and adb.
struct Booted {
    service: Service,
    _compositor: Service,
    _devices: Service,
    log: Arc<Mutex<Vec<String>>>,
    adb: Adb,
    dir: PathBuf,
    /// Last, so the programs that use it have ended when it goes.
    disk: DataDisk,
}

impl Booted {
    fn fail(&self, why: String) -> ! {
        fail(why, &self.service, &self.log)
    }
}

/// Boots the image on a new data disk, with `data_space` handed to `/data`,
/// and connects adb. With `root`, root elevation is on and every su request is approved.
fn boot(
    name: &str,
    data_space: Option<serde_json::Value>,
    root: bool,
    deadline: Instant,
) -> Option<Booted> {
    let (Some(crosvm), Some(image)) = (
        std::env::var_os("DSA_CROSVM").map(PathBuf::from),
        std::env::var_os("DSA_WIDGET_TEST_IMAGE").map(PathBuf::from),
    ) else {
        eprintln!("skipped: DSA_CROSVM and DSA_WIDGET_TEST_IMAGE name no crosvm and image");
        return None;
    };
    let kernel = std::env::var_os("DSA_WIDGET_TEST_KERNEL").map(PathBuf::from);
    let adb_program = std::env::var_os("DSA_ADB")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("adb"));
    let started = Instant::now();
    let dir = scratch(name);
    let disk = DataDisk::new(name);
    let approver = dir.join("approver");
    std::fs::create_dir_all(&approver).unwrap();
    std::fs::set_permissions(&approver, std::fs::Permissions::from_mode(0o700)).unwrap();
    std::fs::write(approver.join("answer"), "approve").unwrap();
    let socket = dir.join("host.sock");
    let config = dir.join("dsa-hostd.json");
    let mut settings = serde_json::json!({
        "image_dir": image,
        "kernel": kernel,
        "crosvm": crosvm,
        "socket": socket,
        "machine_dir": dir.join("machine"),
        "network": false,
        "memory_mb": 4096,
        "processors": 2,
        "test_data_disk": disk.path(),
        "test_root_approver": approver,
    });
    if let Some(space) = data_space {
        settings["test_data_space"] = space;
    }
    std::fs::write(&config, settings.to_string()).unwrap();
    let service = Service::spawn(
        Command::new(env!("CARGO_BIN_EXE_dsa-linux-hostd"))
            .arg("--config")
            .arg(&config),
        dir.join("hostd.log"),
    );
    let compositor = Service::spawn(
        Command::new(env!("CARGO_BIN_EXE_dsa-compositor")).env("DSA_SOCKET", &socket),
        dir.join("compositor.log"),
    );
    let devices = Service::spawn(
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
    // Before Android first starts, so its first boot has su.
    if root {
        if let Err(why) = set_root_elevation(&socket) {
            fail(why, &service, &log);
        }
    }
    let boot = deadline
        .saturating_duration_since(Instant::now())
        .saturating_sub(Duration::from_secs(120));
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
    Some(Booted {
        service,
        _compositor: compositor,
        _devices: devices,
        log,
        adb,
        dir,
        disk,
    })
}

/// Runs `script` in the shell, failing the check with `check`'s name when it did not print
/// `done`.
fn run(booted: &Booted, check: &str, script: &str) -> String {
    match booted.adb.shell(&format!("{script} && echo done")) {
        Ok(output) if output.lines().any(|l| l.trim() == "done") => output,
        Ok(output) => booted.fail(format!("{check}: {script} failed: {output}")),
        Err(why) => booted.fail(format!("{check}: {script}: {why}")),
    }
}

fn read_statfs(booted: &Booted, check: &str) -> Statfs {
    statfs(&booted.adb).unwrap_or_else(|why| booted.fail(format!("{check}: {why}")))
}

#[test]
fn nfr9_data_lives_in_the_host_room() {
    let started = Instant::now();
    let deadline = started + BUDGET;
    let _watchdog = Watchdog::start("the /data check", BUDGET + OVERRUN);
    let space = serde_json::json!({
        "volume_bytes": VOLUME,
        "room_bytes": ROOM,
        "grow_below_bytes": GROW_BELOW,
        "grow_step_bytes": GROW_STEP,
    });
    let Some(booted) = boot("room", Some(space), true, deadline) else {
        return;
    };
    let adb = &booted.adb;
    run(
        &booted,
        "setup",
        &format!("rm -rf {SCRATCH} && mkdir -p {SCRATCH}"),
    );

    // nfr9_statfs_shows_the_host_volume
    let check = "nfr9_statfs_shows_the_host_volume";
    let log = kernel_log(adb);
    if !log.contains(LAID) {
        booted.fail(format!(
            "{check}: the guest never said \"{LAID}\": the new /data was not laid small"
        ));
    }
    if !log.contains(HANDED) {
        booted.fail(format!(
            "{check}: the guest never said \"{HANDED}\": the host's numbers did not reach /data"
        ));
    }
    let first = read_statfs(&booted, check);
    if first.total != VOLUME {
        booted.fail(format!(
            "{check}: statfs shows {} bytes as /data's size, not the host volume's {VOLUME}: {first:?}",
            first.total
        ));
    }
    // The room counts from what /data had in use when it was handed over; the boot has
    // written a little since.
    if first.free > ROOM || first.free + GIB < ROOM {
        booted.fail(format!(
            "{check}: statfs shows {} bytes free, not about the host's room of {ROOM}: {first:?}",
            first.free
        ));
    }
    let reserved = first.reserved();
    // The fstab's 128 MiB, and the kernel's own small reserve for delayed allocation
    // (at most 4096 blocks).
    if !(RESERVED..=RESERVED + 16 * MIB).contains(&reserved) {
        booted.fail(format!(
            "nfr9_growth_keeps_the_reserved_blocks: /data reserves {reserved} bytes at the start, \
             not the fstab's {RESERVED}: {first:?}"
        ));
    }
    eprintln!("{check}: passed ({first:?})");

    // nfr9_a_write_burst_grows_the_file_system: the template's 8 GiB less what the boot wrote
    // leaves under 4 GiB free after 4 GiB of writes.
    let check = "nfr9_a_write_burst_grows_the_file_system";
    let before = growths(adb);
    run(
        &booted,
        check,
        &format!("dd if=/dev/zero of={SCRATCH}/burst bs=4194304 count=1024 2>&1"),
    );
    if !wait_for_growth(adb, before) {
        booted.fail(format!(
            "{check}: 4 GiB of writes on the 8 GiB /data did not grow it: the kernel never said \
             \"{GREW}\""
        ));
    }
    run(&booted, check, &format!("rm {SCRATCH}/burst && sync"));
    eprintln!("{check}: passed");

    // nfr9_running_out_of_inodes_grows_the_file_system: empty files take inodes and no blocks,
    // so only the inodes can call for this growth. Batches, until the kernel grew /data;
    // the file system has fewer inodes than the bound.
    let check = "nfr9_running_out_of_inodes_grows_the_file_system";
    let before = growths(adb);
    let mut batch = 0;
    while growths(adb) == before {
        if batch == 60 {
            booted.fail(format!(
                "{check}: 3 000 000 empty files did not grow /data: the kernel never said \"{GREW}\""
            ));
        }
        run(
            &booted,
            check,
            &format!(
                "mkdir {SCRATCH}/i{batch} && cd {SCRATCH}/i{batch} && i=0 && \
                 while [ $i -lt 50000 ]; do : > $i || exit 1; i=$((i+1)); done"
            ),
        );
        batch += 1;
    }
    run(&booted, check, &format!("rm -rf {SCRATCH}/i* && sync"));
    eprintln!("{check}: passed after {batch} batches of 50 000 files");

    // nfr9_fallocate_beyond_the_file_system_grows_it: almost all the room, more than the file
    // system has free after the two growths above.
    let check = "nfr9_fallocate_beyond_the_file_system_grows_it";
    let now = read_statfs(&booted, check);
    let before = growths(adb);
    // The margin is what Android may write meanwhile. It is less than the metadata of the
    // groups a growth adds (256 MiB for 8 GiB), which must not come off what was shown free.
    let wanted = now.available - 64 * MIB;
    match fallocate(adb, &format!("{SCRATCH}/big"), wanted, false) {
        Ok((true, _)) => {}
        Ok((false, output)) => booted.fail(format!(
            "{check}: fallocate of {wanted} bytes, within the {} available, failed: {output}",
            now.available
        )),
        Err(why) => booted.fail(format!("{check}: {why}")),
    }
    if growths(adb) == before {
        booted.fail(format!(
            "{check}: fallocate of {wanted} bytes did not grow /data: the kernel never said \"{GREW}\""
        ));
    }
    eprintln!("{check}: passed ({wanted} bytes)");

    // nfr9_growth_keeps_the_reserved_blocks
    let check = "nfr9_growth_keeps_the_reserved_blocks";
    let grown = read_statfs(&booted, check);
    if grown.reserved() != reserved {
        booted.fail(format!(
            "{check}: /data reserved {reserved} bytes before it grew and {} after: {grown:?}",
            grown.reserved()
        ));
    }
    eprintln!("{check}: passed ({reserved} bytes)");

    // nfr9_writes_stop_at_the_host_room
    let check = "nfr9_writes_stop_at_the_host_room";
    // Room enough for the writes below to be more than a burst.
    run(
        &booted,
        check,
        &format!("truncate -s {} {SCRATCH}/big && sync", wanted - 512 * MIB),
    );
    let left = read_statfs(&booted, check);
    for (who, bytes, root) in [
        // Within the reserved blocks, which are not the shell's to take.
        ("the shell", left.available + RESERVED / 2, false),
        ("root", left.free + 256 * MIB, true),
    ] {
        let file = format!("{SCRATCH}/past-{who}").replace(' ', "-");
        match fallocate(adb, &file, bytes, root) {
            Ok((false, output)) if no_space(&output) => {}
            Ok((_, output)) => booted.fail(format!(
                "{check}: fallocate of {bytes} bytes as {who}, past the room, did not end with \
                 no space left: {output}"
            )),
            Err(why) => booted.fail(format!("{check}: {why}")),
        }
        // What it took before it was refused, so the room is there for the next.
        run(&booted, check, &format!("rm -f {file} && sync"));
    }
    // Writes, through the page cache, until the room is full: they must end with no space,
    // and the kernel must not lose any of them on the way.
    let written = adb
        .shell(&format!(
            "dd if=/dev/zero of={SCRATCH}/fill bs=1048576 2>&1; sync; echo synced"
        ))
        .unwrap_or_else(|why| booted.fail(format!("{check}: {why}")));
    if !no_space(&written) || !written.contains("synced") {
        booted.fail(format!(
            "{check}: writing until the room is full did not end with no space left: {written}"
        ));
    }
    let full = read_statfs(&booted, check);
    if full.available > 64 * MIB {
        booted.fail(format!(
            "{check}: the writes stopped with {} bytes still shown available: {full:?}",
            full.available
        ));
    }
    let problems = faults(&kernel_log(adb));
    if !problems.is_empty() {
        booted.fail(format!(
            "{check}: the kernel logged errors while /data filled:\n{}",
            problems.join("\n")
        ));
    }
    run(&booted, check, &format!("rm -rf {SCRATCH} && sync"));
    eprintln!("{check}: passed");
    let _ = std::fs::write(booted.dir.join("kernel.log"), kernel_log(adb));
}

#[test]
fn nfr9_statfs_without_host_values_is_upstream() {
    let deadline = Instant::now() + UPSTREAM_BUDGET;
    let _watchdog = Watchdog::start("the upstream /data check", UPSTREAM_BUDGET + OVERRUN);
    let Some(booted) = boot("upstream", None, false, deadline) else {
        return;
    };
    let adb = &booted.adb;
    let check = "nfr9_statfs_without_host_values_is_upstream";
    let log = kernel_log(adb);
    for said in [LAID, HANDED, GREW] {
        if log.contains(said) {
            booted.fail(format!(
                "{check}: without the host's numbers the guest still said \"{said}\""
            ));
        }
    }
    let shown = read_statfs(&booted, check);
    // fs_mgr formats the whole partition: its size, less the file system's own metadata.
    let disk = booted
        .disk
        .userdata_bytes()
        .unwrap_or_else(|why| booted.fail(format!("{check}: {why}")));
    if shown.total > disk || shown.total + 4 * GIB < disk {
        booted.fail(format!(
            "{check}: statfs shows {} bytes as /data's size, not its {disk} byte partition's: {shown:?}",
            shown.total
        ));
    }
    if shown.free >= shown.total || shown.reserved() < RESERVED {
        booted.fail(format!(
            "{check}: statfs does not show the file system's own free space: {shown:?}"
        ));
    }
    let _ = std::fs::write(booted.dir.join("kernel.log"), log);
    eprintln!("{check}: passed ({shown:?})");
}

#[test]
fn nfr9_the_check_reads_statfs_and_the_kernels_faults() {
    let shown = Statfs::parse("4096 1000 300 200\n").unwrap();
    assert_eq!(
        shown,
        Statfs {
            total: 4_096_000,
            free: 1_228_800,
            available: 819_200
        }
    );
    assert_eq!(shown.reserved(), 409_600);
    assert!(Statfs::parse("4096 1000 300").is_err());
    assert!(Statfs::parse("stat: /data: Permission denied").is_err());
    let log = "\
[  10.1] EXT4-fs (dm-5): grew on demand from 2097152 to 4194304 blocks
[  11.2] EXT4-fs error (device dm-5): ext4_mb_generate_buddy:1218: group 3
[  12.3] blk_update_request: I/O error, dev vdc, sector 8
";
    assert_eq!(log.matches(GREW).count(), 1);
    assert_eq!(faults(log).len(), 2);
    assert!(faults("[  10.1] EXT4-fs (dm-5): mounted filesystem").is_empty());
    assert!(no_space("fallocate: big: No space left on device"));
}
