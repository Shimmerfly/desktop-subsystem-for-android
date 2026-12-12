//! The graphics path on the real image, end to end, with the host renderer on software Vulkan
//! (Mesa Lavapipe): the service boots the image under crosvm, and on that one boot the test
//! installs an OpenGL ES app (hello-gl2, which draws through ANGLE) and a Vulkan app
//! (hello-vulkan, through the remoting driver) through the local API, opens each in a task
//! window, and runs the fixed Vulkan CTS subset.
//!
//! Each app must get a task whose frames the host places in a window of its own, and what the
//! task's window shows, read through adb (`screencap`, or a `screenrecord` frame when the
//! capture comes back empty), must be what the app draws: a triangle of the app's colour, point
//! up, in the middle of a grey background, and the background must change across three
//! captures taken two different waits apart, since both apps fade it on every frame. One wait
//! alone can be a whole fade cycle, which shows the same grey again. A blank, black or garbled
//! window fails.
//! Neither app may be relaunched after it opens (the events log's `wm_relaunch_activity` and
//! `wm_relaunch_resume_activity`): Android starts at the density its window asks for, and
//! hello-vulkan, which does not handle a change of density, was relaunched before it had a
//! window when the two differed. hello-vulkan's theme also asks for full screen, so the agent
//! starts it at the whole display: started at the framework's phone-sized default, the
//! window filling the monitor resized it across Android's size classes (smallest width and
//! screen layout) right after it opened, and Android relaunched it for that.
//!
//! Before the apps it reads `cmd gpu vkjson`, which lists the memory types and heaps an app's
//! Vulkan sees: there must be a device, a device-local type an app need not map, and a
//! host-visible coherent type, each in a heap with a size. The answer stays in the folder as
//! `vkjson.json`.
//!
//! The CTS subset runs through `dsa/graphics/verify/verify.py cts --software-vulkan`, the same
//! command a PC runs, which keeps each case's result and the dEQP log in the test's folder.
//! It fails on any case that does not pass, except those the subset file excuses on Lavapipe
//! with a reason.
//!
//! Runs when CI gives it what it needs: `DSA_CROSVM` names the crosvm to run,
//! `DSA_WIDGET_TEST_IMAGE` the image folder built from the commit under test,
//! `DSA_WIDGET_TEST_KERNEL` the kernel to boot it with when the folder carries none,
//! `DSA_GRAPHICS_TEST_APPS` the folder with `hello-gl2.apk` and `hello-vulkan.apk`, and
//! `DSA_ADB` the adb to read the guest with (`adb` on the path when not set). The Vulkan CTS
//! APK must already be where `verify.py fetch-cts` puts it; `uv` (or the one `DSA_UV` names)
//! runs the script. It needs `/dev/kvm` and `/dev/vhost-vsock`. What it read stays in its
//! folder (`/tmp/graphics-test-<pid>`) for the job to keep.
#![cfg(target_os = "linux")]

mod boot_check;

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use boot_check::adb::{empty_picture, Adb};
use boot_check::{lock, run_bounded, Process as Service, Watchdog};

use dsa_host_core::apk::ApkFile;
use dsa_host_core::guest_log::LogFilter;
use dsa_host_core::host_api::{HostApiClient, TaskStream};
use dsa_host_core::tasks::{Bounds, Task, TaskEvent};

/// The whole test, boot included, stays under 25 minutes: a boot takes two or three, the apps
/// one or two, and the CTS subset the rest on software Vulkan.
const BUDGET: Duration = Duration::from_secs(1500);
/// How long past its budget the test may run before it stops everything it started and
/// ends: inside the job step's 28 minutes, so the step never kills it with its VM running.
const OVERRUN: Duration = Duration::from_secs(60);
/// How long an app has to get a task, and its task to get its frames placed in a window.
const APP_WAIT: Duration = Duration::from_secs(90);
/// What the CTS needs besides running its cases: installing its APK of 200 MiB and reading
/// its log back.
const CTS_SETUP: Duration = Duration::from_secs(300);
/// The display the guest's whole freeform screen is posted to; a task window never shows it.
const WHOLE_SCREEN_DISPLAY: u32 = 0;

