//! Each app's own programs, made by the service's maker in a folder of this test's: names of the
//! real window host with a file of resources beside each. The firewall is a fake, so nothing here
//! changes this computer's.
#![cfg(windows)]

use std::collections::BTreeSet;
use std::os::windows::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use dsa_exe_resources::{mui, CAPTION_ICON_ID, RT_ICON, RT_RCDATA, SPLASH_ICON_ID};
use dsa_host_windows::app_programs::ends::file_names;
use dsa_host_windows::app_programs::maker::{stamp, Maker};
use dsa_host_windows::app_programs::{
    app_of, clear, draws, earlier, has_older, is_current, user_folder, window_program, Ends,
    Programs, Rules, Said, DSA,
};

const WINDOW_HOST: &str = env!("CARGO_BIN_EXE_dsa-app-window");
const PROGRAMS: [&str; 3] = ["dsa-app-window.exe", "dsa-process.exe", "dsa-app.exe"];
const CLOCK: &str = "com.example.clock";
const SID: &str = "S-1-5-21-1-2-3-1001";
/// Whoever runs the test may write there; the user it is made for need not exist.
const OPEN: &str = "D:P(A;OICI;FA;;;WD)";

/// The rules that are there, as program and name.
#[derive(Default)]
struct FakeRules {
    made: Mutex<Vec<(PathBuf, String)>>,
    refuses: bool,
}

impl FakeRules {
    fn all(&self) -> Vec<(PathBuf, String)> {
        self.made.lock().unwrap().clone()
    }
}

impl Rules for FakeRules {
    fn make(&self, program: &Path, app: &str) -> Result<(), String> {
        if self.refuses {
            return Err("the firewall does not answer".into());
        }
        let mut made = self.made.lock().unwrap();
        made.push((program.to_path_buf(), app.to_owned()));
        Ok(())
    }

    fn follow(&self, from: &Path, to: &Path, app: &str) -> Result<(), String> {
        for rule in self.made.lock().unwrap().iter_mut() {
            if rule.0 == from {
                *rule = (to.to_path_buf(), app.to_owned());
            }
        }
        Ok(())
    }

    fn remove(&self, programs: &[PathBuf]) -> Result<(), String> {
        (self.made.lock().unwrap()).retain(|rule| !programs.contains(&rule.0));
        Ok(())
    }
}

