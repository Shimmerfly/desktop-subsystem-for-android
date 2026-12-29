//! The memory of a user's Android by what it is, as the settings apps' Memory page, `dsa memory`
//! and the service's log show it.

use dsa_host_core::memory::breakdown::{
    breakdown, json, report, title, AppName, Measured, Shared, DESCRIPTIONS,
};
use dsa_host_core::memory::{snapshot_from_wire, snapshot_to_wire};
use dsa_host_core::memory::{HostProcessMemory, HostRole, MemorySnapshot};
use dsa_protocol::host_api::types::{
    AppPresence, GuestProcess, KernelMemory, KernelMemoryUse, MemoryBreakdown, MemoryPart,
    MemoryRow,
};

const MIB: u64 = 1024;

fn process(role: HostRole, pid: u32, alone_mib: u64) -> HostProcessMemory {
    HostProcessMemory {
        role,
        pid,
        // What it shares is in its working set too, and in every other process's.
        working_set_kb: (alone_mib + 100) * MIB,
        private_kb: alone_mib * 2 * MIB,
        private_working_set_kb: Some(alone_mib * MIB),
        elsewhere: None,
    }
}

fn guest(pid: u32, uid: u32, oom_score_adj: i32, name: &str) -> GuestProcess {
    GuestProcess {
        pid,
        guest_pid: pid + 1000,
        uid,
        name: name.into(),
        oom_score_adj,
    }
}

fn kernel(processes: Vec<GuestProcess>) -> KernelMemory {
    KernelMemory {
        in_use_kb: Some(100 * MIB),
        used_for: None,
        files_in_place_kb: 0,
        processes,
    }
}

fn apps() -> Vec<AppName> {
    [
        ("com.example.music", "Music"),
        ("com.android.settings", "Settings"),
    ]
    .map(|(package, label)| AppName {
        package: package.into(),
        label: label.into(),
    })
    .into()
}

fn rows(memory: &MemoryBreakdown, part: MemoryPart) -> &[MemoryRow] {
    (memory.parts.iter().find(|has| has.part() == part)).map_or(&[], |has| &has.rows)
}

fn of(guests: Vec<GuestProcess>) -> MemoryBreakdown {
    let processes = (guests.iter())
        .map(|guest| process(HostRole::GuestProcess, guest.pid, 10))
        .collect();
    let measured = Measured {
        processes,
        kernel: Some(kernel(guests)),
        shared: None,
    };
    breakdown(&measured, &apps())
}

#[test]
fn nfr1_two_processes_that_map_the_same_pages_add_them_once() {
    // Each has 10 MiB alone and shows the same 100 MiB of the kernel's memory.
    let memory = of(vec![
        guest(1, 1000, -900, "system_server"),
        guest(2, 1000, -1000, "surfaceflinger"),
    ]);
    assert_eq!(memory.private_kb, 20 * MIB);
    assert_eq!(memory.shared_kb, Some(100 * MIB));
    assert_eq!(memory.total_kb, 120 * MIB);
    // Where the host itself counts what they share, its number is taken, once as well.
    let measured = Measured {
        processes: vec![
            process(HostRole::GuestProcess, 1, 10),
            process(HostRole::GuestProcess, 2, 10),
        ],
        kernel: Some(KernelMemory {
            in_use_kb: None,
            files_in_place_kb: 7,
            ..kernel(Vec::new())
        }),
        shared: Some(Shared {
            kb: Some(60 * MIB),
            files_kb: 5 * MIB,
        }),
    };
    let memory = breakdown(&measured, &[]);
    // The pages of files that the processes hold are memory in use too.
    assert_eq!(memory.total_kb, (80 + 5) * MIB);
    assert_eq!(memory.shared_kb, Some((60 + 5) * MIB));
    assert_eq!(memory.files_kb, 5 * MIB);
}

#[test]
fn nfr1_files_nobody_could_count_are_not_shown_as_a_number() {
    // The kernel's process says nothing of what is shared when a process did not say what it holds.
    let measured = Measured {
        processes: vec![process(HostRole::GuestProcess, 1, 10)],
        kernel: Some(KernelMemory {
            in_use_kb: None,
            files_in_place_kb: 0,
            ..kernel(vec![guest(1, 1000, -900, "system_server")])
        }),
        shared: None,
    };
    let memory = breakdown(&measured, &[]);
    assert_eq!((memory.shared_kb, memory.files_kb), (None, 0));
    assert_eq!(memory.total_kb, 10 * MIB);
    assert!(report(&memory).contains("what processes share could not be counted"));
    // A host that counts the files alone has the rest from the kernel's process.
    let measured = Measured {
        processes: Vec::new(),
        kernel: Some(kernel(Vec::new())),
        shared: Some(Shared {
            kb: None,
            files_kb: 30 * MIB,
        }),
    };
    let memory = breakdown(&measured, &[]);
    assert_eq!(memory.shared_kb, Some((100 + 30) * MIB));
    assert_eq!(memory.total_kb, (100 + 30) * MIB);
}

