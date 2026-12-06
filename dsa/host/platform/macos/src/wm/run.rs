//! Running the window manager: the renderer, the graphics streams, the window hosts, the
//! service's task watch, and the manager loop that ties them together.
//!
//! Each connection to the service runs on a thread of its own and reconnects when the
//! service restarts. A broken stream, a dead guest, a window host that misbehaves or a
//! missing renderer is reported and waited out; none of it ends the window manager.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::app_windows::AppWindows;
use dsa_host_core::compositor::frame_stall::{restart_in_background, Stall};
use dsa_host_core::compositor::resize_queue::{DrawnFrames, ResizeQueue};
use dsa_host_core::compositor::task_watch::{follow_tasks, next_batch, send_request, TaskFeed};
use dsa_host_core::compositor::window_hosts::{to_wire, HostId, ToHost};
use dsa_host_core::compositor::GraphicsStreamKind;
use dsa_host_core::guest_display::display_or_smallest;
use dsa_host_core::host_api::HostApiClient;
use dsa_host_core::notifications::Notification;
use dsa_host_core::tasks::{AppInfo, PinShortcutRequest, TaskRequest};
use dsa_host_unix::socket::UnixLocalConnector;

use super::hosts::{self, connect, Links, BUILD};
use super::launch::{installed_window_host, AppLauncher};
use super::log;
use super::manager::{Manager, ManagerEvent, Platform, Route};
use super::present::Presenter;
use crate::compositor::surface_port::SurfacePorts;
use crate::compositor::window_host::{support_folder, window_manager_socket};
use crate::gfx::client::RendererClient;
use crate::host_config::{user_root_in, MacHostConfig, UserFolders};
use crate::launchd::WM_LABEL;
use crate::service::relay_socket;
use crate::shell::app_stubs;
use dsa_host_core::android_presence::{follow_in_background as follow_presence, SharedPresence};
use dsa_host_core::compositor::window_sizing::{MANAGER_TICK, PRESENT_WAIT};
use dsa_host_core::renderer::{spawn_supervisor_for, RendererHandler};
use dsa_host_unix::renderer_launch::{CurrentFds, UnixLauncher};
use dsa_transport::Stop;

/// How often the manager looks at its timers: the same on every host.
const TICK: Duration = MANAGER_TICK;
/// How often the presenter looks for window hosts that are late: a fifth of the time one may
/// take, so a late window host is let go within a fifth of [`PRESENT_WAIT`] of its deadline.
/// (The Windows host waits for each answer on the frame's own thread instead.)
const PRESENT_TICK: Duration = Duration::from_millis(PRESENT_WAIT.as_millis() as u64 / 5);
/// Where the window manager finds what it serves.
pub struct Places {
    /// The window hosts' socket.
    pub window_manager: PathBuf,
    /// The service's local API.
    pub host_api: PathBuf,
    /// The user's DSA folder, which holds the relay sockets.
    pub user: UserFolders,
    /// `~/Applications/DSA Apps`.
    pub apps: PathBuf,
    /// The renderer library.
    pub renderer: PathBuf,
}

impl Places {
    /// The places for the user whose home is `home`, as the agent's configuration names them.
    pub fn for_home(home: &Path) -> Places {
        let config = MacHostConfig::find(home).and_then(|path| match MacHostConfig::read(&path) {
            Ok(config) => Some(config),
            Err(why) => {
                log(&format!("{why}; using the default folders"));
                None
            }
        });
        let user = match &config {
            Some(config) => config.user(home),
            None => UserFolders {
                root: user_root_in(home),
            },
        };
        let host_api = match &config {
            Some(config) => config.socket(&user),
            None => user.socket(),
        };
        let support = support_folder().unwrap_or_else(|| user_root_in(home));
        Places {
            window_manager: window_manager_socket(&support),
            host_api,
            user,
            apps: app_stubs::default_folder(home),
            renderer: renderer_path(),
        }
    }
}