/// A program folder with the programs, for one test.
fn installed(name: &str) -> PathBuf {
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("app-programs")
        .join(format!("{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    for program in PROGRAMS {
        std::fs::copy(WINDOW_HOST, dir.join(program)).unwrap();
    }
    dir
}

/// Another release of the programs, put in their place as setup does.
fn update(dsa: &Path) {
    for name in PROGRAMS {
        let mut bytes = std::fs::read(dsa.join(name)).unwrap();
        bytes.extend_from_slice(b"another release");
        std::fs::remove_file(dsa.join(name)).unwrap();
        std::fs::write(dsa.join(name), bytes).unwrap();
    }
}

fn png(side: u32, tag: u8) -> Vec<u8> {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR".to_vec();
    png.extend_from_slice(&side.to_be_bytes());
    png.extend_from_slice(&side.to_be_bytes());
    png.push(tag);
    png
}

fn listed(label: &str, icon: u8) -> Said {
    Said {
        package: CLOCK.into(),
        label: label.into(),
        icon: Some(png(256, icon)),
        listed: true,
        ..Said::default()
    }
}

fn opened(label: &str, splash: u8, caption: u8) -> Said {
    Said {
        package: CLOCK.into(),
        label: label.into(),
        window: Some((png(768, splash), png(48, caption))),
        ..Said::default()
    }
}

fn beside(program: &Path) -> PathBuf {
    let name = format!("{}.mui", program.file_name().unwrap().to_string_lossy());
    program.with_file_name("en-US").join(name)
}

fn icon(program: &Path) -> Option<Vec<u8>> {
    let bytes = std::fs::read(beside(program)).unwrap();
    mui::resource(&bytes, RT_ICON, 1)
        .unwrap()
        .map(<[u8]>::to_vec)
}

/// What the window shows, which is numbered apart from the icons.
fn picture(program: &Path, id: u16) -> Option<Vec<u8>> {
    let bytes = std::fs::read(beside(program)).unwrap();
    mui::resource(&bytes, RT_RCDATA, id)
        .unwrap()
        .map(<[u8]>::to_vec)
}

fn follow(maker: &Maker<'_>, said: &Said) -> Programs {
    assert_eq!(maker.follow(said), Ok(Vec::new()));
    maker.programs(&said.package).unwrap().unwrap()
}

/// A program held as Windows holds one that runs: nobody may write it, and it can be renamed.
fn hold(path: &Path) -> std::fs::File {
    use std::os::windows::fs::OpenOptionsExt;
    const READ_AND_DELETE: u32 = 1 | 4;
    (std::fs::OpenOptions::new().read(true))
        .share_mode(READ_AND_DELETE)
        .open(path)
        .unwrap()
}

fn files(folder: &Path) -> Vec<String> {
    let mut names: Vec<String> = (std::fs::read_dir(folder).unwrap().flatten())
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    names
}

#[test]
fn fr37_each_app_runs_from_a_signed_program_of_its_own_name() {
    let dsa = installed("own-name");
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    assert_eq!(maker.programs(CLOCK), Ok(None), "nothing says it is there");
    let programs = follow(&maker, &listed("Clock", 1));
    let folder = user_folder(&dsa, SID).join(CLOCK);
    assert_eq!(programs.window, folder.join("Clock (DSA).exe"));
    assert_eq!(
        programs.process,
        folder.join("process").join("Clock (DSA).exe")
    );
    assert_eq!(programs.group, folder.join("group").join("Clock (DSA).exe"));
    // Not a byte differs, so the signature of the program holds: it is the same file.
    for (own, of) in [
        (&programs.window, "dsa-app-window.exe"),
        (&programs.process, "dsa-process.exe"),
        (&programs.group, "dsa-app.exe"),
    ] {
        let of = dsa.join(of);
        assert_eq!(stamp(own).unwrap(), stamp(&of).unwrap());
        assert_eq!(std::fs::read(own).unwrap(), std::fs::read(&of).unwrap());
        assert!(is_current(own, &of));
        assert_eq!(icon(own), Some(png(256, 1)));
    }
    assert_eq!(
        app_of(&programs.window),
        Some((CLOCK.into(), "Clock".into()))
    );
    let user = user_folder(&dsa, SID);
    assert_eq!(window_program(&user, CLOCK), Some(programs.window));
    assert_eq!(rules.all(), [(programs.process, "Clock".into())]);
}

#[test]
fn fr37_an_apps_process_runs_from_the_program_the_kernel_starts() {
    let dsa = installed("kernels-own");
    let kernels = dsa.join("kernel");
    std::fs::create_dir(&kernels).unwrap();
    let own = kernels.join("dsa-process.exe");
    let mut bytes = std::fs::read(WINDOW_HOST).unwrap();
    bytes.extend_from_slice(b"the kernel's own release");
    std::fs::write(&own, &bytes).unwrap();
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into()).with_guest_program(&own);
    let programs = follow(&maker, &listed("Clock", 1));
    assert_eq!(std::fs::read(&programs.process).unwrap(), bytes);
    let window = std::fs::read(dsa.join("dsa-app-window.exe")).unwrap();
    assert_eq!(std::fs::read(&programs.window).unwrap(), window);
}

