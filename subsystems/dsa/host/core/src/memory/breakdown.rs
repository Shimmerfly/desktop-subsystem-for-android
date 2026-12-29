//! The memory of a user's Android by what it is: apps by their names, Android's own services,
//! its kernel by what the kernel uses its memory for, and DSA's programs on the host.
//!
//! The total is what each process has alone and, each page once, what processes share and the pages
//! of files they hold. The host says the first of each process: on Windows its private working
//! set, the column Task Manager shows. The second is the kernel's memory. Its process makes it as
//! memory the host shares between processes, so it is in no process's private memory, also where
//! the kernel alone uses it, and the kernel's process says how much of it takes room of the host's
//! ([`KernelMemory`]). Where the host says itself which process shows which memory
//! (macOS), it counts what they share instead ([`Shared`]).
//!
//! What the kernel does not use of its memory and has not given back is a row of its own
//! ("held_free"), as far as it is in the host's memory. The total is too high on Linux by what the
//! host moved from the RAM to its swap, and too low by memory that only programs of the host share
//! with each other and by the graphics driver's own. What Windows took out of a process's working set
//! is in no number, of what is shared as of what a process has alone.
//!
//! The third (`files_kb`) is the pages of Android's files on the host's disks that its processes
//! hold. They are the host's cache of those files, which it can drop without writing them, but a
//! page that a process holds is in use to the host like any other, so the total has it. What the
//! host's cache keeps of them that no process holds is free to the host, and is in no number. They
//! are part of what is shared: with that cache, and mostly with other processes. When a process
//! does not say which it holds, what is shared is not counted, and that is said.
//!
//! In no number is the code of DSA's own programs, of their libraries and of the host's, which
//! every process that runs them shares with the host's cache of those files. On Linux the code of
//! the guest's processes' own program, a few MiB, is among the files.

use std::collections::BTreeMap;

use dsa_protocol::host_api::types;
pub use types::KernelMemory;
use types::{AppPresence, MemoryBreakdown, MemoryPart, MemoryPartUse, MemoryRow};

use super::{mib, HostProcessMemory, HostRole};

/// What the platform measured of a user's Android on the host at one moment.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Measured {
    pub processes: Vec<HostProcessMemory>,
    /// What Android's kernel said of its memory and of who runs in which process. `None` when
    /// it could not be asked: it does not run, or is starting.
    pub kernel: Option<KernelMemory>,
    /// What the host itself counted of what the processes share. `None` where the kernel says.
    pub shared: Option<Shared>,
}

/// What processes share, each page once, in KiB, as the host says it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Shared {
    /// Memory. `None` where the guest's kernel's process says it.
    pub kb: Option<u64>,
    /// Clean pages of files, which are in no process's private memory.
    pub files_kb: u64,
}

/// An installed app: its package and its own name.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct AppName {
    pub package: String,
    pub label: String,
}

/// A thing on the Memory page that has a description: the word the settings apps know it by,
/// what `dsa memory` calls it, and what it is.
pub struct Description {
    pub about: &'static str,
    pub title: &'static str,
    pub text: &'static str,
}

macro_rules! descriptions {
    ($($about:literal, $title:literal, $text:literal;)*) => {
        &[$(Description { about: $about, title: $title, text: $text }),*]
    };
}