/// The renderer library: `DSA_RENDERER` when set, else `libgfxstream_backend.dylib` in the
/// `Frameworks` folder of DSA.app, which this program runs in (from its helper bundle).
pub fn renderer_path() -> PathBuf {
    if let Some(path) = std::env::var_os("DSA_RENDERER") {
        return PathBuf::from(path);
    }
    let exe = std::env::current_exe().unwrap_or_default();
    let contents = crate::app_layout::app_contents(&exe).unwrap_or_default();
    contents.join("Frameworks/libgfxstream_backend.dylib")
}

/// The graphics renderer program (`dsa-gfx`): in DSA.app's `Contents/MacOS`, which this
/// program finds from its own helper bundle, else beside this program (a development build).
pub fn renderer_program() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let program =
        crate::app_layout::programs_dir(&exe)?.join(dsa_host_core::renderer::RENDERER_PROGRAM);
    program.is_file().then_some(program)
}

/// The Vulkan driver description (MoltenVK's) DSA.app carries beside the renderer, for the
/// Vulkan loader to find, when this program is in the bundle.
pub fn bundled_vulkan_driver() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let contents = crate::app_layout::app_contents(&exe)?;
    let driver = contents.join("Resources/vulkan/icd.d/MoltenVK_icd.json");
    driver.is_file().then_some(driver)
}

/// What the manager does outside itself, on a Mac.
struct MacPlatform {
    links: Links,
    presenter: Arc<Presenter>,
    requests: Sender<TaskRequest>,
    launcher: Arc<AppLauncher>,
    /// Held while the app bundles are being brought up to date.
    syncing: Arc<Mutex<()>>,
    /// Where the apps' requests to pin a shortcut go to be asked about.
    pins: super::notifications::Pins,
    /// The service's local API, which restarts Android when its graphics did not recover.
    host_api: PathBuf,
    /// DSA's own news for the Notification Center.
    news: super::notifications::News,
}

impl MacPlatform {
    fn link(&self, host: HostId) -> Option<Arc<hosts::HostLink>> {
        let links = self.links.lock().unwrap_or_else(|e| e.into_inner());
        links.get(&host).cloned()
    }
}

impl Platform for MacPlatform {
    fn start_host(&mut self, package: &str, app: Option<&AppInfo>) -> Result<(), String> {
        self.launcher.start(package, app)
    }

    fn send(&mut self, host: HostId, message: &ToHost) {
        if let Some(link) = self.link(host) {
            link.send(to_wire(message));
        }
    }

    fn disconnect(&mut self, host: HostId) {
        if let Some(link) = self.link(host) {
            link.close();
        }
    }

    fn request(&mut self, request: TaskRequest) {
        if self.requests.send(request).is_err() {
            log("the request thread has ended; a window's change does not reach Android");
        }
    }

    fn routes(&mut self, routes: &[Route]) {
        self.presenter.set_routes(routes);
    }

    fn installed(&mut self, apps: &[AppInfo]) {
        // Making the bundles converts every icon, which is not done on the manager's thread.
        let (launcher, syncing, apps) = (
            Arc::clone(&self.launcher),
            Arc::clone(&self.syncing),
            apps.to_vec(),
        );
        let _ = thread::Builder::new()
            .name("dsa-wm-app-bundles".into())
            .spawn(move || {
                let _held = syncing.lock().unwrap_or_else(|e| e.into_inner());
                if let Err(why) = launcher.sync(&apps) {
                    log(&why);
                }
            });
    }

    fn pin_requested(&mut self, request: &PinShortcutRequest) {
        if self.pins.send(request.clone()).is_err() {
            // Nobody asks the user: the app hears no at once.
            self.request(TaskRequest::AnswerPinShortcut {
                request_id: request.request_id,
                accepted: false,
            });
        }
    }

    fn open_app_page(&mut self, package: &str) -> Result<(), String> {
        // Through the settings app's URL scheme, which reaches it whether it runs already
        // (in the menu bar) or has to start; arguments would reach only a new copy.
        let url = super::manager::app_page_url(package)
            .ok_or_else(|| format!("{package} is not a package name"))?;
        let mut child = std::process::Command::new("/usr/bin/open")
            .arg(&url)
            .spawn()
            .map_err(|e| format!("could not open {url}: {e}"))?;
        // Waited for apart from the manager, so it leaves no zombie and holds nothing up.
        let _ = thread::Builder::new()
            .name("dsa-wm-app-page".into())
            .spawn(move || {
                let _ = child.wait();
            });
        Ok(())
    }

