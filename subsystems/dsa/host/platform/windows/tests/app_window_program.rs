//! An app's own window program as the window manager runs it: the window it opens, and the frames
//! it shows.
#![cfg(windows)]

use std::path::{Path, PathBuf};

use dsa_host_windows::app_programs::maker::Maker;
use dsa_host_windows::app_programs::{Rules, Said, DSA};
use dsx_process::above::Above;
use dsx_process::child::Child;
use dsx_process::contain::Container;

const WINDOW_HOST: &str = env!("CARGO_BIN_EXE_dsa-app-window");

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

#[test]
fn fr3_the_installed_window_host_carries_its_own_name() {
    let bytes = std::fs::read(WINDOW_HOST).unwrap();
    let kind = dsa_exe_resources::RT_VERSION;
    let version = dsa_exe_resources::mui::resource(&bytes, kind, 1);
    let words: Vec<u8> = (dsa_exe_resources::names::APP_WINDOW.encode_utf16())
        .flat_map(u16::to_le_bytes)
        .collect();
    let version = version.unwrap().unwrap();
    assert!(version.windows(words.len()).any(|part| part == words));
}

/// Rings a bell at each window event of one process (a window made, shown, hidden or
/// renamed), heard through `SetWinEventHook` on a thread of its own, whose message loop the
/// out-of-context hook needs. The hook is in place when [`WindowEvents::of`] returns, and is
/// removed when this is dropped.
struct WindowEvents {
    thread_id: u32,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl WindowEvents {
    fn of(pid: u32, bell: dsa_host_core::queue::Bell) -> WindowEvents {
        use std::cell::RefCell;
        use windows_sys::Win32::Foundation::HWND;
        use windows_sys::Win32::System::Threading::GetCurrentThreadId;
        use windows_sys::Win32::UI::Accessibility::{
            SetWinEventHook, UnhookWinEvent, HWINEVENTHOOK,
        };
        use windows_sys::Win32::UI::WindowsAndMessaging::{
            DispatchMessageW, GetMessageW, PeekMessageW, EVENT_OBJECT_CREATE,
            EVENT_OBJECT_NAMECHANGE, MSG, PM_NOREMOVE, WINEVENT_OUTOFCONTEXT,
        };

        thread_local! {
            static RINGS: RefCell<Option<dsa_host_core::queue::Bell>> = const { RefCell::new(None) };
        }
        unsafe extern "system" fn heard(
            _hook: HWINEVENTHOOK,
            _event: u32,
            _hwnd: HWND,
            _object: i32,
            _child: i32,
            _thread: u32,
            _time: u32,
        ) {
            RINGS.with(|bell| {
                if let Some(bell) = &*bell.borrow() {
                    bell.ring();
                }
            });
        }

        let (ready_tx, ready_rx) = std::sync::mpsc::channel();
        let thread = std::thread::spawn(move || {
            RINGS.with(|rings| *rings.borrow_mut() = Some(bell));
            // SAFETY: this thread's own hook and message queue; the hook is removed before
            // the thread ends.
            unsafe {
                let mut message: MSG = std::mem::zeroed();
                // Makes the queue, so the quit posted on drop is not lost.
                PeekMessageW(&mut message, std::ptr::null_mut(), 0, 0, PM_NOREMOVE);
                // Made, destroyed, shown, hidden, ... renamed: a run of event numbers.
                let hook = SetWinEventHook(
                    EVENT_OBJECT_CREATE,
                    EVENT_OBJECT_NAMECHANGE,
                    std::ptr::null_mut(),
                    Some(heard),
                    pid,
                    0,
                    WINEVENT_OUTOFCONTEXT,
                );
                let _ = ready_tx.send((GetCurrentThreadId(), !hook.is_null()));
                if hook.is_null() {
                    return;
                }
                while GetMessageW(&mut message, std::ptr::null_mut(), 0, 0) > 0 {
                    DispatchMessageW(&message);
                }
                UnhookWinEvent(hook);
            }
        });
        let (thread_id, hooked) = ready_rx.recv().expect("the window event thread started");
        assert!(
            hooked,
            "no window event hook: {}",
            std::io::Error::last_os_error()
        );
        WindowEvents {
            thread_id,
            thread: Some(thread),
        }
    }
}

impl Drop for WindowEvents {
    fn drop(&mut self) {
        use windows_sys::Win32::UI::WindowsAndMessaging::{PostThreadMessageW, WM_QUIT};
        // SAFETY: ends the hook thread's message loop.
        unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// A process in a container, which ends with this.
struct Grouping {
    parent: Child,
    container: String,
}

impl Grouping {
    fn new() -> Self {
        let container = format!("dsa.test.window.{}", std::process::id());
        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let started = Container::open(&container)
            .and_then(|it| it.start_above(&windows.join(r"System32\sort.exe"), None));
        let (parent, input) = started.unwrap();
        // It is ended, not told to end.
        std::mem::forget(input);
        Self { parent, container }
    }
}

impl Drop for Grouping {
    fn drop(&mut self) {
        self.parent.kill().unwrap();
        self.parent.wait().unwrap();
        let _ = Container::remove(&self.container);
    }
}

/// Waits at most `limit` for `child` to end, on its process handle, and returns how it ended.
fn wait_for_exit(
    child: &mut Child,
    limit: std::time::Duration,
) -> Option<std::process::ExitStatus> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::System::Threading::WaitForSingleObject;
    let millis = limit.as_millis().min(u128::from(u32::MAX - 1)) as u32;
    // SAFETY: the child's own process handle, which `child` keeps open.
    unsafe { WaitForSingleObject(child.as_raw_handle() as _, millis) };
    child.try_wait().unwrap()
}

/// The windows of process `pid` titled `title`.
fn windows_titled(pid: u32, title: &str) -> Vec<isize> {
    use windows_sys::Win32::Foundation::{HWND, LPARAM};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GetWindowTextW, GetWindowThreadProcessId,
    };
    struct Search {
        pid: u32,
        title: String,
        found: Vec<isize>,
    }
    unsafe extern "system" fn each(hwnd: HWND, lparam: LPARAM) -> i32 {
        let search = &mut *(lparam as *mut Search);
        let mut owner = 0u32;
        GetWindowThreadProcessId(hwnd, &mut owner);
        if owner == search.pid {
            let mut buffer = [0u16; 256];
            let length = GetWindowTextW(hwnd, buffer.as_mut_ptr(), buffer.len() as i32);
            if String::from_utf16_lossy(&buffer[..length.max(0) as usize]) == search.title {
                search.found.push(hwnd as isize);
            }
        }
        1
    }
    let mut search = Search {
        pid,
        title: title.to_string(),
        found: Vec::new(),
    };
    unsafe { EnumWindows(Some(each), &mut search as *mut Search as LPARAM) };
    search.found
}

/// The real thing: the app's own program, started as the window manager starts it, opens its
/// window and shows a frame from a texture another process made, over the real pipe. The
/// program makes no Direct3D device: this test stands in for the window manager and does the
/// GPU work the program asks for, as the window manager does.
#[test]
fn fr3_an_apps_window_program_shows_a_frame_made_in_another_process() {
    use std::time::{Duration, Instant};

    use dsa_host_core::compositor::window_hosts::{accept_window_host, answer_attached};
    use dsa_host_windows::compositor::present::Gpu;
    use dsa_host_windows::compositor::surfaces::WindowSurfaces;
    use dsa_host_windows::pipe::{current_user_only_sddl, NamedPipeListener};
    use dsa_protocol::window_host::types::{envelope::Body, CloseWindow, Frame, ShowWindow};
    use dsa_protocol::window_host::{decode, send};
    use dsa_transport::local::LocalListener;
    use windows_sys::Win32::Foundation::{CloseHandle, DuplicateHandle, DUPLICATE_SAME_ACCESS};
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, OpenProcess, PROCESS_DUP_HANDLE,
    };