fn scratch() -> PathBuf {
    // Short: the service's socket goes inside, and a socket's path has at most 107 bytes.
    let dir = std::env::temp_dir().join(format!("graphics-test-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Fails the test with what the service and the window manager printed and the guest log's
/// last lines.
fn fail(why: String, service: &Service, log: &Mutex<Vec<String>>) -> ! {
    // The lock is let go before the panic, so the thread that reads the guest log is not
    // left with a poisoned lock and does not panic on top of this failure.
    let tail = {
        let log = lock(log);
        let _ = std::fs::write(service.log.with_file_name("guest.log"), log.join("\n"));
        log[log.len().saturating_sub(200)..].join("\n")
    };
    let compositor =
        std::fs::read_to_string(service.log.with_file_name("compositor.log")).unwrap_or_default();
    panic!(
        "{why}\n--- the service's output ---\n{}\n--- the window manager's output ---\n{compositor}\n--- the guest log's last lines ---\n{tail}",
        service.log(),
    )
}

fn client(socket: &Path, wait: Duration) -> HostApiClient {
    boot_check::client(socket, "graphics-test", wait)
}

// ---------------------------------------------------------------- what a window must show

/// The green of hello-gl2's triangle (`gl_FragColor = vec4(0.0, 1.0, 0.0, 1.0)`).
fn green(rgb: [u8; 3]) -> bool {
    let [r, g, b] = rgb;
    g >= 160 && r <= 90 && b <= 90
}

/// The dark red of hello-vulkan's triangle (0.67, 0.1, 0.2): (171, 26, 51) in a UNORM
/// swapchain and (214, 89, 124) in an sRGB one, which the sample prefers when it is offered.
fn dark_red(rgb: [u8; 3]) -> bool {
    let [r, g, b] = rgb.map(i32::from);
    r >= 120 && r >= g + 70 && r >= b + 50
}

/// A grey of the background both apps fade through: red, green and blue (nearly) equal.
fn grey(rgb: [u8; 3]) -> bool {
    let max = rgb.iter().max().unwrap();
    let min = rgb.iter().min().unwrap();
    max - min <= 20
}

/// What a task window showed, when it showed the app's triangle.
#[derive(Debug, Clone, Copy, PartialEq)]
struct Triangle {
    /// The triangle's pixels, and the rectangle they span: `left, top, right, bottom`,
    /// inclusive.
    pixels: usize,
    span: (usize, usize, usize, usize),
    /// The background's mean grey level.
    background: f64,
}

/// Whether the RGBA picture `pixels`, `width` x `height`, is what both test apps draw: a
/// triangle of the colour `ink` takes, point up, about half the picture wide and in its middle
/// (the samples' vertices span -0.5 to 0.5 of the view), on a grey background that covers most
/// of the rest. Says what is wrong when it is not.
fn triangle_in(
    pixels: &[u8],
    width: usize,
    height: usize,
    ink: fn([u8; 3]) -> bool,
) -> Result<Triangle, String> {
    if width < 16 || height < 16 || pixels.len() < width * height * 4 {
        return Err(format!(
            "the window is {width}x{height}, too small to show anything"
        ));
    }
    if empty_picture(&pixels[..width * height * 4]) {
        return Err("the window is blank: every pixel is zero".into());
    }
    let (mut inked, mut greys, mut grey_sum) = (0usize, 0usize, 0f64);
    let (mut left, mut top, mut right, mut bottom) = (usize::MAX, usize::MAX, 0, 0);
    let mut row_ink = vec![0usize; height];
    for (y, row) in row_ink.iter_mut().enumerate() {
        for x in 0..width {
            let at = (y * width + x) * 4;
            let rgb = [pixels[at], pixels[at + 1], pixels[at + 2]];
            if ink(rgb) {
                inked += 1;
                *row += 1;
                left = left.min(x);
                right = right.max(x);
                top = top.min(y);
                bottom = bottom.max(y);
            } else if grey(rgb) {
                greys += 1;
                grey_sum += f64::from(rgb[0]) + f64::from(rgb[1]) + f64::from(rgb[2]);
            }
        }
    }
    let area = (width * height) as f64;
    let ink_share = inked as f64 / area;
    let grey_share = greys as f64 / area;
    let mut problems = Vec::new();
    // The triangle is an eighth of the view; the view may leave part of the window to bars.
    if !(0.03..=0.35).contains(&ink_share) {
        problems.push(format!(
            "{:.1}% of the window is the triangle's colour, not between 3% and 35%",
            100.0 * ink_share
        ));
    }
    if grey_share < 0.4 {
        problems.push(format!(
            "{:.1}% of the window is grey background, less than 40%",
            100.0 * grey_share
        ));
    }
    if inked > 0 {
        let span_width = right - left + 1;
        let span_height = bottom - top + 1;
        let wide = span_width as f64 / width as f64;
        let tall = span_height as f64 / height as f64;
        if !(0.25..=0.75).contains(&wide) {
            problems.push(format!(
                "the triangle spans {:.0}% of the window's width, not about half",
                100.0 * wide
            ));
        }
        if !(0.15..=0.75).contains(&tall) {
            problems.push(format!(
                "the triangle spans {:.0}% of the window's height, not about half",
                100.0 * tall
            ));
        }
        let middle = (left + right) as f64 / 2.0 / width as f64;
        if !(0.3..=0.7).contains(&middle) {
            problems.push(format!(
                "the triangle's middle is {:.0}% across the window, not in its middle",
                100.0 * middle
            ));
        }
        // A triangle fills half the rectangle it spans; a rectangle or scattered pixels do not.
        let fill = inked as f64 / (span_width * span_height) as f64;
        if !(0.35..=0.65).contains(&fill) {
            problems.push(format!(
                "the triangle's colour fills {:.0}% of the rectangle it spans, not about half, so it is no triangle",
                100.0 * fill
            ));
        }
        // Point up: its top quarter is much narrower than its bottom quarter.
        let quarter = (span_height / 4).max(1);
        let mean = |rows: &[usize]| rows.iter().sum::<usize>() as f64 / rows.len() as f64;
        let upper = mean(&row_ink[top..top + quarter]);
        let lower = mean(&row_ink[bottom + 1 - quarter..=bottom]);
        if upper * 2.0 >= lower {
            problems.push(format!(
                "the triangle is {upper:.0} pixels wide near its top and {lower:.0} near its bottom; it must point up"
            ));
        }
    }
    if !problems.is_empty() {
        return Err(problems.join("; "));
    }
    Ok(Triangle {
        pixels: inked,
        span: (left, top, right, bottom),
        background: grey_sum / (3.0 * greys as f64),
    })
}

/// The part of the RGBA screen `pixels`, `width` wide, inside `bounds`, as `(width, height,
/// pixels)`, cut to the screen.
fn crop(pixels: &[u8], width: usize, bounds: Bounds) -> (usize, usize, Vec<u8>) {
    let height = pixels.len() / (width * 4).max(1);
    let left = (bounds.left.max(0) as usize).min(width);
    let top = (bounds.top.max(0) as usize).min(height);
    let right = (bounds.right.max(0) as usize).clamp(left, width);
    let bottom = (bounds.bottom.max(0) as usize).clamp(top, height);
    let mut out = Vec::with_capacity((right - left) * (bottom - top) * 4);
    for y in top..bottom {
        out.extend_from_slice(&pixels[(y * width + left) * 4..(y * width + right) * 4]);
    }
    (right - left, bottom - top, out)
}

// ---------------------------------------------------------------- the apps

struct App {
    /// The name its results are kept under.
    key: &'static str,
    apk: &'static str,
    package: &'static str,
    /// What draws it, for the messages.
    api: &'static str,
    ink: fn([u8; 3]) -> bool,
    colour: &'static str,
    /// The frames its background takes to fade from black to white and start again: each
    /// frame adds a fixed step to its grey and wraps past 1.
    cycle_frames: u32,
}

/// Android's NDK samples hello-gl2 and hello-vulkan, which the workflow builds.
const APPS: [App; 2] = [
    App {
        key: "gles",
        apk: "hello-gl2.apk",
        package: "com.android.gl2jni",
        api: "OpenGL ES through ANGLE",
        ink: green,
        colour: "green",
        // gl_code.cpp: grey += 0.01f.
        cycle_frames: 100,
    },
    App {
        key: "vulkan",
        apk: "hello-vulkan.apk",
        package: "com.android.hellovk",
        api: "Vulkan through the remoting driver",
        ink: dark_red,
        colour: "dark red",
        // hellovk.h: grey += 0.005f.
        cycle_frames: 200,
    },
];

/// The task of `package` that was not among `before`, and the display the host places its
/// frames from, once the hwcomposer has said which: the frames of a task window, never the
/// guest's whole screen. Both are followed on `watch`, from the tasks it began with.
fn new_task_and_frames(
    watch: &mut TaskStream,
    package: &str,
    before: &[i32],
    deadline: Instant,
) -> Result<(Task, u32), String> {
    let mut tasks: std::collections::BTreeMap<i32, Task> = watch
        .current()
        .tasks
        .iter()
        .map(|task| (task.task_id, task.clone()))
        .collect();
    let mut frames: Vec<(i32, u32)> = watch.current().frames.clone();
    loop {
        let task = tasks
            .values()
            .find(|task| task.package_name == package && !before.contains(&task.task_id))
            .cloned();
        if let Some(task) = &task {
            if let Some(&(_, display)) = frames
                .iter()
                .find(|(id, display)| *id == task.task_id && *display != WHOLE_SCREEN_DISPLAY)
            {
                return Ok((task.clone(), display));
            }
        }
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(match task {
                None => format!("{package} never got a task"),
                Some(task) => format!(
                    "the host never placed frames of task {} in a window (frames {frames:?})",
                    task.task_id
                ),
            });
        }
        match watch
            .next(left)
            .map_err(|why| format!("listing tasks: {why}"))?
        {
            Some(TaskEvent::Updated(task)) => {
                tasks.insert(task.task_id, task);
            }
            Some(TaskEvent::Removed { task_id }) => {
                tasks.remove(&task_id);
                frames.retain(|(id, _)| *id != task_id);
            }
            Some(TaskEvent::Frames {
                task_id,
                display_id,
            }) => {
                frames.retain(|(id, _)| *id != task_id);
                frames.push((task_id, display_id));
            }
            _ => {}
        }
    }
}

/// Reads what `task`'s window shows, kept in `dir` as `name.png` (the screen) and
/// `name-window.png` (the window), and checks it is `app`'s triangle.
fn read_window(
    api: &mut HostApiClient,
    adb: &Adb,
    dir: &Path,
    name: &str,
    app: &App,
    task_id: i32,
) -> Result<Triangle, String> {
    let bounds = api
        .tasks()
        .map_err(|why| format!("listing tasks: {why}"))?
        .tasks
        .into_iter()
        .find(|task| task.task_id == task_id)
        .map(|task| task.bounds)
        .ok_or_else(|| format!("{}'s task went away", app.package))?;
    let (width, mut screen) = adb.screen(dir, name)?;
    let (mut w, mut h, mut window) = crop(&screen, width, bounds);
    // A GPU buffer can map as zeros for screencap while the rest of the screen does not.
    if !window.is_empty() && empty_picture(&window) {
        let height = screen.len() / (width * 4);
        eprintln!("{name}: the window is all zeros in screencap; reading a screenrecord frame");
        screen = adb.recorded_screen(dir, name, width, height)?;
        (w, h, window) = crop(&screen, width, bounds);
    }
    let _ = std::fs::write(
        dir.join(format!("{name}-window.png")),
        dsa_host_linux::shell::png::encode(
            &dsa_host_linux::shell::png::Rgba {
                width: w as u32,
                height: h as u32,
                pixels: window.clone(),
            },
            false,
        ),
    );
    triangle_in(&window, w, h, app.ink).map_err(|why| {
        format!(
            "{}'s window ({w}x{h} at {bounds:?}) does not show its {} triangle: {why}",
            app.package, app.colour
        )
    })
}

/// The guest display's refresh in the job (a headless Weston output at 60 Hz): both apps
/// present at most once a refresh (hello-gl2's eglSwapBuffers and hello-vulkan's FIFO
/// swapchain wait for it), so a background cycle takes at least `cycle_frames` refreshes.
const DISPLAY_HZ: f64 = 60.0;
/// The waits between the reads of a window once it shows its triangle. Two reads one wait
/// apart can show the same background while the app presents: the app went round its whole
/// cycle in between (hello-vulkan's 200 frames are 3.3 s at 60 Hz, and a 3 s wait plus the
/// time a read takes is about that). Two waits of different lengths cannot both be a whole
/// number of cycles: see [READ_TIME_SPREAD].
const READ_WAITS: [Duration; 2] = [Duration::from_millis(3000), Duration::from_millis(2200)];
/// How much longer one read of a window (screencap's PNG of the whole screen) may take than
/// another. The time from one read to the next is a wait plus a read, so two intervals differ
/// by the waits' difference, give or take this. For both to be whole numbers of an app's
/// background cycle they must differ by nothing or by a whole cycle at least: the waits'
/// difference is kept above this and, with it, below the shortest cycle.
const READ_TIME_SPREAD: Duration = Duration::from_millis(500);

/// Whether the backgrounds read from a window one after another show the app presenting
/// frames: any two of them differ by a grey level or more.
fn presenting(backgrounds: &[f64]) -> bool {
    backgrounds
        .iter()
        .any(|a| backgrounds.iter().any(|b| (a - b).abs() >= 1.0))
}

/// Reads `app`'s window in task `task_id` until it shows the app's triangle, then again after
/// each of [READ_WAITS], when the background must have faded on: the app keeps presenting
/// frames. When every read shows the same background, says so with the app's own log and
/// SurfaceFlinger's layers of the app, read before the app is stopped.
fn read_frames(
    api: &mut HostApiClient,
    adb: &Adb,
    dir: &Path,
    app: &App,
    task_id: i32,
    display: u32,
) -> Result<String, String> {
    // The first frames can still be on their way: up to six reads, 3 s apart.
    let mut first = Err(String::new());
    for attempt in 1..=6 {
        first = read_window(
            api,
            adb,
            dir,
            &format!("{}-{attempt}", app.key),
            app,
            task_id,
        );
        if first.is_ok() {
            break;
        }
        std::thread::sleep(Duration::from_secs(3));
    }
    let first = first?;
    let started = Instant::now();
    let mut reads = vec![(Duration::ZERO, first.background)];
    for (index, wait) in READ_WAITS.iter().enumerate() {
        std::thread::sleep(*wait);
        let at = started.elapsed();
        let again = read_window(
            api,
            adb,
            dir,
            &format!("{}-again-{}", app.key, index + 1),
            app,
            task_id,
        )?;
        reads.push((at, again.background));
    }
    let backgrounds: Vec<f64> = reads.iter().map(|(_, background)| *background).collect();
    let seen = reads
        .iter()
        .map(|(at, background)| format!("{background:.0} at {:.1} s", at.as_secs_f64()))
        .collect::<Vec<_>>()
        .join(", ");
    if !presenting(&backgrounds) {
        return Err(format!(
            "{}'s window showed the same background in every read ({seen}): the app stopped \
             presenting frames, or SurfaceFlinger stopped taking them\n{}",
            app.package,
            app_state(adb, app.package)
        ));
    }
    Ok(format!(
        "{} ({}) drew its {} triangle in task {}'s window (display {display}): {} pixels at {:?}, background {seen}",
        app.package,
        app.api,
        app.colour,
        task_id,
        first.pixels,
        first.span,
    ))
}

/// What the guest says of `package` while it runs: its own log lines (a Vulkan error, a
/// swapchain out of date, a lost device) and the layers SurfaceFlinger keeps for it, for a
/// window that stopped changing.
fn app_state(adb: &Adb, package: &str) -> String {
    let log = match adb.shell(&format!("pidof {package}")) {
        Ok(pid) if !pid.trim().is_empty() => {
            let pid = pid
                .split_whitespace()
                .next()
                .unwrap_or_default()
                .to_string();
            adb.shell(&format!("logcat -d -t 300 --pid={pid}"))
                .unwrap_or_else(|why| format!("reading its log: {why}"))
        }
        Ok(_) => "it is not running".to_string(),
        Err(why) => format!("finding its process: {why}"),
    };
    let layers = adb
        .shell("dumpsys SurfaceFlinger --list")
        .map(|list| {
            list.lines()
                .filter(|line| line.contains(package))
                .collect::<Vec<_>>()
                .join("\n")
        })
        .unwrap_or_else(|why| format!("listing SurfaceFlinger's layers: {why}"));
    format!(
        "--- {package}'s log ---\n{log}\n--- SurfaceFlinger's layers of {package} ---\n{layers}"
    )
}

#[test]
fn pr3_a_window_whose_background_changes_in_any_read_is_presenting() {
    // One read a whole background cycle after the first shows its grey again: the next read,
    // a different wait later, does not.
    assert!(presenting(&[111.0, 111.3, 136.0]));
    assert!(presenting(&[111.0, 140.0, 111.0]));
    assert!(!presenting(&[111.0, 111.4, 110.6]));
}

#[test]
fn pr3_the_reads_of_a_window_cannot_all_be_a_whole_background_cycle_apart() {
    let [first, second] = READ_WAITS;
    let difference = first.checked_sub(second).unwrap_or_else(|| second - first);
    // Equal intervals would land on the same point of the cycle whatever its length.
    assert!(
        difference > READ_TIME_SPREAD,
        "the waits differ by {difference:?}, not more than a read's time may vary ({READ_TIME_SPREAD:?})"
    );
    for app in &APPS {
        let cycle = Duration::from_secs_f64(f64::from(app.cycle_frames) / DISPLAY_HZ);
        assert!(
            difference + READ_TIME_SPREAD < cycle,
            "{}'s background comes round every {cycle:?} at the least, so reads {difference:?} \
             (give or take {READ_TIME_SPREAD:?}) apart can both be whole cycles",
            app.package
        );
    }
}

/// Installs `app` through the local API, opens it in a task window, and checks the window
/// shows what it draws in three reads, with the background faded on between them.
fn check_app(
    socket: &Path,
    api: &mut HostApiClient,
    adb: &Adb,
    dir: &Path,
    apps: &Path,
    app: &App,
) -> Result<String, String> {
    let path = apps.join(app.apk);
    let mut apk = ApkFile::open(&path)?;
    let (name, size, libraries) = (apk.name.clone(), apk.size, apk.native_libraries.clone());
    let outcome = client(socket, Duration::from_secs(10))
        .install_apk_with_libraries(&name, size, &libraries, apk.reader())
        .map_err(|why| format!("{name} was not installed: {why}"))?;
    if !outcome.installed() {
        return Err(format!("{name} was not installed: {outcome}"));
    }
    // Watched before the launch, so the new task and its frames are not missed.
    let mut watch = client(socket, Duration::from_secs(10))
        .watch_tasks()
        .map_err(|why| format!("listing tasks: {why}"))?;
    let before: Vec<i32> = watch
        .current()
        .tasks
        .iter()
        .filter(|task| task.package_name == app.package)
        .map(|task| task.task_id)
        .collect();
    api.launch_app(app.package)
        .map_err(|why| format!("opening {}: {why}", app.package))?;
    let deadline = Instant::now() + APP_WAIT;
    let (task, display) = new_task_and_frames(&mut watch, app.package, &before, deadline)?;
    drop(watch);
    // The app sets up its surface and draws its first frames.
    std::thread::sleep(Duration::from_secs(5));
    let result = read_frames(api, adb, dir, app, task.task_id, display);
    // Android started at the density of the main monitor, which the task window asks for, so
    // the app was never given another one right after it opened, and was never relaunched.
    let relaunched = adb
        .shell("logcat -d -b events -s wm_relaunch_resume_activity wm_relaunch_activity")
        .map(|events| relaunches_of(&events, app.package))
        .map_err(|why| format!("reading the activity relaunches: {why}"));
    let density = adb
        .shell("getprop ro.sf.lcd_density")
        .map(|value| value.trim().to_string());
    let _ = api.close_task(task.task_id);
    let _ = adb.shell(&format!("am force-stop {}", app.package));
    let relaunched = match relaunched {
        Ok(lines) if lines.is_empty() => return result,
        Ok(lines) => format!(
            "{} was relaunched after it opened (Android started at {} dpi), so it lost its \
             state and drew its first frames twice:\n{}",
            app.package,
            density.unwrap_or_else(|why| format!("an unknown density: {why}")),
            lines.join("\n")
        ),
        Err(why) => why,
    };
    Err(match result {
        Ok(_) => relaunched,
        Err(window) => format!("{window}\n{relaunched}"),
    })
}

/// The lines of an events log that say Android relaunched an activity of `package`.
fn relaunches_of(events: &str, package: &str) -> Vec<String> {
    events
        .lines()
        .filter(|line| line.contains("wm_relaunch") && line.contains(&format!("{package}/")))
        .map(str::to_string)
        .collect()
}

#[test]
fn fr4_the_boot_check_finds_an_apps_relaunch_in_the_events_log() {
    let events = "11-09 10:00:01.000  512  540 I wm_relaunch_resume_activity: \
                  [0,1234,5,com.android.hellovk/.VulkanActivity,800]\n\
                  11-09 10:00:02.000  512  540 I wm_relaunch_activity: \
                  [0,99,6,com.example.other/.Main,800]\n";
    assert_eq!(relaunches_of(events, "com.android.hellovk").len(), 1);
    assert!(relaunches_of(events, "com.android.gl2jni").is_empty());
    assert!(relaunches_of("", "com.android.hellovk").is_empty());
}

// ---------------------------------------------------------------- the CTS subset

/// Runs the Vulkan CTS subset through verify.py for `limit` at most, with each case's result
/// kept in `results`. Returns what it printed, and fails when it did not pass.
/// Vulkan's memory property bits the memory check reads.
const DEVICE_LOCAL: u64 = 0x1;
const HOST_VISIBLE: u64 = 0x2;
const HOST_COHERENT: u64 = 0x4;
const HOST_CACHED: u64 = 0x8;

/// A memory type's flags as the check names them.
fn memory_flags_text(flags: u64) -> String {
    let words: Vec<&str> = [
        (DEVICE_LOCAL, "device-local"),
        (HOST_VISIBLE, "host-visible"),
        (HOST_COHERENT, "coherent"),
        (HOST_CACHED, "cached"),
    ]
    .iter()
    .filter(|(bit, _)| flags & bit != 0)
    .map(|(_, word)| *word)
    .collect();
    if words.is_empty() {
        "none".to_string()
    } else {
        words.join(" ")
    }
}

/// A number as `cmd gpu vkjson` writes it. vkjson hands every 32-bit field to jsoncpp as a
/// double, which jsoncpp writes with a fraction (`11.0`), and writes a 64-bit field (a heap's
/// size) as a hexadecimal string (`"0x0000000200000000"`), so neither is a JSON integer. A plain
/// integer is taken too.
fn vkjson_number(value: &serde_json::Value) -> Option<u64> {
    if let Some(number) = value.as_u64() {
        return Some(number);
    }
    if let Some(number) = value.as_f64() {
        // Whole and within what a double holds exactly.
        return (number >= 0.0 && number.fract() == 0.0 && number <= 9_007_199_254_740_992.0)
            .then_some(number as u64);
    }
    let text = value.as_str()?;
    let digits = text
        .strip_prefix("0x")
        .or_else(|| text.strip_prefix("0X"))?;
    u64::from_str_radix(digits, 16).ok()
}

/// Reads the memory types and heaps of the first device in `cmd gpu vkjson`'s answer, which
/// is what an app's Vulkan sees, and says what is wrong with them: no device (the driver did
/// not reach the host renderer), no device-local type an app need not map (its images would
/// take the graphics memory the host shares), no host-visible coherent type (Vulkan requires
/// one), or a type in a heap that is not there or has no size. On success, one line that
/// lists them.
fn memory_types_report(vkjson: &str) -> Result<String, String> {
    let json: serde_json::Value = serde_json::from_str(vkjson.trim())
        .map_err(|why| format!("cmd gpu vkjson printed no JSON ({why}): {}", vkjson.trim()))?;
    let device = json
        .get("devices")
        .and_then(|devices| devices.as_array())
        .and_then(|devices| devices.first())
        .ok_or_else(|| {
            format!(
                "cmd gpu vkjson lists no Vulkan device, so the driver did not reach the host renderer: {}",
                vkjson.trim()
            )
        })?;
    let memory = device
        .get("memory")
        .ok_or("cmd gpu vkjson lists the device without its memory")?;
    let types = memory
        .get("memoryTypes")
        .and_then(|types| types.as_array())
        .filter(|types| !types.is_empty())
        .ok_or("cmd gpu vkjson lists no memory types")?;
    let heaps: Vec<u64> = memory
        .get("memoryHeaps")
        .and_then(|heaps| heaps.as_array())
        .map(|heaps| {
            heaps
                .iter()
                .map(|heap| heap.get("size").and_then(vkjson_number).unwrap_or(0))
                .collect()
        })
        .unwrap_or_default();
    if let Some(count) = memory.get("memoryTypeCount").and_then(vkjson_number) {
        if count != types.len() as u64 {
            return Err(format!(
                "cmd gpu vkjson says {count} memory types and lists {}",
                types.len()
            ));
        }
    }
    let mut listed = Vec::new();
    let mut device_only = false;
    let mut coherent = false;
    for (index, kind) in types.iter().enumerate() {
        let (Some(flags), Some(heap)) = (
            kind.get("propertyFlags").and_then(vkjson_number),
            kind.get("heapIndex").and_then(vkjson_number),
        ) else {
            return Err(format!(
                "cmd gpu vkjson lists memory type {index} without flags and a heap it can be read \
                 by: {kind}"
            ));
        };
        let size = usize::try_from(heap)
            .ok()
            .and_then(|heap| heaps.get(heap))
            .copied()
            .unwrap_or(0);
        if size == 0 {
            return Err(format!(
                "memory type {index} ({}) is in heap {heap}, which vkjson lists with no size",
                memory_flags_text(flags)
            ));
        }
        device_only |= flags & DEVICE_LOCAL != 0 && flags & HOST_VISIBLE == 0;
        coherent |= flags & (HOST_VISIBLE | HOST_COHERENT) == HOST_VISIBLE | HOST_COHERENT;
        listed.push(format!(
            "{index}: {} (heap {heap}, {} MiB)",
            memory_flags_text(flags),
            size >> 20
        ));
    }
    if !device_only {
        return Err(format!(
            "no memory type is device-local without being host-visible, so an app's images take \
             host-visible memory: {}",
            listed.join("; ")
        ));
    }
    if !coherent {
        return Err(format!(
            "no memory type is host-visible and coherent, which Vulkan requires: {}",
            listed.join("; ")
        ));
    }
    Ok(format!(
        "the guest's Vulkan lists {} memory types: {}",
        listed.len(),
        listed.join("; ")
    ))
}

/// What `cmd gpu vkjson` says of the memory an app's Vulkan sees on the booted image.
fn check_vulkan_memory(adb: &Adb, dir: &Path) -> Result<String, String> {
    let vkjson = adb.shell("cmd gpu vkjson")?;
    let _ = std::fs::write(dir.join("vkjson.json"), &vkjson);
    memory_types_report(&vkjson)
}

#[test]
fn pr3_vkjson_lists_the_memory_types_an_app_sees() {
    // Lavapipe's one type, as the renderer reports it: a device-only type before it, the type
    // itself without coherence, and the guest driver's coherent twin after it. Written as
    // vkjson writes it: every 32-bit number with a fraction and a heap's size in hexadecimal.
    // Read as JSON integers, this list failed Image test 48232230512 (Android 17) with "memory
    // type 0 (none) is in heap 18446744073709551615, which vkjson lists with no size".
    let vkjson = r#"{"apiVersion": 4206592.0, "devices": [{"properties": {"deviceName": "x"},
        "memory": {"memoryTypeCount": 3.0, "memoryTypes": [
            {"propertyFlags": 1.0, "heapIndex": 0.0},
            {"propertyFlags": 11.0, "heapIndex": 0.0},
            {"propertyFlags": 15.0, "heapIndex": 0.0}],
          "memoryHeapCount": 1.0,
          "memoryHeaps": [{"size": "0x0000000200000000", "flags": 1.0}]}}]}"#;
    let report = memory_types_report(vkjson).expect("a good list fails");
    assert!(report.contains("3 memory types"), "{report}");
    assert!(
        report.contains("0: device-local (heap 0, 8192 MiB)"),
        "{report}"
    );
    assert!(
        report.contains("2: device-local host-visible coherent cached"),
        "{report}"
    );
}