    fn frames_shown(&mut self) -> u64 {
        self.presenter.frames_shown()
    }

    fn recover(&mut self, stall: &Stall, packages: Vec<String>) {
        let notice = stall.notice().notification(crate::ui_language::current());
        if self.news.send(notice).is_err() {
            log("the notifications have ended; the user is not told that Android restarts");
        }
        if !stall.restart {
            return;
        }
        let connector = UnixLocalConnector {
            path: self.host_api.clone(),
        };
        let told: Arc<dyn Fn(&str) + Send + Sync> = Arc::new(|line: &str| log(line));
        if let Err(why) = restart_in_background(
            Box::new(connector),
            format!("{BUILD} restart after a GPU reset"),
            packages,
            told,
        ) {
            log(&format!("could not start restarting Android: {why}"));
        }
    }

    fn log(&mut self, line: &str) {
        log(line);
    }
}

/// Follows the guest's tasks, reconnecting whenever the watch ends or the service starts
/// listening again (its socket appearing), until `stop` comes.
fn watch_tasks(host_api: PathBuf, events: Sender<ManagerEvent>, stop: Stop) {
    let _ = thread::Builder::new()
        .name("dsa-wm-tasks".into())
        .spawn(move || {
            follow_tasks(
                || {
                    connect(&host_api).and_then(|client| {
                        client
                            .watch_tasks_as_window_manager()
                            .map_err(|e| e.to_string())
                    })
                },
                |feed| {
                    events
                        .send(match feed {
                            TaskFeed::Sync(tasks) => ManagerEvent::Sync(tasks),
                            TaskFeed::Task(event) => ManagerEvent::Task(event),
                            TaskFeed::Lost => ManagerEvent::Lost,
                        })
                        .is_ok()
                },
                &stop,
                &mut dsa_host_unix::socket_starts::SocketStarts::new(host_api.clone()),
                &log,
            );
        });
}

/// The user's window settings for each app, with the full screen choices every app without
/// its own follows, as the service has them.
fn app_windows(host_api: &Path) -> Result<AppWindows, String> {
    let mut client = connect(host_api)?;
    client.app_windows().map_err(|e| e.to_string())
}

/// Sends the manager's requests to the guest. A request to end a task that does not get
/// through opens the task's window again.
fn serve_requests(
    host_api: PathBuf,
    requests: Receiver<TaskRequest>,
    events: Sender<ManagerEvent>,
    drawn: DrawnFrames,
) {
    let _ = thread::Builder::new()
        .name("dsa-wm-requests".into())
        .spawn(move || {
            let mut client: Option<HostApiClient> = None;
            let mut queue = ResizeQueue::new(drawn);
            // Sizes held for a frame are looked at again every few milliseconds; with none
            // held, the next request is waited for.
            while let Some(incoming) = next_batch(&requests, queue.waiting()) {
                for request in queue.step(incoming, Instant::now()) {
                    let result = send_request(&mut client, &request, || connect(&host_api));
                    if let Err(why) = result {
                        log(&format!(
                            "{} did not reach Android: {why}",
                            request.describe()
                        ));
                        if let TaskRequest::Close { task_id } = request {
                            let _ = events.send(ManagerEvent::CloseFailed(task_id));
                        }
                    }
                }
            }
        });
}