#[test]
fn x_fr41_the_programs_without_a_window_show_the_small_picture() {
    let dsa = installed("small");
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    let small = |icon| Said {
        small_icon: Some(png(48, icon)),
        ..listed("Clock", icon)
    };
    let shown = |programs: &Programs| {
        let of = |program: &Path| icon(program).unwrap();
        [&programs.window, &programs.process, &programs.group].map(|program| of(program))
    };
    let programs = follow(&maker, &small(1));
    assert_eq!(shown(&programs), [png(256, 1), png(48, 1), png(48, 1)]);
    // Another name of the app leaves both.
    let programs = follow(
        &maker,
        &Said {
            icon: None,
            small_icon: None,
            ..listed("Uhr", 1)
        },
    );
    assert_eq!(shown(&programs), [png(256, 1), png(48, 1), png(48, 1)]);
    // Another icon takes the place of both.
    let programs = follow(&maker, &listed("Uhr", 2));
    assert_eq!(shown(&programs), [png(256, 2), png(256, 2), png(256, 2)]);
}

#[test]
fn fr37_a_long_folder_of_dsas_leaves_every_app_its_programs() {
    // The build's own folder may be too deep already.
    let base = std::env::temp_dir().join(format!("dsa-deep-{}", std::process::id()));
    let length = |path: &Path| path.to_string_lossy().encode_utf16().count();
    // As long as the folder can be for the longest package and a name of a few letters.
    const PACKAGE_IN_FULL: usize = 72;
    let below = length(&user_folder(&base, SID)) - length(&base);
    let more = 259 - 45 - PACKAGE_IN_FULL - below - length(&base) - 1;
    let dsa = base.join("d".repeat(more));
    std::fs::create_dir_all(&dsa).unwrap();
    for program in PROGRAMS {
        std::fs::copy(WINDOW_HOST, dsa.join(program)).unwrap();
    }
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    let package = format!("com.example.{}", "a".repeat(PACKAGE_IN_FULL - 12));
    let said = Said {
        package: package.clone(),
        ..listed(&"Long name ".repeat(9), 1)
    };
    let programs = follow(&maker, &said);
    for program in [&programs.window, &programs.process, &programs.group] {
        assert!(length(&beside(program)) < 260, "{}", program.display());
        assert_eq!(icon(program), Some(png(256, 1)));
    }
    // It is cut in the file's name alone.
    let shown = app_of(&programs.window).unwrap();
    let _ = std::fs::remove_dir_all(&base);
    assert_eq!(shown, (package, said.label.trim().to_owned()));
}

#[test]
fn fr37_an_app_that_changes_nothing_has_nothing_written_again() {
    let dsa = installed("same");
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    follow(&maker, &listed("Clock", 1));
    let programs = follow(&maker, &opened("Clock", 2, 3));
    let written = |path: &Path| std::fs::metadata(path).unwrap().last_write_time();
    let note = programs.window.with_file_name("made.json");
    let before = [written(&beside(&programs.window)), written(&note)];
    follow(&maker, &listed("Clock", 1));
    follow(&maker, &opened("Clock", 2, 3));
    let after = [written(&beside(&programs.window)), written(&note)];
    assert_eq!(before, after);
    assert_eq!(rules.all().len(), 1);
}

#[test]
fn fr37_an_apps_program_goes_with_the_app() {
    let dsa = installed("goes");
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    let programs = follow(&maker, &listed("Clock", 1));
    let mut maps = listed("Maps", 4);
    maps.package = "com.example.maps".into();
    follow(&maker, &maps);
    // It runs, which keeps its file from being written but not from being removed.
    let runs = hold(&programs.window);
    assert_eq!(maker.keep(&BTreeSet::from(["com.example.maps"])), [""; 0]);
    drop(runs);
    assert!(!programs.window.exists());
    assert_eq!(files(&user_folder(&dsa, SID)), ["com.example.maps"]);
    assert_eq!(rules.all().len(), 1);
    assert_eq!(rules.all()[0].1, "Maps");
    // DSA's own programs are other names of the same files, and stay.
    assert!(dsa.join("dsa-app-window.exe").is_file());
    // As DSA is uninstalled, nothing of any user's stays.
    for program in PROGRAMS {
        std::fs::remove_file(dsa.join(program)).unwrap();
    }
    assert_eq!(clear(&DSA, &dsa, &rules), [""; 0]);
    assert!(!dsa.exists());
    assert!(rules.all().is_empty());
}