#[test]
fn pr3_vkjson_without_a_device_fails_the_memory_check() {
    // What the owner's PC printed while gpuservice could not reach the host renderer.
    let why = memory_types_report("{}").expect_err("an empty answer passes");
    assert!(why.contains("no Vulkan device"), "{why}");
    let why = memory_types_report("Error: no such service").expect_err("an error passes");
    assert!(why.contains("no JSON"), "{why}");
}

#[test]
fn pr7_vkjson_without_a_device_only_type_fails_the_memory_check() {
    let vkjson = r#"{"devices": [{"memory": {"memoryTypeCount": 2, "memoryTypes": [
            {"propertyFlags": 3, "heapIndex": 0}, {"propertyFlags": 15, "heapIndex": 0}],
          "memoryHeapCount": 1, "memoryHeaps": [{"size": 2147483648, "flags": 1}]}}]}"#;
    let why = memory_types_report(vkjson).expect_err("only host-visible types pass");
    assert!(
        why.contains("device-local without being host-visible"),
        "{why}"
    );
    // A type in a heap vkjson does not list fails too.
    let vkjson = r#"{"devices": [{"memory": {"memoryTypes": [
            {"propertyFlags": 1, "heapIndex": 1}, {"propertyFlags": 7, "heapIndex": 0}],
          "memoryHeaps": [{"size": 2147483648, "flags": 1}]}}]}"#;
    let why = memory_types_report(vkjson).expect_err("a missing heap passes");
    assert!(why.contains("heap 1"), "{why}");
    // A type whose heap cannot be read as a number says so, not a heap that is not there.
    let vkjson = r#"{"devices": [{"memory": {"memoryTypes": [{"propertyFlags": 1.0}],
          "memoryHeaps": [{"size": "0x80000000", "flags": 1.0}]}}]}"#;
    let why = memory_types_report(vkjson).expect_err("a type without a heap passes");
    assert!(
        why.contains("memory type 0 without flags and a heap"),
        "{why}"
    );
}