/// Runs the window manager until `stop` is set, on the main thread: the widgets placed on the
/// desktop are AppKit panels, which the main thread runs ([`super::widgets`]), and the rest
/// runs on a thread of its own.
pub fn run(places: Places, stop: Stop) -> Result<(), String> {
    // One window manager per user: a second one leaves the first in charge.
    if std::os::unix::net::UnixStream::connect(&places.window_manager).is_ok() {
        log("another window manager is running for this user; this one ends");
        return Ok(());
    }
    log(&format!("dsa-wm starting (version {})", crate::VERSION));
    // The renderer's Vulkan loader finds MoltenVK through the bundle's driver description,
    // unless the environment names another. Set before any other thread runs.
    if std::env::var_os("VK_ICD_FILENAMES").is_none() {
        if let Some(driver) = bundled_vulkan_driver() {
            std::env::set_var("VK_ICD_FILENAMES", driver);
        }
    }
    let host_api = places.host_api.clone();
    let done = Arc::new(AtomicBool::new(false));
    let manager = {
        let (stop, done) = (stop.clone(), Arc::clone(&done));
        thread::Builder::new()
            .name("dsa-wm-manager".into())
            .spawn(move || {
                let served = serve(places, stop);
                done.store(true, Ordering::Relaxed);
                served
            })
            .map_err(|e| format!("the window manager could not start: {e}"))?
    };
    // The widget panels run until the window manager stops or its manager ends.
    if let Err(why) = super::widgets::run_main(host_api, stop.clone(), Arc::clone(&done)) {
        log(&format!("the widgets are not shown on the desktop: {why}"));
    }
    manager
        .join()
        .map_err(|_| "the window manager's thread failed".to_string())?
}