#[test]
fn nfr1_the_parts_add_up_to_the_total_and_are_sorted_by_size() {
    let guests = vec![
        guest(1, 1000, -900, "system_server"),
        guest(2, 10_123, 0, "com.example.music"),
        guest(3, 0, -1000, "/vendor/bin/hw/some-daemon"),
    ];
    let measured = Measured {
        processes: vec![
            process(HostRole::Kernel, 9, 38),
            process(HostRole::GuestProcess, 1, 60),
            process(HostRole::GuestProcess, 2, 25),
            process(HostRole::GuestProcess, 3, 90),
            process(HostRole::WindowManager, 20, 12),
            process(HostRole::Renderer, 21, 40),
            process(HostRole::AppWindow, 22, 5),
            process(HostRole::AppWindow, 23, 5),
            process(HostRole::Settings, 24, 300),
            process(HostRole::Service, 25, 6),
        ],
        kernel: Some(KernelMemory {
            in_use_kb: Some(500 * MIB),
            used_for: Some(KernelMemoryUse {
                shared_memory_kb: 100 * MIB,
                files_kb: 150 * MIB,
                names_kb: 20 * MIB,
                records_kb: 30 * MIB,
                page_tables_kb: 10 * MIB,
                stacks_kb: 5 * MIB,
                per_processor_kb: 2 * MIB,
                lent_kb: 40 * MIB,
                free_kb: 25 * MIB,
            }),
            files_in_place_kb: 70 * MIB,
            processes: guests,
        }),
        shared: None,
    };
    let memory = breakdown(&measured, &apps());
    // The settings app is what looking at the page costs, and is not in it.
    assert_eq!(
        memory.private_kb,
        (38 + 60 + 25 + 90 + 12 + 40 + 10 + 6) * MIB
    );
    assert_eq!(memory.total_kb, memory.private_kb + (500 + 70) * MIB);
    let files = (rows(&memory, MemoryPart::System).iter())
        .find(|row| row.about == "file_pages")
        .map(|row| row.size_kb);
    assert_eq!(files, Some(70 * MIB), "a row says what the files take");
    assert_eq!((memory.free_kb, memory.files_kb), (25 * MIB, 70 * MIB));
    let parts: u64 = memory.parts.iter().map(|part| part.size_kb).sum();
    assert_eq!(parts, memory.total_kb);
    for part in &memory.parts {
        let sum: u64 = part.rows.iter().map(|row| row.size_kb).sum();
        assert_eq!(part.size_kb, sum, "{:?}", part.part());
        assert!(part.rows.is_sorted_by(|a, b| a.size_kb >= b.size_kb));
        // No row is only a number.
        assert!(part.rows.iter().all(|row| !title(row).is_empty()));
    }
    let of_kernel = |about: &str| {
        (rows(&memory, MemoryPart::Kernel).iter())
            .find(|row| row.about == about)
            .map(|row| row.size_kb / MIB)
    };
    assert_eq!(of_kernel("kernel"), Some(38));
    assert_eq!(of_kernel("held_free"), Some(25));
    assert_eq!(
        of_kernel("kernel_records"),
        Some(32),
        "with what each processor has"
    );
    // What no counter names is said to be that.
    assert_eq!(of_kernel("kernel_rest"), Some(500 - 382));
}

#[test]
fn nfr1_a_counter_that_ran_ahead_never_makes_the_kernel_more_than_it_is() {
    let measured = Measured {
        kernel: Some(KernelMemory {
            used_for: Some(KernelMemoryUse {
                files_kb: 400 * MIB,
                free_kb: 30 * MIB,
                ..KernelMemoryUse::default()
            }),
            ..kernel(Vec::new())
        }),
        ..Measured::default()
    };
    let memory = breakdown(&measured, &[]);
    assert_eq!(memory.total_kb, 100 * MIB);
    let parts: u64 = memory.parts.iter().map(|part| part.size_kb).sum();
    assert_eq!(parts, 100 * MIB);
}

