//! What an app's processes are children of, made in a container of the test's as the service makes
//! it in the user's Android's. The parent here is a program of Windows' that reads its input to the
//! end, as `dsa-app.exe` does, and the windows are this test's own program, which waits.
#![cfg(windows)]

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant};

use dsa_host_core::app_programs::AppPrograms;
use dsa_host_core::image_apps::ImageApps;
use dsa_host_core::tasks::AppInfo;
use dsa_host_windows::app_programs::groups::Groups;
use dsa_host_windows::app_programs::maker::{Maker, Untold};
use dsa_host_windows::app_programs::{user_folder, window_program, Keeper, Rules, DSA};
use dsa_host_windows::paths::current_sid;
use dsa_protocol::guest_programs::Said;
use dsx_memory::{Pool, PAGE};
use dsx_process::above::Above;
use dsx_process::child::Child;
use dsx_process::contain::Container;
use dsx_process::kernel::{Asked, Guest};
use sha2::{Digest, Sha256};
use windows_sys::Win32::Foundation::WAIT_OBJECT_0;
use windows_sys::Win32::System::Threading::{
    CreateEventW, OpenProcess, SetEvent, WaitForMultipleObjects, WaitForSingleObject,
    PROCESS_SYNCHRONIZE,
};

const CLOCK: &str = "com.example.clock";
const MAIL: &str = "com.example.mail";
/// Longer than anything here takes, for a computer that is busy.
const LONG: Duration = Duration::from_secs(60);

struct Here {
    groups: Option<Groups>,
    container: String,
}

impl Here {
    fn new(name: &str) -> Self {
        let container = format!("dsa.test.groups.{name}.{}", std::process::id());
        let own = container.clone();
        Self {
            groups: Some(Groups::new(Box::new(move || Container::open(&own)))),
            container,
        }
    }

    fn groups(&self) -> &Groups {
        self.groups.as_ref().unwrap()
    }

    /// A window of `package`, told of as the window manager tells of it.
    fn window(&self, package: &str) -> Window {
        let (opening, parent) = self.groups().window_opens(package, &reader());
        let above = Above::open(parent.unwrap()).unwrap();
        let window = Window::up(above.start(&this(), &WAITS).unwrap());
        assert!(above.is_above(window.0.id()).unwrap());
        assert_eq!(self.runs(package, &window), Ok(true));
        drop(opening);
        window
    }

    fn runs(&self, package: &str, window: &Window) -> Result<bool, String> {
        let sid = current_sid().unwrap();
        self.groups().window_runs(package, window.0.id(), &sid)
    }
}

impl Drop for Here {
    fn drop(&mut self) {
        self.groups = None;
        let _ = Container::remove(&self.container);
    }
}

/// The process of a window, which ends with this.
struct Window(Child);

impl Window {
    /// As the user opens it: a child of nobody's.
    fn alone() -> Self {
        Self::up(Child::in_background(&this(), &WAITS).unwrap())
    }

    /// Once it runs its own code. One that Windows starts and that ends before that says how.
    fn up(mut process: Child) -> Self {
        let up = Up::of(process.id());
        let either = [up.0.as_raw_handle().cast(), process.as_raw_handle().cast()];
        // SAFETY: both handles are open over the call.
        let first =
            unsafe { WaitForMultipleObjects(2, either.as_ptr(), 0, LONG.as_millis() as u32) };
        assert_eq!(first, WAIT_OBJECT_0, "it ended: {:?}", process.try_wait());
        Self(process)
    }

    /// Fails, with how the process ended, where it has.
    fn runs_still(&mut self) {
        assert_eq!(self.0.try_wait().unwrap(), None);
    }

    fn end(&mut self) {
        self.0.kill().unwrap();
        self.0.wait().unwrap();
    }
}

impl Drop for Window {
    fn drop(&mut self) {
        let _ = self.0.kill();
    }
}

fn this() -> PathBuf {
    std::env::current_exe().unwrap()
}

/// What the process of a window says once it runs. Whoever comes first of the two makes it.
struct Up(OwnedHandle);

impl Up {
    fn of(id: u32) -> Self {
        let name = format!("Local\\dsa-test-window-{id}");
        let name: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: the name ends with a zero, and the handle is this value's.
        Self(unsafe {
            let event = CreateEventW(std::ptr::null(), 1, 0, name.as_ptr());
            assert!(!event.is_null(), "{}", std::io::Error::last_os_error());
            OwnedHandle::from_raw_handle(event.cast())
        })
    }
}