#[test]
fn fr7_a_renamed_app_has_a_program_of_its_new_name_at_once() {
    let dsa = installed("renamed");
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    let before = follow(&maker, &listed("Clock", 1));
    let runs = hold(&before.window);
    let after = follow(&maker, &listed("World Clock", 1));
    assert!(after.window.ends_with("World Clock (DSA).exe"));
    assert_eq!(icon(&after.window), Some(png(256, 1)));
    // Shortcuts run the earlier window program until they are pointed at the new one.
    assert!(before.window.exists() && has_older(&after.window));
    assert!(!before.process.exists() && !before.group.exists());
    assert_eq!(rules.all(), [(after.process.clone(), "World Clock".into())]);
    drop(runs);
    maker.shortcuts_followed(CLOCK).unwrap();
    assert!(!before.window.exists() && !has_older(&after.window));
    assert_eq!(
        files(after.window.parent().unwrap()),
        [
            "World Clock (DSA).exe",
            "en-US",
            "group",
            "made.json",
            "process"
        ]
    );
    // The name a window comes with never renames what a list named.
    let still = follow(&maker, &opened("com.example.clock.Main", 2, 3));
    assert_eq!(still.window, after.window);
}

#[test]
fn fr22_a_new_icon_replaces_what_the_window_drew_and_the_same_one_keeps_it() {
    let dsa = installed("icons");
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    follow(&maker, &listed("Clock", 1));
    let programs = follow(&maker, &opened("Clock", 2, 3));
    let shows = |own, splash, caption| {
        assert_eq!(icon(&programs.window), Some(own));
        assert_eq!(picture(&programs.window, SPLASH_ICON_ID), Some(splash));
        assert_eq!(picture(&programs.window, CAPTION_ICON_ID), caption);
    };
    shows(png(256, 1), png(768, 2), Some(png(48, 3)));
    assert!(draws(&programs.window, &png(768, 2)));
    // The same icon without the title bar's keeps the one that is known.
    let mut without = opened("Clock", 2, 3);
    without.window = Some((png(768, 2), Vec::new()));
    follow(&maker, &without);
    shows(png(256, 1), png(768, 2), Some(png(48, 3)));
    // One that could not be drawn takes no other's place.
    let mut none = listed("Clock", 1);
    none.icon = Some(Vec::new());
    follow(&maker, &none);
    shows(png(256, 1), png(768, 2), Some(png(48, 3)));
    follow(&maker, &listed("Clock", 9));
    shows(png(256, 9), png(256, 9), None);
}

#[test]
fn fr7_every_program_is_of_the_new_release_without_android() {
    let dsa = installed("update");
    let rules = FakeRules::default();
    let programs = {
        let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
        follow(&maker, &listed("Clock", 1));
        follow(&maker, &opened("Clock", 2, 3))
    };
    // An app that runs over the update keeps the earlier program.
    let runs = hold(&programs.window);
    update(&dsa);
    assert!(!is_current(
        &programs.window,
        &dsa.join("dsa-app-window.exe")
    ));
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    assert_eq!(maker.renew(), [""; 0]);
    assert!(is_current(
        &programs.window,
        &dsa.join("dsa-app-window.exe")
    ));
    assert!(is_current(&programs.process, &dsa.join("dsa-process.exe")));
    assert!(is_current(&programs.group, &dsa.join("dsa-app.exe")));
    assert_eq!(icon(&programs.window), Some(png(256, 1)));
    assert_eq!(picture(&programs.window, SPLASH_ICON_ID), Some(png(768, 2)));
    assert_eq!(rules.all().len(), 1, "the user's rules stay");
    drop(runs);
}

#[test]
fn fr37_a_file_that_is_lost_is_made_again_when_it_is_asked_for() {
    let dsa = installed("lost");
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    let programs = follow(&maker, &listed("Clock", 1));
    for lost in [&programs.process, &programs.group] {
        std::fs::remove_file(lost).unwrap();
        assert_eq!(maker.programs(CLOCK), Ok(Some(programs.clone())));
        assert!(lost.is_file());
    }
}