/// Every description, the settings apps' texts by the same words.
pub const DESCRIPTIONS: &[Description] = descriptions! {
    "kernel", "Android's kernel", "Runs Android's programs and decides what each may reach";
    "shared_memory", "Memory programs share", "Pictures and data that Android's programs hand to each other without copying";
    "file_pages", "Contents of files", "Parts of Android's files kept so they open at once";
    "file_names", "File names", "Names of files and folders the kernel remembers, given back when room is needed";
    "kernel_records", "The kernel's records", "What it notes about programs, connections and open files";
    "page_tables", "Memory maps", "Where the memory of each program is";
    "thread_stacks", "Kernel stacks", "What the kernel needs for each thread while it works for it";
    "lent", "Lent to the graphics renderer", "Pictures and commands that Android and DSA's own programs both use";
    "held_free", "Held, not in use", "Free pieces that are too small to give back to this computer";
    "kernel_rest", "Everything else in the kernel", "Its code and what no counter names";
    "kernel_all", "Memory Android's programs and its kernel share", "The kernel has not said yet what it is used for";
    "system_server", "Android system", "Keeps apps, windows, notifications and permissions working";
    "surfaceflinger", "Screen composer", "Puts together what each window shows";
    "zygote", "App starter", "Starts every app from a prepared copy, so it opens fast";
    "media", "Sound, video and camera", "Plays and records for the apps";
    "network", "Network", "Connects the apps to the network, Wi-Fi and Bluetooth";
    "hardware", "Hardware services", "Lets Android use this computer's screen, sensors, sound and other devices";
    "storage", "Storage", "Looks after files, app installs and shared folders";
    "security", "Keys and locks", "Keeps the apps' keys and checks the screen lock";
    "logging", "Logs", "Notes what happens, to find faults";
    "base", "Basic services", "Starts Android's services and lets them find each other";
    "providers", "Contacts, calendar and downloads", "Data that several apps use";
    "web", "Web content", "Shows web pages inside apps";
    "dsa_agent", "DSA in Android", "Connects Android with this computer: windows, clipboard and files";
    "google_play", "Google Play services", "What Google apps need: accounts, messages and updates";
    "unnamed", "Processes without a name yet", "They have just started, or Android's kernel has not said what they are";
    "window_manager", "Window manager", "Shows each Android app as a window of this computer";
    "renderer", "Graphics renderer", "Draws the apps' pictures on the graphics card";
    "app_windows", "App windows", "A program for each open app window";
    "service", "DSA service", "Starts and stops Android for every user of this computer and answers the settings app";
};

/// The description a row's `about` names. `None` for a word this build does not know.
pub fn description(about: &str) -> Option<&'static Description> {
    DESCRIPTIONS.iter().find(|one| one.about == about)
}

const GOOGLE_PLAY: &str = "com.google.android.gms";