/// The arguments with which this program only waits.
const WAITS: [&str; 3] = ["--ignored", "--exact", "only_waits"];

#[test]
#[ignore = "the process of a window in the other tests"]
fn only_waits() {
    let up = Up::of(std::process::id());
    // SAFETY: the event is this value's own.
    unsafe { SetEvent(up.0.as_raw_handle().cast()) };
    std::thread::sleep(LONG);
}

fn reader() -> PathBuf {
    let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    windows.join(r"System32\sort.exe")
}

/// The same program at a path that is written otherwise, as after an app got another name.
fn renamed() -> PathBuf {
    let reader = reader();
    let folder = reader.parent().unwrap();
    (folder.join("..").join(folder.file_name().unwrap())).join(reader.file_name().unwrap())
}

/// A process that is to end, opened while it runs.
struct Ends(OwnedHandle);

impl Ends {
    fn of(id: u32) -> Self {
        // SAFETY: a plain call, and the handle is this value's.
        Self(unsafe {
            let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, id);
            assert!(!process.is_null(), "{}", std::io::Error::last_os_error());
            OwnedHandle::from_raw_handle(process.cast())
        })
    }

    fn has_within(&self, time: Duration) -> bool {
        let time = time.as_millis() as u32;
        // SAFETY: the handle is this value's own.
        unsafe { WaitForSingleObject(self.0.as_raw_handle().cast(), time) == WAIT_OBJECT_0 }
    }
}

/// Ends the process alone, as the user may in the task manager.
fn end(id: u32) {
    let ends = Ends::of(id);
    let killed = std::process::Command::new("taskkill")
        .args(["/F", "/PID", &id.to_string()])
        .output()
        .unwrap();
    assert!(killed.status.success(), "{killed:?}");
    assert!(ends.has_within(LONG));
}

#[test]
fn fr37_nothing_of_an_app_stays_after_its_last_process() {
    let here = Here::new("last");
    let started = Instant::now();
    let (first, parent) = here.groups().guest(CLOCK, &reader());
    let made = started.elapsed();
    let parent = parent.unwrap();
    let ends = Ends::of(parent);
    let asked = Instant::now();
    let (second, again) = here.groups().guest(CLOCK, &reader());
    println!(
        "a parent for the first process of an app: {made:?}, and for a later one: {:?}",
        asked.elapsed()
    );
    assert_ne!(first, second);
    assert_eq!(again, Ok(parent));
    let (other, others) = here.groups().guest(MAIL, &reader());
    let others = Ends::of(others.unwrap());
    let mut window = here.window(CLOCK);

    here.groups().guest_ended(first);
    here.groups().guest_ended(second);
    assert!(!ends.has_within(Duration::ZERO), "its window is there");
    window.end();
    assert!(ends.has_within(LONG));
    // Another app's is another's business.
    assert!(!others.has_within(Duration::ZERO));
    here.groups().guest_ended(other);
    assert!(others.has_within(LONG));
}

/// Task Manager has whatever comes from a service in the service's row: two apps would be in one.
#[test]
fn fr37_the_parents_of_two_apps_are_not_below_the_service() {
    let here = Here::new("nobodys");
    let service = Above::open(std::process::id()).unwrap();
    for package in [CLOCK, MAIL] {
        let (_, parent) = here.groups().guest(package, &reader());
        assert!(!service.is_above(parent.unwrap()).unwrap(), "{package}");
    }
    // Each app's own are still below its parent.
    drop(here.window(CLOCK));
}

#[test]
fn fr37_a_parent_that_was_ended_alone_has_a_successor_and_nothing_else_ends() {
    let here = Here::new("alone");
    let (first, parent) = here.groups().guest(CLOCK, &reader());
    let mut window = here.window(CLOCK);
    let parent = parent.unwrap();
    end(parent);
    window.runs_still();
    // The window is of the app still.
    assert_eq!(here.runs(CLOCK, &window), Ok(true));
    let (second, next) = here.groups().guest(CLOCK, &reader());
    let next = next.unwrap();
    assert_ne!(next, parent);
    // Under the window that is left, so those that are there and those that come are one row.
    let left = Above::open(window.0.id()).unwrap();
    assert!(left.is_above(next).unwrap());
    let ends = Ends::of(next);
    here.groups().guest_ended(first);
    window.end();
    assert!(!ends.has_within(Duration::ZERO));
    here.groups().guest_ended(second);
    assert!(ends.has_within(LONG));
}