#[test]
fn fr28_a_firewall_that_does_not_answer_keeps_no_app_from_its_program() {
    let dsa = installed("no-firewall");
    let rules = FakeRules {
        refuses: true,
        ..FakeRules::default()
    };
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    let left = maker.follow(&listed("Clock", 1)).unwrap();
    assert_eq!(left, ["the firewall does not answer"]);
    let programs = maker.programs(CLOCK).unwrap().unwrap();
    assert!(programs.process.is_file());
    // The rules are made with the next thing Android says.
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    follow(&maker, &listed("Clock", 1));
    assert_eq!(rules.all().len(), 1);
}

#[test]
fn nfr5_no_name_of_an_app_leads_out_of_its_folder() {
    let dsa = installed("hostile");
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    for label in [
        r"..\..\dsa-hostd",
        "C:evil",
        "a:stream",
        "NUL",
        "CON.txt",
        "name. . .",
        "\u{202e}exe.gpj",
        "",
        &"long".repeat(500),
    ] {
        let programs = follow(&maker, &listed(label, 1));
        let folder = user_folder(&dsa, SID).join(CLOCK);
        assert_eq!(programs.window.parent(), Some(&*folder), "{label:?}");
        assert!(programs.window.is_file(), "{label:?}");
        maker.shortcuts_followed(CLOCK).unwrap();
    }
    for package in [r"..\evil", "NUL", "", "one", r"com.a\b"] {
        let mut said = listed("Clock", 1);
        said.package = package.into();
        assert!(maker.follow(&said).is_err(), "{package:?}");
    }
    assert_eq!(files(&user_folder(&dsa, SID)), [CLOCK]);
}

#[test]
fn nfr5_a_link_in_the_place_of_an_apps_folder_is_not_followed() {
    let dsa = installed("junction");
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    let mut maps = listed("Maps", 1);
    maps.package = "com.example.maps".into();
    follow(&maker, &maps);
    let elsewhere = dsa.with_extension("elsewhere");
    let _ = std::fs::remove_dir_all(&elsewhere);
    std::fs::create_dir_all(&elsewhere).unwrap();
    std::fs::write(elsewhere.join("precious"), b"stays").unwrap();
    let place = user_folder(&dsa, SID).join(CLOCK);
    let linked = std::process::Command::new("cmd")
        .args(["/c", "mklink", "/J"])
        .args([&place, &elsewhere])
        .output()
        .unwrap();
    assert!(linked.status.success(), "{linked:?}");
    assert!(maker.follow(&listed("Clock", 1)).is_err());
    assert_eq!(files(&elsewhere), ["precious"]);
    // The link goes with the apps that are not installed, and what it leads to stays.
    maker.keep(&BTreeSet::from(["com.example.maps"]));
    assert!(std::fs::symlink_metadata(&place).is_err());
    assert_eq!(files(&elsewhere), ["precious"]);
}

#[test]
fn fr37_two_users_and_two_apps_of_one_name_have_programs_of_their_own() {
    let dsa = installed("two");
    let rules = FakeRules::default();
    let other = "S-1-5-21-1-2-3-1002";
    let mine = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    let theirs = Maker::with_access(&DSA, &dsa, other, &rules, OPEN.into());
    let mut second = listed("Clock", 2);
    second.package = "org.other.clock".into();
    let all = [
        follow(&mine, &listed("Clock", 1)),
        follow(&mine, &second),
        follow(&theirs, &listed("Clock", 1)),
    ];
    let places: BTreeSet<_> = all.iter().map(|it| it.process.clone()).collect();
    assert_eq!(places.len(), 3);
    // One user's app goes, and the other's stays.
    theirs.keep(&BTreeSet::from(["org.none"]));
    assert!(all[0].window.is_file() && !all[2].window.exists());
    assert_eq!(rules.all().len(), 2);
}