/// How a program of Android's is known: by all of its name, or by how the name begins.
enum Named {
    Is(&'static str),
    Begins(&'static str),
}

/// Which description each program of Android's own has, the first that fits. One that is not
/// here shows its own name.
const SYSTEM: &[(&str, &[Named])] = {
    use Named::{Begins, Is};
    &[
        ("system_server", &[Is("system_server")]),
        ("surfaceflinger", &[Is("surfaceflinger")]),
        (
            "web",
            &[
                Is("webview_zygote"),
                Begins("com.google.android.webview"),
                Begins("com.android.webview"),
            ],
        ),
        (
            "zygote",
            &[Begins("zygote"), Begins("usap"), Begins("app_process")],
        ),
        (
            "media",
            &[
                Is("audioserver"),
                Is("cameraserver"),
                Is("mediaserver"),
                Is("drmserver"),
                Is("mediadrmserver"),
                Is("mediaextractor"),
                Is("mediametrics"),
                Begins("media."),
            ],
        ),
        (
            "network",
            &[
                Is("netd"),
                Is("mdnsd"),
                Is("wificond"),
                Is("wpa_supplicant"),
                Is("hostapd"),
                Begins("com.android.networkstack"),
                Begins("com.google.android.networkstack"),
                Begins("com.android.wifi"),
                Begins("com.android.bluetooth"),
                Begins("com.google.android.bluetooth"),
            ],
        ),
        (
            "dsa_agent",
            &[Begins("io.github.thisisthepy.dsa."), Is("dsa-channeld")],
        ),
        (
            "security",
            &[
                Is("keystore2"),
                Is("credstore"),
                Is("gatekeeperd"),
                Is("dsa-keymint"),
                Is("dsa-fingerprint"),
                Begins("android.hardware.security"),
                Begins("android.hardware.gatekeeper"),
                Begins("android.system.keystore"),
            ],
        ),
        (
            "hardware",
            &[
                Begins("dsa-"),
                Begins("android.hardware."),
                Begins("vendor."),
                Begins("android.hidl."),
                Is("gpuservice"),
            ],
        ),
        (
            "storage",
            &[
                Is("vold"),
                Is("installd"),
                Is("storaged"),
                Is("apexd"),
                Is("artd"),
                Is("gsid"),
                Begins("com.android.providers.media"),
                Begins("com.google.android.providers.media"),
                Begins("com.android.externalstorage"),
            ],
        ),
        (
            "logging",
            &[
                Is("logd"),
                Is("statsd"),
                Is("traced"),
                Is("traced_probes"),
                Is("tombstoned"),
                Is("incidentd"),
                Begins("crash_dump"),
            ],
        ),
        (
            "base",
            &[
                Is("init"),
                Is("ueventd"),
                Is("servicemanager"),
                Is("hwservicemanager"),
                Is("vndservicemanager"),
                Is("system_suspend"),
                Is("lmkd"),
            ],
        ),
        (
            "providers",
            &[
                Is("android.process.acore"),
                Is("android.process.media"),
                Begins("com.android.providers."),
            ],
        ),
    ]
};

fn system_about(name: &str) -> Option<&'static str> {
    let fits = |named: &Named| match named {
        Named::Is(is) => name == *is,
        Named::Begins(begins) => name.starts_with(begins),
    };
    (SYSTEM.iter())
        .find(|(_, names)| names.iter().any(fits))
        .map(|(about, _)| *about)
}

/// What a row is of, so that all its processes come together.
#[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
enum Of {
    App(String),
    System(&'static str),
    Undescribed(String),
}

/// A process's name without the folders of its program.
fn short(name: &str) -> &str {
    match name.starts_with('/') {
        true => name.rsplit('/').next().unwrap_or(name),
        false => name,
    }
}

/// The package a process's name begins with: Android names an app's further processes
/// `<package>:<name>`.
fn package_of(name: &str) -> &str {
    name.split(':').next().unwrap_or(name)
}

/// The number of the user an app runs as, apart from which person's Android it is. Every app
/// has its own from 10000 on; one for a single process of an app is from 90000 on.
fn is_apps_user(uid: u32) -> bool {
    matches!(uid % 100_000, 10_000..=19_999 | 90_000..=99_999)
}

struct Grouping<'a> {
    labels: BTreeMap<&'a str, &'a str>,
    /// The installed app of each user that one of its processes is named after.
    of_user: BTreeMap<u32, &'a str>,
}

impl<'a> Grouping<'a> {
    fn new(processes: &'a [types::GuestProcess], apps: &'a [AppName]) -> Self {
        let labels: BTreeMap<&str, &str> = (apps.iter())
            .map(|app| (app.package.as_str(), app.label.as_str()))
            .collect();
        let of_user = (processes.iter())
            .filter(|process| is_apps_user(process.uid))
            .filter_map(|process| {
                let package = package_of(&process.name);
                let known = labels.contains_key(package) || package == GOOGLE_PLAY;
                known.then_some((process.uid, package))
            })
            .collect();
        Self { labels, of_user }
    }

    fn of(&self, process: &types::GuestProcess) -> Of {
        let name = short(&process.name);
        if name.is_empty() {
            return Of::System("unnamed");
        }
        let package = package_of(name);
        if package == GOOGLE_PLAY {
            return Of::App(package.into());
        }
        // A process an app's starter has just made still has the starter's name.
        let described = system_about(name);
        if self.labels.contains_key(package) {
            return Of::App(package.into());
        }
        if let Some(about) = described {
            return Of::System(about);
        }
        if !is_apps_user(process.uid) {
            return Of::Undescribed(name.into());
        }
        if let Some(&app) = self.of_user.get(&process.uid) {
            return Of::App(app.into());
        }
        let androids = ["android.", "com.android.", "com.google.android."];
        match androids.iter().any(|own| package.starts_with(own)) {
            true => Of::Undescribed(package.into()),
            // An app no launcher lists.
            false => Of::App(package.into()),
        }
    }