#[test]
fn fr37_the_processes_of_an_app_the_user_opened_begin_below_its_window() {
    let here = Here::new("opened");
    let mut window = Window::alone();
    assert_eq!(here.runs(CLOCK, &window), Ok(true));
    let (guest, parent) = here.groups().guest(CLOCK, &reader());
    let parent = parent.unwrap();
    let above = Above::open(window.0.id()).unwrap();
    assert!(above.is_above(parent).unwrap());
    // It is told twice where the user opened the app again.
    assert_eq!(here.runs(CLOCK, &window), Ok(true));
    // Another window that the user opens now would be shown apart, and is none of the app's.
    let apart = Window::alone();
    assert_eq!(here.runs(CLOCK, &apart), Ok(false));
    let ends = Ends::of(parent);
    window.end();
    assert!(!ends.has_within(Duration::ZERO));
    here.groups().guest_ended(guest);
    assert!(ends.has_within(LONG));
}

#[test]
fn fr37_a_window_that_never_came_keeps_nothing() {
    let here = Here::new("never");
    let (opening, parent) = here.groups().window_opens(CLOCK, &reader());
    let ends = Ends::of(parent.unwrap());
    assert!(!ends.has_within(Duration::ZERO));
    drop(opening);
    assert!(ends.has_within(LONG));
}

#[test]
fn fr37_an_app_with_another_name_begins_another_group() {
    let here = Here::new("renamed");
    let (_, parent) = here.groups().guest(CLOCK, &reader());
    let parent = parent.unwrap();
    let ends = Ends::of(parent);
    let (_, next) = here.groups().guest(CLOCK, &renamed());
    assert_ne!(next.unwrap(), parent);
    assert!(ends.has_within(LONG));
}

#[test]
fn nfr5_the_end_of_androids_kernel_leaves_a_parent_as_long_as_a_window() {
    let here = Here::new("kernel");
    let (_, parent) = here.groups().guest(CLOCK, &reader());
    let (_, others) = here.groups().guest(MAIL, &reader());
    let ends = Ends::of(parent.unwrap());
    let others = Ends::of(others.unwrap());
    let mut window = here.window(CLOCK);
    here.groups().guests_gone();
    assert!(others.has_within(LONG));
    window.runs_still();
    assert!(!ends.has_within(Duration::ZERO));
    window.end();
    assert!(ends.has_within(LONG));
}

#[test]
fn nfr5_no_parent_outlives_the_service() {
    let mut here = Here::new("service");
    let (_, parent) = here.groups().guest(CLOCK, &reader());
    let ends = Ends::of(parent.unwrap());
    let mut window = here.window(CLOCK);
    here.groups = None;
    assert!(ends.has_within(LONG));
    window.runs_still();
    window.end();
}

#[test]
fn nfr5_a_process_of_another_user_is_no_window_of_an_app() {
    let here = Here::new("user");
    let window = Window::alone();
    let other = (here.groups()).window_runs(CLOCK, window.0.id(), "S-1-5-21-1-2-3-1001");
    assert!(other.unwrap_err().contains("another user's"));
}

#[test]
fn nfr5_a_parent_that_cannot_be_made_is_a_reason_and_no_failure() {
    let here = Here::new("none");
    let nowhere = reader().with_file_name("there-is-no-such-program.exe");
    let (guest, parent) = here.groups().guest(CLOCK, &nowhere);
    assert!(parent.unwrap_err().contains("does not start"));
    // The next one is asked for anew.
    let (_, parent) = here.groups().guest(CLOCK, &reader());
    let ends = Ends::of(parent.unwrap());
    here.groups().guest_ended(guest);
    assert!(!ends.has_within(Duration::ZERO));
}

/// A firewall that is not this computer's.
struct NoRules;