fn run_cts(adb: &Adb, results: &Path, limit: Duration) -> Result<String, String> {
    let verify = std::env::var_os("DSA_GRAPHICS_VERIFY")
        .map(PathBuf::from)
        .unwrap_or_else(|| {
            Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../graphics/verify/verify.py")
        });
    let uv = std::env::var_os("DSA_UV").unwrap_or_else(|| "uv".into());
    let cases = limit.saturating_sub(CTS_SETUP).max(Duration::from_secs(60));
    let ran = run_bounded(
        Command::new(uv)
            .arg("run")
            .arg(&verify)
            .arg("cts")
            .arg("--serial")
            .arg(&adb.serial)
            .arg("--software-vulkan")
            .arg("--results")
            .arg(results)
            .arg("--timeout")
            .arg(cases.as_secs().to_string())
            .env("DSA_ADB", &adb.program),
        limit,
        usize::MAX,
    )?;
    let said = format!(
        "{}{}",
        String::from_utf8_lossy(&ran.stdout),
        String::from_utf8_lossy(&ran.stderr)
    );
    let _ = std::fs::write(results.with_file_name("cts.log"), &said);
    match ran.status {
        Some(status) if status.success() => Ok(said),
        Some(status) => Err(format!("the Vulkan CTS subset failed ({status}):\n{said}")),
        None => Err(format!(
            "the Vulkan CTS subset did not finish within {} s and was stopped:\n{said}",
            limit.as_secs()
        )),
    }
}