/// The window manager but its widget panels, until `stop` is set.
fn serve(places: Places, stop_signal: Stop) -> Result<(), String> {
    // The threads below read the flag between pieces of work; the app windows' listener is
    // ended by `stop_signal` itself, at once.
    let stop = stop_signal.shared_flag();
    let ports = match SurfacePorts::check_in(WM_LABEL) {
        Ok(ports) => Some(ports),
        Err(why) => {
            log(&why);
            None
        }
    };
    let links: Links = Arc::default();
    let drawn = DrawnFrames::new();
    let presenter = Arc::new(Presenter::new(Arc::clone(&links), ports, drawn.clone()));
    // The renderer runs in a process of its own, dsa-gfx, which this process starts while
    // Android runs (none runs while it is stopped) and starts again whenever it ends: a crash in the renderer or MoltenVK then ends only that
    // process, and the app windows keep their last frame. It serves the guest's streams on the
    // relay sockets.
    let sockets = (
        relay_socket(&places.user, GraphicsStreamKind::Command.port()),
        relay_socket(&places.user, GraphicsStreamKind::ProcessPipe.port()),
    );
    let client = RendererClient::new(Arc::clone(&presenter), sockets, display_or_smallest(None));
    let fds: CurrentFds = Arc::default();
    let mut launcher = UnixLauncher::installed(fds);
    if let Some(program) = renderer_program() {
        launcher.program = program;
    }
    if std::env::var_os("DSA_RENDERER").is_none() {
        launcher
            .env
            .push(("DSA_RENDERER".into(), places.renderer.display().to_string()));
    }
    // Fed below, once the manager's events can carry the app window settings that come with it.
    let presence = SharedPresence::new();
    if let Err(why) = spawn_supervisor_for(
        Box::new(launcher),
        Arc::clone(&client) as Arc<dyn RendererHandler>,
        BUILD.to_string(),
        Arc::clone(&stop),
        Arc::clone(&presence),
    ) {
        log(&format!(
            "graphics: the renderer cannot be started ({why}); task windows open but show no \
             frames"
        ));
    }

    let (events, received) = channel();
    // The title bar band on each screen, which the main thread measures.
    super::screens::listen(events.clone());
    hosts::listen(
        &places.window_manager,
        Arc::clone(&links),
        events.clone(),
        Arc::clone(&presenter),
        stop_signal.clone(),
    )?;
    let (requests, to_send) = channel();
    serve_requests(
        places.host_api.clone(),
        to_send,
        events.clone(),
        drawn.clone(),
    );
    watch_tasks(places.host_api.clone(), events.clone(), stop_signal.clone());
    // Whether Android runs, from the service's watch of the status, which also says when the
    // settings were saved: the app window settings are read when the watch begins and then.
    {
        let host_api = places.host_api.clone();
        let starts = dsa_host_unix::socket_starts::SocketStarts::new(places.host_api.clone());
        let settings_api = places.host_api.clone();
        let settings_events = events.clone();
        if let Err(why) = follow_presence(
            move || connect(&host_api),
            Box::new(starts),
            presence,
            stop_signal.clone(),
            move || match app_windows(&settings_api) {
                Ok(apps) => {
                    let _ = settings_events.send(ManagerEvent::AppWindows(apps));
                }
                Err(why) => log(&format!(
                    "the window settings of apps cannot be read: {why}"
                )),
            },
        ) {
            log(&format!(
                "graphics: Android's state cannot be followed ({why}); the renderer starts \
                 only once"
            ));
        }
    }
    drop(events);
    let launcher = Arc::new(AppLauncher {
        folder: places.apps.clone(),
        window_host: std::env::current_exe()
            .ok()
            .and_then(|exe| installed_window_host(&exe)),
        desktop: std::env::var_os("HOME")
            .map(|home| crate::shell::app_stubs::default_desktop(Path::new(&home))),
    });
    let (pins, news, notification_work) = super::notifications::channels();
    super::notifications::show(
        places.host_api.clone(),
        places.user.root.join("notifications"),
        stop_signal.clone(),
        &pins,
        notification_work,
        Arc::clone(&launcher),
    );
    super::clipboard::share(places.host_api.clone(), stop_signal.clone());
    // Android that crashes is said in the Notification Center, as DSA's own news.
    {
        let news = Mutex::new(news.clone());
        let tell: Arc<dyn Fn(Notification) + Send + Sync> = Arc::new(move |notice| {
            let sent = news.lock().unwrap_or_else(|e| e.into_inner()).send(notice);
            if sent.is_err() {
                log("the notifications have ended; the user is not told that Android crashed");
            }
        });
        if let Err(why) = dsa_host_core::guest_crash::watch_in_background(
            Box::new(UnixLocalConnector {
                path: places.host_api.clone(),
            }),
            Box::new(dsa_host_unix::socket_starts::SocketStarts::new(
                places.host_api.clone(),
            )),
            format!("{BUILD} crash watch"),
            Arc::new(crate::ui_language::current),
            tell,
            Arc::new(|line: &str| log(line)),
        ) {
            log(&format!("a crash of Android will not be told: {why}"));
        }
    }
    let platform = MacPlatform {
        links: Arc::clone(&links),
        presenter: Arc::clone(&presenter),
        requests,
        launcher,
        syncing: Arc::default(),
        pins,
        host_api: places.host_api.clone(),
        news,
    };
    let mut manager = Manager::new(platform);
    // A window that opens with no frame asks the guest for its task's frame until one arrives.
    manager.watch_frames(drawn);
    let mut last_tick = Instant::now();
    // The renderer's word on its device: any change is a GPU reset, followed at once.
    let mut device_changes = client.device_changes();
    while !stop.load(Ordering::Relaxed) {
        let changes = client.device_changes();
        if changes != device_changes {
            device_changes = changes;
            manager.handle(ManagerEvent::GpuReset, Instant::now());
        }
        match received.recv_timeout(PRESENT_TICK) {
            Ok(event) => {
                // A failure in the rules must not end the window manager; the event is lost.
                let handled = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    manager.handle(event, Instant::now())
                }));
                if handled.is_err() {
                    log("an event from Android or a window could not be handled; it is skipped");
                }
            }
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        let now = Instant::now();
        presenter.tick(now);
        if now.saturating_duration_since(last_tick) >= TICK {
            last_tick = now;
            manager.tick(now);
        }
    }
    manager.finish();
    for link in links.lock().unwrap_or_else(|e| e.into_inner()).values() {
        link.close();
    }
    log("dsa-wm stopped");
    Ok(())
}

#[cfg(test)]
mod tests {
    use dsa_host_core::compositor::window_sizing::vectors::TIMING;

    #[test]
    fn nfr8_the_macos_manager_keeps_the_shared_timing() {
        assert_eq!(super::TICK, TIMING.tick);
        assert_eq!(super::super::frame_slots::PRESENT_WAIT, TIMING.present_wait);
        assert!(super::PRESENT_TICK < TIMING.present_wait);
    }
}