impl Rules for NoRules {
    fn make(&self, _: &Path, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn follow(&self, _: &Path, _: &Path, _: &str) -> Result<(), String> {
        Ok(())
    }

    fn remove(&self, _: &[PathBuf]) -> Result<(), String> {
        Ok(())
    }
}

/// How long the first process of an app waits for the service, which every process after it does
/// not. The kernel's process asks over a pipe, which is not in the numbers.
#[test]
fn fr37_the_service_answers_at_once_which_program_an_app_runs_from() {
    if !dsa_host_windows::pipe::current_process_is_administrator() {
        eprintln!("skipped: only an administrator may make the programs of apps");
        return;
    }
    let here = Here::new("answers");
    let dsa = Path::new(env!("CARGO_TARGET_TMPDIR")).join(&here.container);
    std::fs::create_dir_all(&dsa).unwrap();
    for program in ["dsa-app-window.exe", "dsa-process.exe", "dsa-app.exe"] {
        std::fs::copy(env!("CARGO_BIN_EXE_dsa-app-window"), dsa.join(program)).unwrap();
    }
    let own = here.container.clone();
    let keeper = Keeper::new(
        &dsa,
        &dsa.join("dsa-process.exe"),
        &current_sid().unwrap(),
        (Arc::new(NoRules), Arc::new(Untold)),
        None,
        Box::new(move || Container::open(&own)),
    );
    keeper.listed(&AppInfo {
        package_name: CLOCK.into(),
        label: "Clock".into(),
        ..AppInfo::default()
    });
    let ask = || {
        let asked = Instant::now();
        let answer = keeper.answer(Some(Said::Wants(CLOCK.into())));
        (asked.elapsed(), answer)
    };
    let (making, first) = ask();
    println!("the first answer, whose files are made meanwhile: {making:?}");
    assert_eq!((&*first.name, first.number), (CLOCK, 1));
    assert!(
        first.program.ends_with(r"process\Clock (DSA).exe"),
        "{first:?}"
    );
    assert!(first.parent != 0 && first.why.is_empty(), "{first:?}");
    for number in 2..5 {
        let (later, answer) = ask();
        println!("an answer whose files are there, with a new parent: {later:?}");
        assert_eq!(answer.number, number);
        // Far more than it takes, and less than the user would see.
        assert!(later < Duration::from_millis(250), "{later:?}");
    }
    let none = keeper.answer(Some(Said::Wants("com.example.none".into())));
    assert_eq!((&*none.program, none.parent, none.number), ("", 0, 0));
    assert!(!none.why.is_empty());
    keeper.answer(None);
    drop(keeper);
    let _ = std::fs::remove_dir_all(&dsa);
}

/// An image folder at `image` with the list its own tests have the image step write.
fn image_with_apps(image: &Path) -> ImageApps {
    let apps = include_str!("../../../../guest/image/testdata/apps.json");
    let list = dsa_host_core::apk_info::fixture::archive(&[("apps.json", apps.as_bytes())], b"");
    let sha256 = dsa_host_core::hex::encode(&Sha256::digest(&list));
    std::fs::create_dir_all(image).unwrap();
    std::fs::write(image.join("apps.zip"), &list).unwrap();
    let manifest = format!(r#"{{"files": {{"apps.zip": {{"sha256": "{sha256}"}}}}}}"#);
    std::fs::write(image.join("image.json"), manifest).unwrap();
    ImageApps::of(image).unwrap().unwrap()
}

#[test]
fn fr37_an_app_of_the_image_has_its_program_before_android_has_said_anything() {
    if !dsa_host_windows::pipe::current_process_is_administrator() {
        eprintln!("skipped: only an administrator may make the programs of apps");
        return;
    }
    let here = Here::new("image");
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(&here.container);
    let dsa = root.join("programs");
    std::fs::create_dir_all(&dsa).unwrap();
    for program in ["dsa-app-window.exe", "dsa-process.exe", "dsa-app.exe"] {
        std::fs::copy(env!("CARGO_BIN_EXE_dsa-app-window"), dsa.join(program)).unwrap();
    }
    let keeper = || {
        let own = here.container.clone();
        Keeper::new(
            &dsa,
            &dsa.join("dsa-process.exe"),
            &current_sid().unwrap(),
            (Arc::new(NoRules), Arc::new(Untold)),
            None,
            Box::new(move || Container::open(&own)),
        )
    };
    let first = keeper();
    let programs = |keeper: &Keeper, package: &str| keeper.programs(package).unwrap();
    assert_eq!(programs(&first, CLOCK), None);
    let apps = image_with_apps(&root.join("image"));
    let korean = vec!["ko-KR-u-fw-sun-hc-h12".to_owned()];
    first.starts_from(Some(apps.clone()), korean.clone());
    let answer = first.answer(Some(Said::Wants(CLOCK.into())));
    assert!(
        answer.program.ends_with(r"process\시계 (DSA).exe"),
        "{answer:?}"
    );
    assert!(Path::new(&answer.program).is_file());
    // The one nobody asks for is made as well.
    let user = user_folder(&dsa, &current_sid().unwrap());
    let until = Instant::now() + LONG;
    while window_program(&user, "com.example.files").is_none() {
        assert!(Instant::now() < until, "it was not made");
        std::thread::sleep(Duration::from_millis(10));
    }
    // What Android says of it counts from then on, whatever the image says at the next start.
    first.listed(&AppInfo {
        package_name: CLOCK.into(),
        label: "알람".into(),
        ..AppInfo::default()
    });
    let renamed = programs(&first, CLOCK).unwrap().process;
    assert!(renamed.ends_with(r"process\알람 (DSA).exe"), "{renamed:?}");
    drop(first);
    // An app that an update of the image added is made as it is asked for.
    std::fs::remove_dir_all(user.join("com.example.files")).unwrap();
    let later = keeper();
    later.starts_from(Some(apps), korean);
    assert_eq!(programs(&later, CLOCK).unwrap().process, renamed);
    let added = programs(&later, "com.example.files").unwrap().process;
    assert!(added.is_file() && added.ends_with(r"process\Files (DSA).exe"));
    drop(later);
    let _ = std::fs::remove_dir_all(&root);
}

/// What the kernel's process in the test below is told: the program of an app, the process that it
/// is to be a child of, and whether this computer runs a guest's processes.
const TOLD: &str = "told.txt";

/// The kernel is let into the folder of its own programs and into no other, and those of the
/// service are in another here, with a program of the same name that the kernel may not run.
#[test]
fn fr37_the_kernel_in_its_container_starts_the_programs_of_apps() {
    if !dsa_host_windows::pipe::current_process_is_administrator() {
        eprintln!("skipped: only an administrator may make the programs of apps");
        return;
    }
    let here = Here::new("kernels");
    let root = Path::new(env!("CARGO_TARGET_TMPDIR")).join(&here.container);
    let (dsa, kernels) = (root.join("programs"), root.join("kernel"));
    std::fs::create_dir_all(&dsa).unwrap();
    std::fs::create_dir_all(&kernels).unwrap();
    for program in ["dsa-app-window.exe", "dsa-process.exe", "dsa-app.exe"] {
        std::fs::copy(env!("CARGO_BIN_EXE_dsa-app-window"), dsa.join(program)).unwrap();
    }
    // It waits for what it is to do, as the program of Android's processes does.
    let guest_program = kernels.join("dsa-process.exe");
    std::fs::copy(reader(), &guest_program).unwrap();
    let kernel = kernels.join("dsa-kernel.exe");
    std::fs::copy(this(), &kernel).unwrap();

    let sid = current_sid().unwrap();
    let maker = Maker::of(&DSA, &dsa, &sid, &NoRules).with_guest_program(&guest_program);
    let said = dsa_host_windows::app_programs::Said {
        package: CLOCK.into(),
        label: "Clock".into(),
        listed: true,
        ..Default::default()
    };
    assert_eq!(maker.follow(&said), Ok(Vec::new()));
    let program = maker.programs(CLOCK).unwrap().unwrap().process;
    let (_, parent) = here.groups().guest(CLOCK, &reader());
    // Asked out here: one that the container keeps from the hypervisor is a failure of the test.
    let runs = dsx_process::hypervisor::usable().is_ok();
    let told = format!("{}\n{}\n{runs}", program.display(), parent.unwrap());
    std::fs::write(kernels.join(TOLD), told).unwrap();

    let container = Container::open(&here.container).unwrap();
    container.admit(&kernels).unwrap();
    let arguments = ["--ignored", "--exact", "starts_the_program_of_an_app"];
    let ended = container.start(&kernel, &arguments).unwrap().wait();
    let _ = std::fs::remove_dir_all(&root);
    assert_eq!(ended.unwrap(), 0, "the run inside the container failed");
}

#[test]
#[ignore = "the kernel's process in the test above"]
fn starts_the_program_of_an_app() {
    let told = std::fs::read_to_string(this().with_file_name(TOLD)).unwrap();
    let [program, parent, runs] = told.split('\n').collect::<Vec<_>>()[..] else {
        panic!("{told}");
    };
    let above = Above::open(parent.parse().unwrap()).unwrap();
    let pool = Arc::new(Pool::create(16 * PAGE).unwrap());
    pool.commit(0, 3 * PAGE).unwrap();
    for above in [None, Some(&above)] {
        let asked = Asked::default();
        let guest = Guest::start_under(
            above,
            Path::new(program),
            &pool,
            (0, 2),
            Default::default(),
            &asked,
        );
        match guest {
            Ok(guest) => drop(guest),
            // The program was started by then: what a partition can do is asked after that.
            Err(why) if runs == "false" => {
                let why = why.to_string();
                assert!(why.contains("WHvCreatePartition"), "{program}: {why}");
            }
            Err(why) => panic!("{program}: {why}"),
        }
    }
}