/// The rest of the host tells an app's programs by the folders the core makes them in.
#[test]
fn fr37_the_host_looks_where_the_programs_are_made() {
    use dsa_host_windows::{app_programs, installer_actions};
    assert_eq!(
        app_programs::APPS_FOLDER,
        installer_actions::APP_PROGRAMS_FOLDER
    );
    assert_eq!(
        app_programs::PROCESS_FOLDER,
        installer_actions::PROCESS_FOLDER
    );
    assert_eq!(app_programs::GROUP_FOLDER, installer_actions::GROUP_FOLDER);
}

/// Windows is told by the file name alone, so what it was told holds for every user's program of that name.
#[test]
fn x_fr35_a_name_that_another_users_app_still_has_stays_told() {
    let dsa = installed("told-for-two");
    let (rules, ends) = (FakeRules::default(), FakeEnds::default());
    let of = |sid: &str| Maker::with_access(&DSA, &dsa, sid, &rules, OPEN.into()).with_ends(&ends);
    let (mine, theirs) = (of(SID), of("S-1-5-21-1-2-3-1002"));
    follow(&mine, &listed("Clock", 1));
    follow(&theirs, &listed("Clock", 1));
    let clock = BTreeSet::from(["Clock (DSA).exe".to_owned()]);
    assert_eq!(file_names(&dsa), clock);
    // What is told once an app went is of the names that are left.
    assert_eq!(theirs.keep(&BTreeSet::new()), [""; 0]);
    assert_eq!((file_names(&dsa), *ends.went.lock().unwrap()), (clock, 1));
    assert_eq!(mine.keep(&BTreeSet::new()), [""; 0]);
    assert!(file_names(&dsa).is_empty() && *ends.went.lock().unwrap() == 2);
}

#[test]
fn fr35_a_program_made_only_to_ask_under_has_no_process_and_no_rules() {
    let dsa = installed("asks");
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    let mut shell = listed("adb shell", 1);
    shell.package = dsa_host_windows::root_approval::SHELL_PROGRAM_KEY.into();
    shell.window_only = true;
    let programs = follow(&maker, &shell);
    assert!(programs.window.is_file() && !programs.process.exists());
    assert!(!programs.group.exists());
    assert!(rules.all().is_empty());
    // It is no app that could be uninstalled.
    maker.keep(&BTreeSet::from([CLOCK]));
    assert!(programs.window.is_file());
}

/// A copy as releases up to 1.x made them: the window host with the app's pictures in it.
fn copy_of_1_x(apps: &Path) {
    let folder = apps.join(CLOCK);
    std::fs::create_dir_all(&folder).unwrap();
    std::fs::create_dir_all(folder.join("icons")).unwrap();
    let config = mui::config_of(&std::fs::read(WINDOW_HOST).unwrap()).unwrap();
    let of = |kind, id, data| dsa_exe_resources::Resource {
        kind,
        id,
        language: 0,
        data,
    };
    let pictures = [
        of(RT_ICON, 1, png(256, 1)),
        of(RT_RCDATA, SPLASH_ICON_ID, png(768, 2)),
        of(RT_RCDATA, CAPTION_ICON_ID, png(48, 3)),
    ];
    let program = mui::language_file(&config, &pictures).unwrap();
    std::fs::write(folder.join("Clock.exe"), program).unwrap();
    let note =
        r#"{"template":"1-2","label":"Clock","icon":"","source":"installed","updated":"7-8"}"#;
    std::fs::write(folder.join("made.json"), note).unwrap();
    std::fs::write(folder.join("made.lock"), b"").unwrap();
}