    /// Whether microG is what has Google Play services' package here: its launcher icon has its
    /// name, and Google's services have no icon.
    fn has_microg(&self) -> bool {
        (self.labels.get(GOOGLE_PLAY)).is_some_and(|label| label.starts_with("microG"))
    }

    fn row(&self, of: &Of) -> MemoryRow {
        match of {
            Of::App(package) if package == GOOGLE_PLAY && !self.has_microg() => MemoryRow {
                about: "google_play".into(),
                package_name: package.clone(),
                ..MemoryRow::default()
            },
            Of::App(package) => MemoryRow {
                name: (self.labels.get(package.as_str()))
                    .filter(|label| !label.is_empty())
                    .map_or_else(|| package.clone(), |label| (*label).to_owned()),
                package_name: package.clone(),
                ..MemoryRow::default()
            },
            Of::System(about) => described(about),
            Of::Undescribed(name) => MemoryRow {
                name: name.clone(),
                ..MemoryRow::default()
            },
        }
    }
}

fn described(about: &str) -> MemoryRow {
    MemoryRow {
        about: about.into(),
        ..MemoryRow::default()
    }
}

/// How an app is in use, by how readily the kernel ends the process of it that is needed most
/// (`oom_score_adj`): below 200 the user sees it, from 900 on it is only kept.
fn presence(adjustment: i32) -> AppPresence {
    match adjustment {
        ..200 => AppPresence::Front,
        200..900 => AppPresence::Background,
        900.. => AppPresence::Cached,
    }
}

fn add(row: &mut MemoryRow, pid: u32, kb: u64) {
    row.pids.push(pid);
    row.size_kb += kb;
}

/// The rows of the kernel's memory that takes `in_use_kb` of the host's, by what the kernel says
/// it is for. They are never more than it together: a counter that ran ahead of the rest is cut.
fn kernel_rows(in_use_kb: u64, used_for: Option<&types::KernelMemoryUse>) -> Vec<MemoryRow> {
    let mut left = in_use_kb;
    let mut rows = Vec::new();
    let mut take = |about: &str, kb: u64| {
        let kb = kb.min(left);
        left -= kb;
        if kb > 0 {
            rows.push(MemoryRow {
                size_kb: kb,
                ..described(about)
            });
        }
    };
    match used_for {
        None => take("kernel_all", in_use_kb),
        Some(has) => {
            take("held_free", has.free_kb);
            take("lent", has.lent_kb);
            take("shared_memory", has.shared_memory_kb);
            take("file_pages", has.files_kb);
            take("file_names", has.names_kb);
            take("kernel_records", has.records_kb + has.per_processor_kb);
            take("page_tables", has.page_tables_kb);
            take("thread_stacks", has.stacks_kb);
            take("kernel_rest", in_use_kb);
        }
    }
    rows
}

/// What `measured` is made of, with the names of `apps`, the installed ones. The settings app is
/// left out: the page tells what DSA holds, not what looking at it costs.
pub fn breakdown(measured: &Measured, apps: &[AppName]) -> MemoryBreakdown {
    let none = Vec::new();
    let kernel = measured.kernel.as_ref();
    let guests = kernel.map_or(&none, |kernel| &kernel.processes);
    let by_pid: BTreeMap<u32, &types::GuestProcess> =
        guests.iter().map(|guest| (guest.pid, guest)).collect();
    let grouping = Grouping::new(guests, apps);

    let mut android = BTreeMap::<Of, (MemoryRow, i32)>::new();
    let mut programs = BTreeMap::<&str, MemoryRow>::new();
    let mut of_kernel = described("kernel");
    let mut private_kb = 0;
    for process in &measured.processes {
        if !process.role.on_memory_page() {
            continue;
        }
        let kb = process.alone_kb();
        private_kb += kb;
        let program = match process.role {
            HostRole::Kernel => {
                add(&mut of_kernel, process.pid, kb);
                continue;
            }
            HostRole::GuestProcess => {
                let guest = by_pid.get(&process.pid);
                let of = guest.map_or(Of::System("unnamed"), |guest| grouping.of(guest));
                let row = grouping.row(&of);
                let (row, needed) = android.entry(of).or_insert((row, i32::MAX));
                add(row, process.pid, kb);
                *needed = (*needed).min(guest.map_or(i32::MAX, |guest| guest.oom_score_adj));
                continue;
            }
            HostRole::WindowManager => "window_manager",
            HostRole::Renderer => "renderer",
            HostRole::AppWindow | HostRole::AppGroup => "app_windows",
            HostRole::Service => "service",
            HostRole::Settings => continue,
        };
        let row = programs
            .entry(program)
            .or_insert_with(|| described(program));
        add(row, process.pid, kb);
    }

    let mut of_apps = Vec::new();
    let mut of_system = Vec::new();
    for (of, (mut row, needed)) in android {
        match of {
            Of::App(_) => {
                row.presence = presence(needed).into();
                of_apps.push(row);
            }
            _ => of_system.push(row),
        }
    }
    let kernel_kb = (measured.shared.and_then(|shared| shared.kb))
        .or_else(|| kernel.and_then(|kernel| kernel.in_use_kb));
    let used_for = kernel.and_then(|kernel| kernel.used_for.as_ref());
    let mut kernels = kernel_rows(kernel_kb.unwrap_or(0), used_for);
    let free_kb = (kernels.iter())
        .find(|row| row.about == "held_free")
        .map_or(0, |row| row.size_kb);
    if !of_kernel.pids.is_empty() {
        kernels.push(of_kernel);
    }
    // Without the kernel's part of it, what is shared is not counted.
    let files_kb = kernel_kb.map_or(0, |_| match measured.shared {
        Some(shared) => shared.files_kb,
        None => kernel.map_or(0, |kernel| kernel.files_in_place_kb),
    });
    let shared_kb = kernel_kb.map(|kb| kb + files_kb);
    if files_kb > 0 {
        of_system.push(MemoryRow {
            size_kb: files_kb,
            ..described("file_pages")
        });
    }
    let parts = [
        (MemoryPart::Apps, of_apps),
        (MemoryPart::System, of_system),
        (MemoryPart::Kernel, kernels),
        (MemoryPart::Programs, programs.into_values().collect()),
    ];
    MemoryBreakdown {
        total_kb: private_kb + shared_kb.unwrap_or(0),
        private_kb,
        shared_kb,
        files_kb,
        free_kb,
        parts: (parts.into_iter())
            .filter(|(_, rows)| !rows.is_empty())
            .map(|(part, mut rows)| {
                rows.sort_by(|a, b| {
                    b.size_kb
                        .cmp(&a.size_kb)
                        .then_with(|| a.about.cmp(&b.about))
                });
                MemoryPartUse {
                    part: part.into(),
                    size_kb: rows.iter().map(|row| row.size_kb).sum(),
                    rows,
                }
            })
            .collect(),
    }
}

/// The name a row has in English: an app's own, what its description says, or its name in
/// Android.
pub fn title(row: &MemoryRow) -> &str {
    match description(&row.about) {
        Some(description) if row.name.is_empty() => description.title,
        // A word this build does not know is better than nothing.
        None if row.name.is_empty() => &row.about,
        _ => &row.name,
    }
}

/// A part's heading in English.
pub fn part_title(part: MemoryPart) -> &'static str {
    match part {
        MemoryPart::Apps => "Apps",
        MemoryPart::System => "Android's system",
        MemoryPart::Kernel => "Android's kernel",
        MemoryPart::Programs => "DSA's programs on this computer",
        MemoryPart::Unspecified => "Other",
    }
}