#[test]
fn nfr1_the_processes_of_an_app_are_one_row_with_its_name() {
    let memory = of(vec![
        guest(1, 10_123, 900, "com.example.music:playback"),
        guest(2, 10_123, 0, "com.example.music"),
        // One that gave itself a name of its own runs as the same app.
        guest(3, 10_123, 900, "helper"),
        guest(4, 1000, 250, "com.android.settings"),
        guest(5, 10_200, 950, "org.unlisted.app"),
    ]);
    let rows = rows(&memory, MemoryPart::Apps);
    let music = rows.iter().find(|row| row.name == "Music").unwrap();
    assert_eq!(music.package_name, "com.example.music");
    assert_eq!(music.pids, [1, 2, 3]);
    assert_eq!(music.size_kb, 30 * MIB);
    // Its process that is needed most says how it is in use.
    assert_eq!(music.presence(), AppPresence::Front);
    let settings = rows.iter().find(|row| row.name == "Settings").unwrap();
    assert_eq!(settings.presence(), AppPresence::Background);
    // An app no launcher lists has its package for a name.
    let unlisted = rows
        .iter()
        .find(|row| row.name == "org.unlisted.app")
        .unwrap();
    assert_eq!(unlisted.presence(), AppPresence::Cached);
    assert_eq!(rows.len(), 3);
}

#[test]
fn fr43_microg_is_not_called_google_play_services() {
    let guests = || {
        vec![
            guest(1, 10_110, 200, "com.google.android.gms"),
            guest(2, 10_110, 200, "com.google.android.gms:persistent"),
        ]
    };
    let google = of(guests());
    assert_eq!(rows(&google, MemoryPart::Apps)[0].about, "google_play");
    let measured = Measured {
        processes: guests()
            .iter()
            .map(|guest| process(HostRole::GuestProcess, guest.pid, 10))
            .collect(),
        kernel: Some(kernel(guests())),
        shared: None,
    };
    let named = [AppName {
        package: "com.google.android.gms".into(),
        label: "microG Settings".into(),
    }];
    let microg = breakdown(&measured, &named);
    let row = &rows(&microg, MemoryPart::Apps)[0];
    assert_eq!(
        (row.about.as_str(), row.name.as_str()),
        ("", "microG Settings")
    );
    assert_eq!(row.pids, [1, 2]);
}

#[test]
fn nfr1_a_process_nobody_described_shows_its_name_in_android() {
    let memory = of(vec![
        guest(1, 0, -1000, "/system/bin/odd-daemon"),
        guest(2, 1000, -900, "system_server"),
        guest(3, 1000, 0, ""),
    ]);
    let system = rows(&memory, MemoryPart::System);
    let odd = system.iter().find(|row| row.pids == [1]).unwrap();
    assert_eq!((odd.about.as_str(), title(odd)), ("", "odd-daemon"));
    let server = system.iter().find(|row| row.pids == [2]).unwrap();
    assert_eq!(title(server), "Android system");
    // One the kernel has no name for yet, and one it did not say at all, are said to be that.
    let measured = Measured {
        processes: vec![process(HostRole::GuestProcess, 8, 10)],
        kernel: None,
        shared: None,
    };
    let early = breakdown(&measured, &[]);
    for (memory, pid) in [(&memory, 3), (&early, 8)] {
        let system = rows(memory, MemoryPart::System);
        let row = system.iter().find(|row| row.pids == [pid]).unwrap();
        assert_eq!(row.about, "unnamed");
    }
    assert_eq!(early.shared_kb, None, "nobody counted what they share");
}

#[test]
fn nfr1_dsa_memory_and_the_settings_apps_name_the_same_things() {
    let memory = of(vec![
        guest(1, 1000, -900, "system_server"),
        guest(2, 10_123, 0, "com.example.music"),
    ]);
    let (json, report) = (json(&memory), report(&memory));
    let mut shown = 0;
    for part in json["parts"].as_array().unwrap() {
        for row in part["rows"].as_array().unwrap() {
            assert!(report.contains(row["title"].as_str().unwrap()), "{report}");
            assert!(report.contains(row["text"].as_str().unwrap()), "{report}");
            shown += 1;
        }
    }
    assert_eq!(shown, 3, "the app, Android's system and what they share");
    assert_eq!(json["total_kb"], memory.total_kb);
    // Every description is there once and says something.
    for (at, one) in DESCRIPTIONS.iter().enumerate() {
        assert!(
            !one.title.is_empty() && !one.text.is_empty(),
            "{}",
            one.about
        );
        assert!(DESCRIPTIONS[..at]
            .iter()
            .all(|other| other.about != one.about));
    }
    // It crosses the local API unchanged.
    let snapshot = MemorySnapshot {
        breakdown: memory,
        ..MemorySnapshot::default()
    };
    assert_eq!(snapshot_from_wire(snapshot_to_wire(&snapshot)), snapshot);
}