#[test]
fn fr7_an_app_of_an_earlier_release_has_its_program_before_android_runs() {
    let dsa = installed("earlier");
    let apps = dsa.join("user-apps");
    copy_of_1_x(&apps);
    assert_eq!(earlier::packages_in(&apps), [CLOCK]);
    let said = earlier::said_in(&apps, CLOCK).unwrap();
    let rules = FakeRules::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into());
    let programs = follow(&maker, &said);
    assert!(programs.window.ends_with("Clock (DSA).exe"));
    assert_eq!(icon(&programs.window), Some(png(256, 1)));
    assert_eq!(picture(&programs.window, SPLASH_ICON_ID), Some(png(768, 2)));
    assert_eq!(picture(&programs.window, CAPTION_ICON_ID), Some(png(48, 3)));
    // The copy goes, and what is the user's in the folder stays.
    earlier::remove_copies(&apps, CLOCK);
    assert_eq!(files(&apps.join(CLOCK)), ["icons"]);
}

/// What Windows would be told of the ends of programs.
#[derive(Default)]
struct FakeEnds {
    came: Mutex<Vec<PathBuf>>,
    went: Mutex<usize>,
}

impl Ends for FakeEnds {
    fn comes(&self, program: &Path) -> Result<(), String> {
        self.came.lock().unwrap().push(program.to_path_buf());
        Ok(())
    }

    fn some_went(&self) -> Result<(), String> {
        *self.went.lock().unwrap() += 1;
        Ok(())
    }
}

/// The release before put no mark in the names. Its files are replaced as the service starts, with the rules
/// of the firewall as the user left them, and the shortcuts are led to the new ones as for a renamed app.
#[test]
fn x_fr35_an_app_of_an_earlier_release_has_programs_that_say_they_are_dsas() {
    let dsa = installed("marked");
    let rules = FakeRules::default();
    let ends = FakeEnds::default();
    let maker = Maker::with_access(&DSA, &dsa, SID, &rules, OPEN.into()).with_ends(&ends);
    let made = follow(&maker, &listed("Clock", 1));
    // As it was: every file and the note without the mark.
    let plain = |path: &Path| path.with_file_name("Clock.exe");
    for program in [&made.window, &made.process, &made.group] {
        std::fs::rename(beside(program), beside(&plain(program))).unwrap();
        std::fs::rename(program, plain(program)).unwrap();
    }
    let note = made.window.with_file_name("made.json");
    let text = std::fs::read_to_string(&note).unwrap();
    std::fs::write(&note, text.replace("Clock (DSA)", "Clock")).unwrap();
    for rule in rules.made.lock().unwrap().iter_mut() {
        rule.0 = plain(&rule.0);
    }
    ends.came.lock().unwrap().clear();

    assert_eq!(maker.renew(), [""; 0]);
    let programs = maker.programs(CLOCK).unwrap().unwrap();
    assert_eq!(programs, made);
    assert_eq!(icon(&programs.process), Some(png(256, 1)));
    // The desktop still calls it by the app's name alone.
    assert_eq!(
        app_of(&programs.window),
        Some((CLOCK.into(), "Clock".into()))
    );
    assert_eq!(rules.all(), [(programs.process.clone(), "Clock".into())]);
    assert!(!plain(&made.process).exists() && !plain(&made.group).exists());
    assert_eq!(
        *ends.came.lock().unwrap(),
        std::slice::from_ref(&programs.process)
    );
    assert_eq!(*ends.went.lock().unwrap(), 1);
    // A shortcut runs the earlier window program until it is led to the new one.
    assert!(plain(&made.window).exists() && has_older(&programs.window));
    maker.shortcuts_followed(CLOCK).unwrap();
    assert!(!plain(&made.window).exists());
    // Nothing is done again.
    assert_eq!(maker.renew(), [""; 0]);
    assert_eq!(ends.came.lock().unwrap().len(), 1);
    assert_eq!(file_names(&dsa), BTreeSet::from(["Clock (DSA).exe".into()]));

    // The app goes, and with it what Windows was told.
    assert_eq!(maker.keep(&BTreeSet::from(["com.example.maps"])), [""; 0]);
    assert_eq!(*ends.went.lock().unwrap(), 2);
    assert!(file_names(&dsa).is_empty());
}