fn presence_word(row: &MemoryRow) -> Option<&'static str> {
    match row.presence() {
        AppPresence::Front => Some("in front"),
        AppPresence::Background => Some("in the background"),
        AppPresence::Cached => Some("cached"),
        AppPresence::Unspecified => None,
    }
}

/// What the numbers mean, as every place that shows them says it.
pub const MEANING: &str =
    "Private is what each process has alone. Shared is what several processes \
    use together; a list of processes leaves it out or counts it for each.";

/// The report `dsa memory` prints of `memory`.
pub fn report(memory: &MemoryBreakdown) -> String {
    let mut text = format!("Memory in use: {} MiB\n", mib(memory.total_kb));
    text.push_str(&match memory.shared_kb {
        Some(shared) => format!(
            "  {} MiB private + {} MiB shared\n  {MEANING}\n",
            mib(memory.private_kb),
            mib(shared)
        ),
        None => format!(
            "  {} MiB private; what processes share could not be counted\n",
            mib(memory.private_kb)
        ),
    });
    if memory.parts.is_empty() {
        text.push_str("  no process of this Android is running\n");
    }
    for part in &memory.parts {
        text.push_str(&format!(
            "{}: {} MiB\n",
            part_title(part.part()),
            mib(part.size_kb)
        ));
        for row in &part.rows {
            text.push_str(&format!("  {:>6} MiB  {}", mib(row.size_kb), title(row)));
            let mut about = Vec::new();
            if !row.package_name.is_empty() && row.name != row.package_name {
                about.push(row.package_name.clone());
            }
            about.extend(presence_word(row).map(str::to_owned));
            match row.pids.as_slice() {
                [] => {}
                [pid] => about.push(format!("pid {pid}")),
                pids => about.push(format!("{} processes", pids.len())),
            }
            if !about.is_empty() {
                text.push_str(&format!(" ({})", about.join(", ")));
            }
            if let Some(description) = description(&row.about) {
                text.push_str(&format!(": {}", description.text));
            }
            text.push('\n');
        }
    }
    text
}