    const WAIT: Duration = Duration::from_secs(10);
    let dir = Path::new(env!("CARGO_TARGET_TMPDIR"))
        .join("app-window-program")
        .join(std::process::id().to_string());
    let _ = std::fs::remove_dir_all(&dir);
    let rules = NoRules;
    std::fs::create_dir_all(&dir).unwrap();
    for name in ["dsa-app-window.exe", "dsa-process.exe", "dsa-app.exe"] {
        std::fs::copy(WINDOW_HOST, dir.join(name)).unwrap();
    }
    let maker = Maker::with_access(&DSA, &dir, "test", &rules, "D:P(A;OICI;FA;;;WD)".into());
    let clock = Said {
        package: "com.example.clock".into(),
        label: "Clock".into(),
        listed: true,
        ..Said::default()
    };
    maker.follow(&clock).unwrap();
    let program = maker.programs(&clock.package).unwrap().unwrap().window;
    let pipe = format!("dsa-test-wm-{}", std::process::id());
    let mut listener = NamedPipeListener::bind(&pipe, &current_user_only_sddl().unwrap()).unwrap();
    // Below the process that groups the app's, in a container as Android's: here a program of
    // Windows' that waits for the end of its input as `dsa-app.exe` does.
    let above = Grouping::new();
    let mut child = (Above::open(above.parent.id()).unwrap())
        .start(&program, &["--started-by-window-manager", "--pipe", &pipe])
        .unwrap();