// ---------------------------------------------------------------- tests

/// A picture `width` x `height` in the grey `level`, with a triangle in `ink` from
/// `(apex_x, top)` down to a base from `base_left` to `base_right` at `base`.
fn picture(
    (width, height): (usize, usize),
    level: u8,
    ink: [u8; 3],
    (apex_x, top): (usize, usize),
    (base_left, base_right, base): (usize, usize, usize),
) -> Vec<u8> {
    let mut pixels = Vec::with_capacity(width * height * 4);
    for y in 0..height {
        for x in 0..width {
            let inside = y >= top && y <= base && {
                let t = (y - top) as f64 / (base - top) as f64;
                let from = apex_x as f64 + t * (base_left as f64 - apex_x as f64);
                let to = apex_x as f64 + t * (base_right as f64 - apex_x as f64);
                (from.min(to)..=from.max(to)).contains(&(x as f64))
            };
            let rgb = if inside { ink } else { [level; 3] };
            pixels.extend_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }
    pixels
}

#[test]
fn pr3_the_window_check_finds_each_apps_triangle_on_its_grey_background() {
    let size = (200, 300);
    let gl = picture(size, 90, [0, 255, 0], (100, 75), (50, 150, 225));
    let found = triangle_in(&gl, 200, 300, green).unwrap();
    assert_eq!(found.span, (50, 75, 150, 225));
    assert!((found.background - 90.0).abs() < 0.5);
    // hello-vulkan's colour, in a UNORM and in an sRGB swapchain, on a light grey.
    for red in [[171, 26, 51], [214, 89, 124]] {
        let vk = picture(size, 230, red, (100, 75), (50, 150, 225));
        assert!(triangle_in(&vk, 200, 300, dark_red).is_ok());
        // The other app's colour is not this one's.
        assert!(triangle_in(&vk, 200, 300, green).is_err());
    }
    assert!(!dark_red([128, 128, 128]) && !dark_red([0, 255, 0]));
    assert!(!green([128, 128, 128]) && !green([171, 26, 51]));
}

#[test]
fn pr3_a_blank_black_or_garbled_window_fails_the_window_check() {
    let (width, height) = (200, 300);
    // Nothing drawn at all, as a capture of a buffer that never arrived.
    let zeros = vec![0u8; width * height * 4];
    let why = triangle_in(&zeros, width, height, green).unwrap_err();
    assert!(why.contains("blank"), "{why}");
    // Only the background: the app cleared but never drew.
    let grey_only = picture((width, height), 120, [120; 3], (100, 75), (50, 150, 225));
    let why = triangle_in(&grey_only, width, height, green).unwrap_err();
    assert!(why.contains("triangle's colour"), "{why}");
    // A whole rectangle of the colour is no triangle.
    let mut block = grey_only.clone();
    for y in 75..225 {
        for x in 50..150 {
            block[(y * width + x) * 4..(y * width + x) * 4 + 3].copy_from_slice(&[0, 255, 0]);
        }
    }
    let why = triangle_in(&block, width, height, green).unwrap_err();
    assert!(why.contains("no triangle"), "{why}");
    // Upside down: the upright triangle with its rows in the opposite order.
    let upright = picture((width, height), 120, [0, 255, 0], (100, 75), (50, 150, 225));
    assert!(triangle_in(&upright, width, height, green).is_ok());
    let upside_down: Vec<u8> = upright
        .chunks_exact(width * 4)
        .rev()
        .flatten()
        .copied()
        .collect();
    let why = triangle_in(&upside_down, width, height, green).unwrap_err();
    assert!(why.contains("point up"), "{why}");
    // In a corner rather than the middle.
    let corner = picture((width, height), 120, [0, 255, 0], (30, 75), (5, 55, 225));
    let why = triangle_in(&corner, width, height, green).unwrap_err();
    assert!(why.contains("middle"), "{why}");
}

#[test]
fn pr3_a_window_is_cut_from_the_screen_by_its_tasks_bounds() {
    // A 4x3 screen whose pixels are numbered; the task covers columns 1..3 of rows 1..3.
    let screen: Vec<u8> = (0..12u8).flat_map(|i| [i, i, i, 255]).collect();
    let bounds = Bounds {
        left: 1,
        top: 1,
        right: 3,
        bottom: 3,
    };
    let (w, h, pixels) = crop(&screen, 4, bounds);
    assert_eq!((w, h), (2, 2));
    let firsts: Vec<u8> = pixels.chunks_exact(4).map(|p| p[0]).collect();
    assert_eq!(firsts, [5, 6, 9, 10]);
    // Bounds past the screen are cut to it.
    let past = Bounds {
        left: -5,
        top: 2,
        right: 99,
        bottom: 99,
    };
    let (w, h, _) = crop(&screen, 4, past);
    assert_eq!((w, h), (4, 1));
}

#[test]
fn pr3_the_cts_subset_and_a_gles_and_a_vulkan_app_render_in_task_windows_on_the_real_image() {
    let (Some(crosvm), Some(image), Some(apps)) = (
        std::env::var_os("DSA_CROSVM").map(PathBuf::from),
        std::env::var_os("DSA_WIDGET_TEST_IMAGE").map(PathBuf::from),
        std::env::var_os("DSA_GRAPHICS_TEST_APPS").map(PathBuf::from),
    ) else {
        eprintln!(
            "skipped: DSA_CROSVM, DSA_WIDGET_TEST_IMAGE and DSA_GRAPHICS_TEST_APPS name no crosvm, image and test apps"
        );
        return;
    };
    let kernel = std::env::var_os("DSA_WIDGET_TEST_KERNEL").map(PathBuf::from);
    let adb_program = std::env::var_os("DSA_ADB")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("adb"));
    let started = Instant::now();
    let deadline = started + BUDGET;
    let _watchdog = Watchdog::start("the graphics check", BUDGET + OVERRUN);
    let dir = scratch();
    let socket = dir.join("host.sock");
    let config = dir.join("dsa-hostd.json");
    let settings = serde_json::json!({
        "image_dir": image,
        "kernel": kernel,
        "crosvm": crosvm,
        "socket": socket,
        "machine_dir": dir.join("machine"),
        "network": false,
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
    // Android's renderer is started by the window manager, which shows Android's task windows
    // in the desktop session the job runs (a headless Wayland compositor), and renders on the
    // software Vulkan driver the job installs.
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
    // The boot may take up to ten minutes; the rest is for the apps and the CTS.
    let boot = Duration::from_secs(600);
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
    eprintln!(
        "Android was ready {} s after the start",
        started.elapsed().as_secs()
    );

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
        blank_screencaps: Default::default(),
    };
    if let Err(why) = adb.connect(Duration::from_secs(120)) {
        fail(
            format!("adb did not reach the guest: {why}"),
            &service,
            &log,
        );
    }

    // Each check that fails is noted and the others still run, so one failure does not hide
    // the next; the test fails at the end with all of them.
    let mut failures: Vec<String> = Vec::new();
    // The memory types and heaps an app's Vulkan sees, as `cmd gpu vkjson` lists them.
    match check_vulkan_memory(&adb, &dir) {
        Ok(said) => eprintln!("{said}"),
        Err(why) => {
            eprintln!("vulkan memory: {why}");
            failures.push(why);
        }
    }
    for app in &APPS {
        match check_app(&socket, &mut api, &adb, &dir, &apps, app) {
            Ok(done) => eprintln!("{done}"),
            Err(why) => {
                eprintln!("{}: {why}", app.key);
                failures.push(why);
            }
        }
    }

    // The CTS subset gets what is left of the budget, less a minute to stop the VM.
    let left = deadline
        .saturating_duration_since(Instant::now())
        .saturating_sub(Duration::from_secs(60));
    let results = dir.join("cts");
    match run_cts(&adb, &results, left) {
        Ok(said) => eprintln!("{said}"),
        Err(why) => {
            eprintln!("{why}");
            failures.push(why);
        }
    }

    if !failures.is_empty() {
        fail(failures.join("\n\n"), &service, &log);
    }

    let _ = api.stop();
    drop(service);
    eprintln!(
        "the graphics check took {} s; what it read is in {}",
        started.elapsed().as_secs(),
        dir.display()
    );
}