/// The numbers for the service's log, each a field of its own.
pub fn log_fields(memory: &MemoryBreakdown) -> String {
    let part = |of: MemoryPart| {
        let size = (memory.parts.iter()).find(|part| part.part() == of);
        mib(size.map_or(0, |part| part.size_kb))
    };
    let shared = match memory.shared_kb {
        Some(kb) => format!(
            "sections in use {} MiB, free inside sections {} MiB",
            mib(kb - memory.files_kb),
            mib(memory.free_kb)
        ),
        None => "sections in use not counted".into(),
    };
    format!(
        "total {} MiB, private {} MiB, {shared}, files {} MiB (apps {}, system {}, kernel {}, \
         programs {})",
        mib(memory.total_kb),
        mib(memory.private_kb),
        mib(memory.files_kb),
        part(MemoryPart::Apps),
        part(MemoryPart::System),
        part(MemoryPart::Kernel),
        part(MemoryPart::Programs)
    )
}

/// `memory` as `dsa memory --json` says it, which the settings apps read. Sizes in KiB. `title`
/// and `text` are English; a settings app has its own for the word in `about`.
pub fn json(memory: &MemoryBreakdown) -> serde_json::Value {
    use serde_json::json;
    let word = |part: MemoryPart| match part {
        MemoryPart::Apps => "apps",
        MemoryPart::System => "system",
        MemoryPart::Kernel => "kernel",
        MemoryPart::Programs => "programs",
        MemoryPart::Unspecified => "",
    };
    let presence = |row: &MemoryRow| match row.presence() {
        AppPresence::Front => "front",
        AppPresence::Background => "background",
        AppPresence::Cached => "cached",
        AppPresence::Unspecified => "",
    };
    json!({
        "total_kb": memory.total_kb,
        "private_kb": memory.private_kb,
        "shared_kb": memory.shared_kb,
        "files_kb": memory.files_kb,
        "free_kb": memory.free_kb,
        "parts": memory.parts.iter().map(|part| json!({
            "part": word(part.part()),
            "size_kb": part.size_kb,
            "rows": part.rows.iter().map(|row| json!({
                "about": row.about,
                "title": title(row),
                "text": description(&row.about).map_or("", |one| one.text),
                "package_name": row.package_name,
                "presence": presence(row),
                "pids": row.pids,
                "size_kb": row.size_kb,
            })).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
    })
}