    let (mut connection, _) = listener
        .accept(Some(WAIT))
        .expect("the window host connects");
    let attach = accept_window_host(&mut *connection, "test", WAIT).unwrap();
    assert_eq!(attach.package_name, "com.example.clock");
    assert_eq!(attach.process_id, child.id());
    assert!(!attach.launch);
    answer_attached(&mut *connection, None).unwrap();
    // Heard from before the window is asked for, so its opening is not missed.
    let opened = dsa_host_core::queue::Bell::new();
    let window_events = WindowEvents::of(child.id(), opened.clone());
    send(
        &mut *connection,
        Body::ShowWindow(ShowWindow {
            task_id: 1,
            title: "Alarm".into(),
            width: 400,
            height: 300,
            focused: false,
        }),
    )
    .unwrap();
    let deadline = Instant::now() + WAIT;
    let mut seen = 0;
    while windows_titled(child.id(), "Alarm").is_empty() {
        // The bell's wait returns at the deadline too, so the deadline is looked at here.
        assert!(Instant::now() < deadline, "the window did not open");
        opened.wait_until(&mut seen, Some(deadline));
    }
    drop(window_events);
    // Whatever ends that process alone, the window stays and shows what comes.
    drop(above);

    match Gpu::new(None) {
        Err(why) => eprintln!("skipping the frame: no Direct3D 11 device here ({why})"),
        Ok(gpu) => {
            let texture = std::sync::Arc::new(gpu.shared_texture(400, 300).unwrap());
            // SAFETY: opened only to place handles in it, closed at the end.
            let process = unsafe { OpenProcess(PROCESS_DUP_HANDLE, 0, child.id()) };
            assert!(!process.is_null());
            let place = |handle: isize| -> Option<u64> {
                let mut placed = std::ptr::null_mut();
                // SAFETY: duplicates a handle of this process into the child.
                let ok = unsafe {
                    DuplicateHandle(
                        GetCurrentProcess(),
                        handle as _,
                        process,
                        &mut placed,
                        0,
                        0,
                        DUPLICATE_SAME_ACCESS,
                    )
                };
                (ok != 0).then_some(placed as usize as u64)
            };
            let mut surfaces = WindowSurfaces::new(
                1,
                std::sync::Arc::clone(&gpu),
                None,
                &dsa_host_core::DISPLAY_MODEL,
            )
            .unwrap();
            // Reads until the window host answers frame `sequence`, doing the GPU work it asks
            // for meanwhile.
            let mut until_presented = |connection: &mut Box<dyn dsa_transport::Connection>| loop {
                let frame = connection
                    .recv(Some(WAIT))
                    .expect("the window host answers");
                match decode(&frame).unwrap().body {
                    Some(Body::FramePresented(presented)) => break presented,
                    Some(Body::SurfaceCall(call)) => {
                        let answers = surfaces.call(
                            &call,
                            Some((std::sync::Arc::clone(&texture), 1)),
                            &place,
                        );
                        for answer in answers {
                            send(&mut **connection, Body::SurfaceAnswer(answer)).unwrap();
                        }
                    }
                    _ => {}
                }
            };
            send(
                &mut *connection,
                Body::Frame(Frame {
                    task_id: 1,
                    texture_id: 1,
                    sequence: 1,
                    width: 400,
                    height: 300,
                    ..Default::default()
                }),
            )
            .unwrap();
            let presented = until_presented(&mut connection);
            assert_eq!((presented.task_id, presented.sequence), (1, 1));
            // Frames that fill only part of the texture, as a resizing task's do, and one
            // that says no size, are each shown from the same texture.
            for (sequence, (width, height)) in [(2, (320, 240)), (3, (360, 280)), (4, (0, 0))] {
                send(
                    &mut *connection,
                    Body::Frame(Frame {
                        task_id: 1,
                        texture_id: 1,
                        sequence,
                        width,
                        height,
                        ..Default::default()
                    }),
                )
                .unwrap();
                let presented = until_presented(&mut connection);
                assert_eq!((presented.task_id, presented.sequence), (1, sequence));
            }
            // SAFETY: the handle opened above, closed once.
            unsafe { CloseHandle(process) };
        }
    }

    send(
        &mut *connection,
        Body::CloseWindow(CloseWindow { task_id: 1 }),
    )
    .unwrap();
    connection.close();
    drop(connection);
    let status = wait_for_exit(&mut child, WAIT).expect("the window host did not end");
    assert!(status.success(), "{status}");
}
