//! The host's system settings, game controllers and window settings for apps, through the
//! local API over the in-memory transport.

use std::sync::{mpsc, Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::app_windows::AppWindowSettings;
use dsa_host_core::gamepads::{buttons, GamepadEvent, GamepadInfo, GamepadRumble, GamepadState};
use dsa_host_core::host_api::{
    ClientError, GamepadList, GamepadListStream, HostApiClient, HostApiService, PerUser,
    ServiceFacts, UserAndroid,
};
use dsa_host_core::host_api_conformance::RunningService;
use dsa_host_core::ime::ImeEvent;
use dsa_host_core::input::PointerEvent;
use dsa_host_core::keys::KeyEvent;
use dsa_host_core::queue::Bell;
use dsa_host_core::session::SessionState;
use dsa_host_core::settings::MemorySettings;
use dsa_host_core::system_settings::SystemSettings;
use dsa_host_core::tasks::TaskRequestError;
use dsa_transport::local::{self, LocalListener, MemoryLocalConnector, MemoryLocalListener, Peer};
use dsa_transport::{Closer, Connection, FrameSender, TransportError};

const WAIT: Duration = Duration::from_secs(10);

/// An Android that records what the host's system tells it.
#[derive(Default)]
struct Following {
    settings: Mutex<Vec<SystemSettings>>,
    gamepads: Mutex<Vec<GamepadEvent>>,
    rumble: Mutex<Vec<dsa_host_core::queue::Sender<GamepadRumble>>>,
    /// Rung after each of the above is recorded.
    told: Bell,
}

impl Following {
    fn settings(&self, count: usize) -> Vec<SystemSettings> {
        wait_for(&self.told, || self.settings.lock().unwrap().clone(), count)
    }

    fn gamepads(&self, count: usize) -> Vec<GamepadEvent> {
        wait_for(&self.told, || self.gamepads.lock().unwrap().clone(), count)
    }

    fn rumble(&self, effect: GamepadRumble) {
        self.rumble
            .lock()
            .unwrap()
            .retain(|watcher| watcher.send(effect).is_ok());
    }
}

/// What `read` gives once it holds `count` things, or at [`WAIT`] what it holds then; it is
/// read again each time `bell` rings.
fn wait_for<T>(bell: &Bell, read: impl Fn() -> Vec<T>, count: usize) -> Vec<T> {
    let deadline = Instant::now() + WAIT;
    // A ring counted after the read makes the wait return at once, so nothing is missed.
    let mut seen = 0;
    loop {
        let got = read();
        if got.len() >= count || Instant::now() > deadline {
            return got;
        }
        bell.wait_until(&mut seen, Some(deadline));
    }
}

/// Waits until `check` holds, looking again each time `bell` rings, for at most [`WAIT`].
/// Whether it held is for the test's own assertion to say.
fn wait_until(bell: &Bell, check: impl Fn() -> bool) {
    let deadline = Instant::now() + WAIT;
    let mut seen = 0;
    while !check() && Instant::now() < deadline {
        bell.wait_until(&mut seen, Some(deadline));
    }
}

impl UserAndroid for Following {
    fn state(&self) -> SessionState {
        SessionState::Active
    }
    fn last_reason(&self) -> Option<String> {
        None
    }
    fn start(&self) {}
    fn stop(&self) {}
    fn pointer(&self, _: &PointerEvent) -> Result<(), TaskRequestError> {
        Ok(())
    }
    fn key(&self, _: &KeyEvent) -> Result<(), TaskRequestError> {
        Ok(())
    }
    fn ime(&self, _: &ImeEvent) -> Result<(), TaskRequestError> {
        Ok(())
    }
    fn captured(
        &self,
        _: &dsa_host_core::input::CaptureInput,
    ) -> Result<(), dsa_host_core::tasks::TaskRequestError> {
        Ok(())
    }
    fn share_clipboard(&self, _: bool) {}
    fn host_clipboard(&self, _: String) {}
    fn watch_clipboard(&self) -> Option<dsa_host_core::queue::Receiver<String>> {
        None
    }
    fn set_system_settings(&self, settings: SystemSettings) {
        self.settings.lock().unwrap().push(settings);
        self.told.ring();
    }
    fn gamepad(&self, event: GamepadEvent) {
        self.gamepads.lock().unwrap().push(event);
        self.told.ring();
    }
    fn watch_gamepad_rumble(&self) -> Option<dsa_host_core::queue::Receiver<GamepadRumble>> {
        let (tx, rx) = dsa_host_core::queue::channel();
        self.rumble.lock().unwrap().push(tx);
        self.told.ring();
        Some(rx)
    }
}

/// [`a_watch_hears`], of the Games page's watch of the controllers.
fn the_page_hears(
    list: GamepadList,
    mut changes: GamepadListStream,
    what: &str,
    check: fn(&GamepadList) -> bool,
) -> GamepadList {
    a_watch_hears(list, move || changes.changed(), what, check)
}

/// Waits until what a watch hears satisfies `check`, starting with what it was `first` given
/// and going on with what `changed` gives, for at most [`WAIT`]; `what` says what it waits for.
fn a_watch_hears<T: std::fmt::Debug + Send + 'static>(
    first: T,
    mut changed: impl FnMut() -> Result<T, ClientError> + Send + 'static,
    what: &str,
    check: impl Fn(&T) -> bool,
) -> T {
    let (tell, told) = mpsc::channel();
    tell.send(Ok(first)).unwrap();
    // The watch itself waits as long as it takes. It ends with the service, if not before.
    thread::spawn(move || loop {
        let now = changed().map_err(|why| why.to_string());
        let ended = now.is_err();
        if tell.send(now).is_err() || ended {
            return;
        }
    });
    let deadline = Instant::now() + WAIT;
    let mut heard = None;
    loop {
        match told.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Ok(Ok(now)) if check(&now) => return now,
            Ok(Ok(now)) => heard = Some(now),
            Ok(Err(why)) => {
                panic!(
                    "the watch ended ({why}) before it heard {what}; the last it heard: {heard:?}"
                )
            }
            Err(_) => panic!("the watch never heard {what}; the last it heard: {heard:?}"),
        }
    }
}

/// What happens once, while the service sets up the next watch: when it takes the sending half
/// of the watch's connection, which it does after the request came.
type Hook = Arc<Mutex<Option<Box<dyn FnOnce() + Send>>>>;

/// What the service gets for the sending half of a user's connection when it takes it.
type Taking = Arc<dyn Fn(&Peer, Box<dyn FrameSender>) -> Box<dyn FrameSender> + Send + Sync>;

/// A listener whose connections hand out their sending halves through `taking`.
struct Hooked {
    inner: MemoryLocalListener,
    taking: Taking,
}

/// A connection of [`Hooked`].
struct HookedConnection {
    inner: Box<dyn Connection>,
    peer: Peer,
    taking: Taking,
}

/// A client that stops reading: what is sent to it waits until it reads again.
#[derive(Default)]
struct Stuck {
    waiting: std::sync::atomic::AtomicBool,
    reads: std::sync::atomic::AtomicBool,
    /// Rung after either of the above changes.
    told: Bell,
}

impl Stuck {
    /// Waits until something sent to the client waits for it.
    fn has_a_send_waiting(&self) -> bool {
        let waiting = || self.waiting.load(std::sync::atomic::Ordering::SeqCst);
        wait_until(&self.told, waiting);
        waiting()
    }

    fn reads_again(&self) {
        self.reads.store(true, std::sync::atomic::Ordering::SeqCst);
        self.told.ring();
    }
}

/// The sending half of a connection to a [`Stuck`] client.
struct ToStuck {
    inner: Box<dyn FrameSender>,
    client: Arc<Stuck>,
}

impl FrameSender for ToStuck {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        use std::sync::atomic::Ordering;
        self.client.waiting.store(true, Ordering::SeqCst);
        self.client.told.ring();
        let mut seen = 0;
        while !self.client.reads.load(Ordering::SeqCst) {
            self.client.told.wait(&mut seen);
        }
        self.inner.send(frame)
    }
}

/// Connects as the user it names.
struct As(MemoryLocalConnector, &'static str);

impl dsa_transport::Connector for As {
    fn connect(&mut self, _: Duration) -> Result<Box<dyn Connection>, TransportError> {
        self.0.connect_as(Peer {
            user: self.1.into(),
            administrator: false,
        })
    }
}

impl LocalListener for Hooked {
    fn accept(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<(Box<dyn Connection>, Peer), TransportError> {
        let (inner, peer) = self.inner.accept(timeout)?;
        let connection = HookedConnection {
            inner,
            peer: peer.clone(),
            taking: Arc::clone(&self.taking),
        };
        Ok((Box::new(connection), peer))
    }
    fn closer(&self) -> Closer {
        self.inner.closer()
    }
}

impl Connection for HookedConnection {
    fn send(&mut self, frame: &[u8]) -> Result<(), TransportError> {
        self.inner.send(frame)
    }
    fn recv(&mut self, timeout: Option<Duration>) -> Result<Vec<u8>, TransportError> {
        self.inner.recv(timeout)
    }
    fn close(&mut self) {
        self.inner.close()
    }
    fn try_clone_sender(&self) -> Option<Box<dyn FrameSender>> {
        let sender = self.inner.try_clone_sender()?;
        Some((self.taking)(&self.peer, sender))
    }
    fn closer(&self) -> Result<Closer, TransportError> {
        self.inner.closer()
    }
}

fn service(android: Arc<Following>) -> (MemoryLocalConnector, RunningService) {
    let (listener, connector) = local::pair();
    (connector, serve(Box::new(listener), android))
}

/// A service whose next watch runs what the [`Hook`] holds while it is set up.
fn hooked_service(android: Arc<Following>) -> (MemoryLocalConnector, RunningService, Hook) {
    let hook = Hook::default();
    let taken = Arc::clone(&hook);
    let (connector, service) = taking_service(
        android,
        Arc::new(move |_, sender| {
            let hook = taken.lock().unwrap().take();
            if let Some(hook) = hook {
                hook();
            }
            sender
        }),
    );
    (connector, service, hook)
}

/// A service that gets the sending halves of its connections through `taking`.
fn taking_service(
    android: Arc<Following>,
    taking: Taking,
) -> (MemoryLocalConnector, RunningService) {
    let (inner, connector) = local::pair();
    let listener = Hooked { inner, taking };
    (connector, serve(Box::new(listener), android))
}

fn serve(listener: Box<dyn LocalListener>, android: Arc<Following>) -> RunningService {
    let androids = Arc::new(PerUser::new(move |_: &str| {
        Ok(Arc::clone(&android) as Arc<dyn UserAndroid>)
    }));
    let service = HostApiService::new(androids, "test service")
        .with_settings(Arc::new(MemorySettings::default()), ServiceFacts::default());
    RunningService::start_service(listener, service)
}

fn seoul() -> SystemSettings {
    SystemSettings {
        time_zone: "Asia/Seoul".into(),
        locales: vec!["ko-KR".into(), "en-US".into()],
        regional_format: "ko-KR".into(),
        time_24_hour: true,
        first_day_of_week: 1,
        dark_mode: true,
        accent_color: 0xFF00_78D4,
        text_scale_percent: 100,
    }
}

#[test]
fn fr30_the_local_api_gives_the_users_android_their_system_settings() {
    let android = Arc::new(Following::default());
    let (mut connector, _service) = service(Arc::clone(&android));
    let mut client = HostApiClient::connect(&mut connector, "test", WAIT).unwrap();
    client.set_system_settings(&seoul()).unwrap();
    // A value Android could not take is left out on the way.
    let odd = SystemSettings {
        time_zone: "../zoneinfo".into(),
        ..seoul()
    };
    client.set_system_settings(&odd).unwrap();
    assert_eq!(
        android.settings(2),
        vec![
            seoul(),
            SystemSettings {
                time_zone: String::new(),
                ..seoul()
            }
        ]
    );
}

fn pad() -> GamepadInfo {
    GamepadInfo {
        pad_id: 0,
        name: "Xbox Controller".into(),
        vendor_id: 0x045e,
        product_id: 0x028e,
        rumble: true,
    }
}

#[test]
fn fr30_the_local_api_carries_controllers_and_their_rumble_and_ends_them_with_the_connection() {
    let android = Arc::new(Following::default());
    let (mut connector, _service) = service(Arc::clone(&android));
    let client = HostApiClient::connect(&mut connector, "test", WAIT).unwrap();
    let mut stream = client.watch_gamepads().unwrap();
    let state = GamepadState {
        pad_id: 0,
        buttons: buttons::Y | buttons::START,
        left_x: 300,
        left_y: -32768,
        right_x: 32767,
        right_y: 0,
        left_trigger: 128,
        right_trigger: 255,
    };
    stream.send(&GamepadEvent::Connected(pad())).unwrap();
    stream.send(&GamepadEvent::State(state)).unwrap();
    assert_eq!(
        android.gamepads(2),
        vec![GamepadEvent::Connected(pad()), GamepadEvent::State(state)]
    );

    let effect = GamepadRumble {
        pad_id: 0,
        strong: 65535,
        weak: 20000,
        duration_ms: 500,
    };
    android.rumble(effect);
    // A rumble for a controller this connection does not carry is not its to play.
    android.rumble(GamepadRumble {
        pad_id: 9,
        ..effect
    });
    assert_eq!(stream.next(WAIT).unwrap(), Some(effect));
    assert_eq!(stream.next(Duration::from_millis(200)).unwrap(), None);

    // The window manager that read the controller goes away: so does the controller.
    drop(stream);
    assert_eq!(
        android.gamepads(3)[2],
        GamepadEvent::Disconnected { pad_id: 0 }
    );
}

#[test]
fn fr30_window_settings_for_an_app_are_kept_and_reset_through_the_local_api() {
    let android = Arc::new(Following::default());
    let (mut connector, _service) = service(Arc::clone(&android));
    let mut client = HostApiClient::connect(&mut connector, "test", WAIT).unwrap();
    assert!(client.app_window_settings().unwrap().is_empty());
    let notes = AppWindowSettings {
        package_name: "com.example.notes".into(),
        fixed_size: true,
        start_size_dp: Some((400, 700)),
        // The DPI scaling choice crosses the local API and is stored with the rest.
        dpi_scaling: dsa_host_core::app_windows::DpiScaling::System,
        ..AppWindowSettings::default()
    };
    assert_eq!(
        client.set_app_window_settings(&notes).unwrap(),
        vec![notes.clone()]
    );
    assert_eq!(client.app_window_settings().unwrap(), vec![notes.clone()]);
    match client.set_app_window_settings(&AppWindowSettings {
        start_size_dp: Some((10, 10)),
        ..notes.clone()
    }) {
        Err(ClientError::Service { detail, .. }) => {
            assert!(detail.contains("start size"), "{detail}")
        }
        other => panic!("expected the size to be refused, got {other:?}"),
    }
    let reset = AppWindowSettings {
        package_name: notes.package_name.clone(),
        ..AppWindowSettings::default()
    };
    assert!(client.set_app_window_settings(&reset).unwrap().is_empty());
}

#[test]
fn fr30_the_below_title_bar_switch_crosses_the_local_api() {
    let android = Arc::new(Following::default());
    let (mut connector, _service) = service(Arc::clone(&android));
    let mut client = HostApiClient::connect(&mut connector, "test", WAIT).unwrap();
    let player = AppWindowSettings {
        package_name: "com.example.player".into(),
        below_title_bar: Some(true),
        ..AppWindowSettings::default()
    };
    // Turned on, the switch alone is an entry, stored and read back.
    assert_eq!(
        client.set_app_window_settings(&player).unwrap(),
        vec![player.clone()]
    );
    assert_eq!(client.app_window_settings().unwrap(), vec![player.clone()]);
    assert_eq!(
        dsa_host_core::app_windows::below_title_bar_packages(
            &client.app_window_settings().unwrap()
        ),
        vec!["com.example.player".to_string()]
    );
    // Turned off, the app is back at the defaults and its entry is gone.
    let off = AppWindowSettings {
        below_title_bar: None,
        ..player
    };
    assert!(client.set_app_window_settings(&off).unwrap().is_empty());
}

#[test]
fn fr30_the_title_bar_contract_switch_crosses_the_local_api() {
    use dsa_host_core::app_windows::title_bar_contract_packages;
    let android = Arc::new(Following::default());
    let (mut connector, _service) = service(Arc::clone(&android));
    let mut client = HostApiClient::connect(&mut connector, "test", WAIT).unwrap();
    // Off for Firefox, which the built-in list has on, is the user's choice: an entry, stored
    // and read back, and Firefox leaves the list the guest hears.
    let firefox = AppWindowSettings {
        package_name: "org.mozilla.firefox".into(),
        title_bar_contract: Some(false),
        ..AppWindowSettings::default()
    };
    assert_eq!(
        client.set_app_window_settings(&firefox).unwrap(),
        vec![firefox.clone()]
    );
    assert_eq!(client.app_window_settings().unwrap(), vec![firefox.clone()]);
    assert!(title_bar_contract_packages(&client.app_window_settings().unwrap()).is_empty());
    // On for another browser is an entry of its own too.
    let browser = AppWindowSettings {
        package_name: "org.example.browser".into(),
        title_bar_contract: Some(true),
        ..AppWindowSettings::default()
    };
    client.set_app_window_settings(&browser).unwrap();
    assert_eq!(
        title_bar_contract_packages(&client.app_window_settings().unwrap()),
        vec!["org.example.browser".to_string()]
    );
    // Back to the list's choice, Firefox has no entry and is on again.
    let back = AppWindowSettings {
        title_bar_contract: None,
        ..firefox
    };
    assert_eq!(
        client.set_app_window_settings(&back).unwrap(),
        vec![browser]
    );
    assert_eq!(
        title_bar_contract_packages(&client.app_window_settings().unwrap()),
        vec![
            "org.example.browser".to_string(),
            "org.mozilla.firefox".to_string()
        ]
    );
}

#[test]
fn fr30_an_apps_full_screen_choice_and_the_default_cross_the_local_api() {
    use dsa_host_core::app_windows::{FullScreenDefaults, FullScreenPlace};
    let android = Arc::new(Following::default());
    let (mut connector, _service) = service(Arc::clone(&android));
    let mut client = HostApiClient::connect(&mut connector, "test", WAIT).unwrap();
    // Without a choice, a clear request fills the screen and bars hidden alone stays inside.
    let fresh = client.app_windows().unwrap();
    assert_eq!(fresh.defaults, FullScreenDefaults::default());
    let video = AppWindowSettings {
        package_name: "com.example.video".into(),
        fullscreen: FullScreenPlace::Window,
        immersive: FullScreenPlace::Screen,
        top_edge_reveal: Some(true),
        ..AppWindowSettings::default()
    };
    assert_eq!(
        client.set_app_window_settings(&video).unwrap(),
        vec![video.clone()]
    );
    // The default for every app is a setting of its own, which the window manager reads with
    // the apps' choices.
    let mut settings = client.settings().unwrap().settings;
    settings.app_full_screen = FullScreenDefaults {
        fullscreen: FullScreenPlace::Window,
        immersive: FullScreenPlace::Window,
        top_edge_reveal: true,
    };
    let changed = client.set_settings(&settings).unwrap();
    assert_eq!(changed.settings.app_full_screen, settings.app_full_screen);
    let windows = client.app_windows().unwrap();
    assert_eq!(windows.apps, vec![video]);
    assert_eq!(windows.defaults, settings.app_full_screen);
}

/// Host settings a test changes, as the user would in the host's settings. Its wait has no
/// time limit: it ends on a change or on its waker, and counts both.
#[derive(Clone, Default)]
struct FakeHostSettings {
    now: Arc<Mutex<SystemSettings>>,
    word: Arc<(Mutex<Word>, std::sync::Condvar)>,
    reads: Arc<std::sync::atomic::AtomicUsize>,
    /// Rung after each read, as each wait begins and as a wait goes to sleep.
    looked: Bell,
}

#[derive(Default)]
struct Word {
    changed: bool,
    woken: bool,
    waits: usize,
    /// The waker was used this many times.
    wakes: usize,
    /// A wait sleeps now, with no word of a change and no waker waiting for it.
    asleep: bool,
}

impl FakeHostSettings {
    fn change(&self, settings: SystemSettings) {
        *self.now.lock().unwrap() = settings;
        let (word, heard) = &*self.word;
        word.lock().unwrap().changed = true;
        heard.notify_all();
    }

    fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn waits(&self) -> usize {
        self.word.0.lock().unwrap().waits
    }

    /// Whether the follower sleeps on the source after its waker was used: the service's
    /// watch began and woke it, and it went back to sleep with nothing left to hear.
    fn asleep_after_a_wake(&self) -> bool {
        let word = self.word.0.lock().unwrap();
        word.asleep && word.wakes > 0
    }
}

impl dsa_host_core::system_settings::SystemSettingsSource for FakeHostSettings {
    fn read(&mut self) -> SystemSettings {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let now = self.now.lock().unwrap().clone();
        self.looked.ring();
        now
    }
    fn wait_for_change(&mut self) -> bool {
        let (word, heard) = &*self.word;
        let mut word = word.lock().unwrap();
        word.waits += 1;
        self.looked.ring();
        while !word.changed && !word.woken {
            word.asleep = true;
            self.looked.ring();
            word = heard.wait(word).unwrap();
            word.asleep = false;
        }
        word.woken = false;
        std::mem::take(&mut word.changed)
    }
    fn waker(&self) -> dsa_transport::Closer {
        let word = Arc::clone(&self.word);
        dsa_transport::Closer::new(move || {
            let (word, heard) = &*word;
            let mut word = word.lock().unwrap();
            word.woken = true;
            word.wakes += 1;
            heard.notify_all();
        })
    }
}

/// Follows `host` into the service behind `connector` on a thread, until `stop`, with `log`
/// getting the lines.
fn follow(
    host: &FakeHostSettings,
    connector: MemoryLocalConnector,
    stop: &dsa_transport::Stop,
    log: Arc<Mutex<Vec<String>>>,
) -> thread::JoinHandle<()> {
    let (mut source, stop) = (host.clone(), stop.clone());
    thread::spawn(move || {
        dsa_host_core::system_settings::follow(
            Box::new(connector),
            "test",
            &mut source,
            Box::new(dsa_host_core::follower::NoStarts),
            &stop,
            &move |line: &str| log.lock().unwrap().push(line.to_string()),
        )
    })
}

#[test]
fn fr30_a_change_to_the_hosts_settings_reaches_android() {
    let android = Arc::new(Following::default());
    let (connector, _service) = service(Arc::clone(&android));
    let host = FakeHostSettings::default();
    host.change(seoul());
    let stop = dsa_transport::Stop::new();
    let follower = follow(&host, connector, &stop, Arc::default());
    assert_eq!(android.settings(1)[0], seoul());
    // The user turns the host's dark mode off and picks another accent color.
    let light = SystemSettings {
        dark_mode: false,
        accent_color: 0xFFE8_1123,
        ..seoul()
    };
    host.change(light.clone());
    assert_eq!(android.settings(2)[1], light);
    stop.stop();
    follower.join().unwrap();
}

#[test]
fn nfr3_the_settings_follower_waits_on_the_sources_word_and_nothing_else() {
    let android = Arc::new(Following::default());
    let (connector, _service) = service(Arc::clone(&android));
    let host = FakeHostSettings::default();
    host.change(seoul());
    let stop = dsa_transport::Stop::new();
    let lines = Arc::new(Mutex::new(Vec::<String>::new()));
    let follower = follow(&host, connector, &stop, Arc::clone(&lines));
    assert_eq!(android.settings(1)[0], seoul());
    // Settled: the follower waits on the source, and nothing wakes it while nothing changes.
    // Settled means asleep after the service's watch woke it to send the settings: the change
    // made before it started and that wake are each heard by a wait of their own, and the
    // settings reach Android before the follower goes back to its wait, so neither the send
    // nor a wait begun before it says the follower sleeps.
    wait_until(&host.looked, || host.asleep_after_a_wake());
    assert!(
        host.asleep_after_a_wake(),
        "the source was never waited on after the settings were sent"
    );
    let (reads, waits) = (host.reads(), host.waits());
    thread::sleep(Duration::from_millis(600));
    assert_eq!(host.reads(), reads, "read again without word of a change");
    assert_eq!(host.waits(), waits, "woke without word of a change");
    assert_eq!(android.settings(1).len(), 1, "sent again without a change");

    // Word of a change that changed nothing is read, and neither sent nor logged.
    host.change(seoul());
    wait_until(&host.looked, || host.reads() != reads);
    assert_ne!(host.reads(), reads, "the word of a change was not read");
    thread::sleep(Duration::from_millis(100));
    assert_eq!(
        android.settings(1).len(),
        1,
        "unchanged settings were sent again"
    );
    let follows = |lines: &[String]| {
        lines
            .iter()
            .filter(|l| l.contains("Android follows"))
            .count()
    };
    assert_eq!(follows(&lines.lock().unwrap()), 1);

    // The stop ends the wait at once.
    let stopped = Instant::now();
    stop.stop();
    follower.join().unwrap();
    assert!(stopped.elapsed() < Duration::from_millis(500));
}

#[test]
fn fr26_the_settings_source_is_waited_on_while_the_service_is_out_of_reach() {
    // No service listens: every connection is refused, and the follower waits for a start.
    let (listener, connector) = local::pair();
    drop(listener);
    let host = FakeHostSettings::default();
    let stop = dsa_transport::Stop::new();
    let follower = follow(&host, connector, &stop, Arc::default());
    // The source (on Windows, the window that hears display changes) is waited on, and so
    // answered, while the service is away.
    wait_until(&host.looked, || host.waits() > 0);
    assert!(
        host.waits() > 0,
        "the source was not waited on while the service was out of reach"
    );
    stop.stop();
    follower.join().unwrap();
}

/// Controllers a test plugs in, presses and unplugs, how often they were read, and the rumble
/// they were given.
#[derive(Clone, Default)]
struct FakePads {
    now: Arc<Mutex<Vec<(GamepadInfo, GamepadState)>>>,
    motors: Arc<Mutex<Vec<(u32, u16, u16)>>>,
    reads: Arc<std::sync::atomic::AtomicUsize>,
    /// The battery the controller has now, which a read sees only when told to read it.
    battery: Arc<Mutex<Option<u8>>>,
    /// The battery the last read of it saw, and whether the next read reads it again.
    battery_read: Option<Option<u8>>,
    battery_due: bool,
    /// What was asked of the controllers, in order: a word that a battery may have changed,
    /// and each read.
    looks: Arc<Mutex<Vec<Look>>>,
    /// Rung after each of `looks`, and after the motors are run.
    looked: dsa_host_core::queue::Bell,
}

/// One thing asked of [`FakePads`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Look {
    /// The host heard that a battery may have changed (`GamepadSource::battery`).
    Battery,
    /// The controllers were read.
    Read,
}

impl FakePads {
    fn reads(&self) -> usize {
        self.reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    fn look(&self, look: Look) {
        self.looks.lock().unwrap().push(look);
        self.looked.ring();
    }

    /// Waits until the host has heard that a battery may have changed and has read the
    /// controllers after that. The carrier passes that word on each time it connects to the
    /// service, which is whenever the carrier gets there. Its read follows at once when a
    /// controller is known to be connected; when none is known yet, the word reads nothing, and
    /// the next read is the one for the controller's arrival. Either way, once a read follows
    /// the word, the word has nothing left to read.
    fn battery_heard(&self) {
        let deadline = Instant::now() + WAIT;
        let mut seen = 0;
        loop {
            let looks = self.looks.lock().unwrap().clone();
            let heard = looks.iter().position(|look| *look == Look::Battery);
            if heard.is_some_and(|at| looks[at..].contains(&Look::Read)) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "the host never heard of the batteries and read the controllers after it: \
                 {looks:?}"
            );
            self.looked.wait_until(&mut seen, Some(deadline));
        }
    }
}

impl dsa_host_core::gamepads::GamepadSource for FakePads {
    fn read(&mut self) -> Vec<(GamepadInfo, GamepadState)> {
        self.reads.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        let now = self.now.lock().unwrap().clone();
        self.look(Look::Read);
        now
    }
    fn rumble(&mut self, pad_id: u32, strong: u16, weak: u16) {
        self.motors.lock().unwrap().push((pad_id, strong, weak));
        self.looked.ring();
    }
    fn details(&mut self, info: &GamepadInfo) -> dsa_host_core::gamepads::GamepadDetails {
        if self.battery_due || self.battery_read.is_none() {
            self.battery_read = Some(*self.battery.lock().unwrap());
            self.battery_due = false;
        }
        dsa_host_core::gamepads::GamepadDetails {
            battery_percent: self.battery_read.flatten(),
            ..dsa_host_core::gamepads::GamepadDetails::of(info)
        }
    }
    fn battery(&mut self) {
        self.battery_due = true;
        self.look(Look::Battery);
    }
}

/// A host that reads `pads` when it hears of them, as Windows does: `hear` reads them on the
/// test's word (`input_heard` says whether the host hears each input), and `follow_events`
/// carries what it read to the service and runs the motors.
struct HeardPads {
    ear: dsa_host_core::gamepads::PadEar,
    signals: dsa_host_core::gamepads::PadSignals,
    stop: dsa_transport::Stop,
    threads: Vec<thread::JoinHandle<()>>,
}

impl HeardPads {
    fn start(pads: &FakePads, connector: &MemoryLocalConnector, input_heard: bool) -> HeardPads {
        use dsa_host_core::gamepads::{follow_events, hear, pad_ear, pad_signals};
        let (signals, waits) = pad_signals();
        let (ear, heard) = pad_ear();
        let waits = waits.tell_looks(ear.clone());
        let stop = dsa_transport::Stop::new();
        let reader = {
            let (mut source, signals, stop) = (pads.clone(), signals.clone(), stop.clone());
            thread::spawn(move || hear(&mut source, heard, input_heard, &signals, &stop))
        };
        let carrier = {
            let (motors, ran, stop, connector) = (
                Arc::clone(&pads.motors),
                pads.looked.clone(),
                stop.clone(),
                connector.clone(),
            );
            thread::spawn(move || {
                let mut connect =
                    move || -> Box<dyn dsa_transport::Connector> { Box::new(connector.clone()) };
                follow_events(
                    &mut connect,
                    &mut dsa_host_core::follower::NoStarts,
                    "test",
                    waits,
                    &stop,
                    &mut |pad_id, strong, weak| {
                        motors.lock().unwrap().push((pad_id, strong, weak));
                        ran.ring();
                    },
                    &|_: &str| {},
                );
            })
        };
        HeardPads {
            ear,
            signals,
            stop,
            threads: vec![reader, carrier],
        }
    }

    fn end(self) {
        self.stop.stop();
        for thread in self.threads {
            thread.join().unwrap();
        }
    }
}

#[test]
fn fr30_a_controllers_state_reaches_android_with_the_same_values_while_a_window_is_in_front() {
    let android = Arc::new(Following::default());
    let (connector, _service) = service(Arc::clone(&android));
    let pads = FakePads::default();
    let pressed = GamepadState {
        pad_id: 0,
        buttons: buttons::A | buttons::RIGHT_SHOULDER,
        left_x: -32768,
        left_y: 1200,
        right_x: 0,
        right_y: 32767,
        left_trigger: 0,
        right_trigger: 255,
    };
    pads.now.lock().unwrap().push((pad(), pressed));
    let host = HeardPads::start(&pads, &connector, true);
    host.ear.arrived();
    // With no window of Android in front, the controller is there but nothing is held.
    assert_eq!(
        android.gamepads(2),
        vec![
            GamepadEvent::Connected(pad()),
            GamepadEvent::State(GamepadState {
                pad_id: 0,
                ..GamepadState::default()
            })
        ]
    );
    host.signals.active(true);
    assert_eq!(android.gamepads(3)[2], GamepadEvent::State(pressed));

    // A game rumbles the controller for a moment; the motors stop when it is over.
    wait_for(&android.told, || android.rumble.lock().unwrap().clone(), 1);
    android.rumble(GamepadRumble {
        pad_id: 0,
        strong: 50000,
        weak: 3000,
        duration_ms: 50,
    });
    let motors = wait_for(&pads.looked, || pads.motors.lock().unwrap().clone(), 2);
    assert_eq!(motors, vec![(0, 50000, 3000), (0, 0, 0)]);

    // The controller is unplugged.
    pads.now.lock().unwrap().clear();
    host.ear.arrived();
    assert_eq!(
        android.gamepads(4)[3],
        GamepadEvent::Disconnected { pad_id: 0 }
    );
    host.end();
}

#[test]
fn fr44_a_controller_taken_away_on_the_games_page_leaves_android_and_comes_back_when_given() {
    let android = Arc::new(Following::default());
    let (connector, _service) = service(Arc::clone(&android));
    let pads = FakePads::default();
    let held = GamepadState {
        pad_id: 0,
        buttons: buttons::B | buttons::DPAD_DOWN,
        left_x: 1234,
        left_y: -32768,
        right_x: 32767,
        right_y: 7,
        left_trigger: 200,
        right_trigger: 0,
    };
    pads.now.lock().unwrap().push((pad(), held));
    let host = HeardPads::start(&pads, &connector, true);
    host.signals.active(true);
    host.ear.arrived();
    assert_eq!(android.gamepads(1)[0], GamepadEvent::Connected(pad()));

    // The Games page lists it, with its live state as the controller reports it: the page's
    // watch of the list says when the window manager's report reaches the service.
    let mut page = connector.clone();
    let (list, changes) = HostApiClient::connect(&mut connector.clone(), "settings", WAIT)
        .unwrap()
        .watch_gamepad_list()
        .unwrap();
    let list = the_page_hears(list, changes, "of the controller", |list| {
        !list.controllers.is_empty()
    })
    .controllers;
    assert!(list[0].android);
    assert_eq!(list[0].details.key, "pad:0");
    assert_eq!(list[0].state, held);

    // Taken away: Android hears it go, and the choice is kept.
    let mut client = HostApiClient::connect(&mut page, "settings", WAIT).unwrap();
    let after = client.set_gamepad_android("pad:0", false).unwrap();
    assert!(!after.controllers[0].android);
    let events = wait_for(
        &android.told,
        || {
            let events = android.gamepads.lock().unwrap().clone();
            if events.contains(&GamepadEvent::Disconnected { pad_id: 0 }) {
                events
            } else {
                Vec::new()
            }
        },
        1,
    );
    assert!(events.contains(&GamepadEvent::Disconnected { pad_id: 0 }));
    assert!(!client.gamepads().unwrap().controllers[0].android);

    // Given back: it is connected again.
    client.set_gamepad_android("pad:0", true).unwrap();
    let count = events.len();
    let again = wait_for(
        &android.told,
        || {
            let events = android.gamepads.lock().unwrap().clone();
            if events[count..].contains(&GamepadEvent::Connected(pad())) {
                events
            } else {
                Vec::new()
            }
        },
        1,
    );
    assert!(again[count..].contains(&GamepadEvent::Connected(pad())));

    // The test rumble runs the controller's motors for a moment.
    client
        .test_gamepad_rumble("pad:0", 40000, 9000, 50)
        .unwrap();
    let motors = wait_for(&pads.looked, || pads.motors.lock().unwrap().clone(), 2);
    assert_eq!(motors, vec![(0, 40000, 9000), (0, 0, 0)]);

    // With no window manager, the page lists nothing and says so: its watch of the list
    // hears the window manager go.
    let (list, changes) = HostApiClient::connect(&mut connector.clone(), "settings", WAIT)
        .unwrap()
        .watch_gamepad_list()
        .unwrap();
    host.end();
    let gone = the_page_hears(list, changes, "the window manager go", |list| !list.watched);
    assert!(gone.controllers.is_empty());
    assert!(client.test_gamepad_rumble("pad:0", 1, 1, 10).is_err());
}

#[test]
fn fr44_key_maps_are_kept_by_the_service_and_a_bad_one_is_refused() {
    use dsa_host_core::key_map::{ControlKind, KeyControl, KeyMap};
    let android = Arc::new(Following::default());
    let (mut connector, _service) = service(android);
    let mut client = HostApiClient::connect(&mut connector, "settings", WAIT).unwrap();
    assert!(client.key_maps().unwrap().is_empty());
    let map = KeyMap {
        package_name: "com.example.game".into(),
        on: true,
        controls: vec![KeyControl {
            keys: vec![dsa_host_core::keys::keycode::SPACE],
            ..KeyControl::new(ControlKind::Tap, 0.75, 0.5)
        }],
    };
    assert_eq!(client.set_key_map(&map).unwrap(), vec![map.clone()]);
    let mut again = HostApiClient::connect(&mut connector, "settings", WAIT).unwrap();
    assert_eq!(again.key_maps().unwrap(), vec![map.clone()]);
    let mut outside = map.clone();
    outside.controls[0].x = 3.0;
    assert!(again.set_key_map(&outside).is_err());
    // Off and empty: the map goes.
    assert!(again
        .set_key_map(&KeyMap::empty("com.example.game"))
        .unwrap()
        .is_empty());
}

#[test]
fn fr44_a_control_without_a_key_is_refused_and_one_kept_before_is_left_out() {
    use dsa_host_core::games::GameSettings;
    use dsa_host_core::key_map::{ControlKind, KeyControl, KeyMap};
    use dsa_host_core::settings::SettingsStore;
    let space = KeyControl {
        keys: vec![dsa_host_core::keys::keycode::SPACE],
        ..KeyControl::new(ControlKind::Tap, 0.75, 0.5)
    };
    let keyless = KeyControl::new(ControlKind::Hold, 0.25, 0.5);
    let with_keyless = KeyMap {
        package_name: "com.example.game".into(),
        on: true,
        controls: vec![space.clone(), keyless],
    };
    // A map kept before such controls were refused, with a control whose mark shows "?".
    let store = Arc::new(MemorySettings::default());
    store
        .set_games(
            "test",
            &GameSettings {
                key_maps: vec![with_keyless.clone()],
                ..GameSettings::default()
            },
        )
        .unwrap();
    let (listener, mut connector) = local::pair();
    let android = Arc::new(Following::default());
    let androids = Arc::new(PerUser::new(move |_: &str| {
        Ok(Arc::clone(&android) as Arc<dyn UserAndroid>)
    }));
    let service = HostApiService::new(androids, "test service").with_settings(
        Arc::clone(&store) as Arc<dyn SettingsStore>,
        ServiceFacts::default(),
    );
    let _service = RunningService::start_service(Box::new(listener), service);
    let mut client = HostApiClient::connect(&mut connector, "settings", WAIT).unwrap();
    // Read, it is left out, and the settings are kept without it.
    let kept = KeyMap {
        controls: vec![space],
        ..with_keyless.clone()
    };
    assert_eq!(client.key_maps().unwrap(), vec![kept.clone()]);
    assert_eq!(store.games("test").unwrap().key_maps, vec![kept]);
    // Sent, it is refused.
    assert!(client.set_key_map(&with_keyless).is_err());
}

#[test]
fn fr44_a_window_that_watches_the_key_maps_hears_each_change_at_once() {
    use dsa_host_core::key_map::{ControlKind, KeyControl, KeyMap};
    let android = Arc::new(Following::default());
    let (mut connector, _service) = service(android);
    let watcher = HostApiClient::connect(&mut connector, "dsa-app-window key map", WAIT).unwrap();
    let (now, mut changes) = watcher.watch_key_maps().unwrap();
    assert!(now.is_empty());
    let map = KeyMap {
        package_name: "com.example.game".into(),
        on: false,
        controls: vec![KeyControl {
            keys: vec![dsa_host_core::keys::keycode::SPACE],
            ..KeyControl::new(ControlKind::Tap, 0.5, 0.5)
        }],
    };
    let mut settings = HostApiClient::connect(&mut connector, "settings", WAIT).unwrap();
    settings.set_key_map(&map).unwrap();
    assert_eq!(changes.changed().unwrap(), vec![map.clone()]);
    let on = KeyMap {
        on: true,
        ..map.clone()
    };
    settings.set_key_map(&on).unwrap();
    assert_eq!(changes.changed().unwrap(), vec![on.clone()]);
    // A watch that ended takes nothing from the next change.
    drop(changes);
    assert_eq!(settings.set_key_map(&map).unwrap(), vec![map]);
}

#[test]
fn fr44_a_games_page_that_opens_as_the_window_manager_goes_hears_it_go() {
    let android = Arc::new(Following::default());
    let (mut connector, _service, hook) = hooked_service(Arc::clone(&android));
    let mut stream = HostApiClient::connect(&mut connector, "window manager", WAIT)
        .unwrap()
        .watch_gamepads()
        .unwrap();
    stream.send(&GamepadEvent::Connected(pad())).unwrap();
    assert_eq!(android.gamepads(1), vec![GamepadEvent::Connected(pad())]);

    // The window manager goes while the service sets up the page's watch. Its controllers
    // leave Android last, after the page was to be told.
    *hook.lock().unwrap() = Some({
        let android = Arc::clone(&android);
        Box::new(move || {
            drop(stream);
            android.gamepads(2);
        })
    });
    let (list, changes) = HostApiClient::connect(&mut connector, "settings", WAIT)
        .unwrap()
        .watch_gamepad_list()
        .unwrap();
    assert_eq!(
        android.gamepads(2)[1],
        GamepadEvent::Disconnected { pad_id: 0 }
    );
    the_page_hears(list, changes, "the window manager go", |list| !list.watched);
}

#[test]
fn fr44_a_window_that_watches_the_key_maps_as_one_changes_hears_the_change() {
    use dsa_host_core::key_map::{ControlKind, KeyControl, KeyMap};
    let android = Arc::new(Following::default());
    let (mut connector, _service, hook) = hooked_service(android);
    let map = KeyMap {
        package_name: "com.example.game".into(),
        on: true,
        controls: vec![KeyControl {
            keys: vec![dsa_host_core::keys::keycode::SPACE],
            ..KeyControl::new(ControlKind::Tap, 0.5, 0.5)
        }],
    };
    let mut settings = HostApiClient::connect(&mut connector, "settings", WAIT).unwrap();
    // The user changes a map while the service sets up the window's watch.
    *hook.lock().unwrap() = Some({
        let map = map.clone();
        Box::new(move || {
            settings.set_key_map(&map).unwrap();
        })
    });
    let (maps, mut changes) =
        HostApiClient::connect(&mut connector, "dsa-app-window key map", WAIT)
            .unwrap()
            .watch_key_maps()
            .unwrap();
    let heard = a_watch_hears(
        maps,
        move || changes.changed(),
        "of the new map",
        |maps| !maps.is_empty(),
    );
    assert_eq!(heard, vec![map]);
}

#[test]
fn fr44_a_window_that_does_not_read_holds_up_no_other_user_and_no_change() {
    use dsa_host_core::key_map::{ControlKind, KeyControl, KeyMap};
    let stuck = Arc::new(Stuck::default());
    let client = Arc::clone(&stuck);
    let (connector, _service) = taking_service(
        Arc::default(),
        Arc::new(move |peer, inner| match peer.user.as_str() {
            "alice" => Box::new(ToStuck {
                inner,
                client: Arc::clone(&client),
            }),
            _ => inner,
        }),
    );
    let connect =
        |user| HostApiClient::connect(&mut As(connector.clone(), user), "test", WAIT).unwrap();
    let map = |package: &str| KeyMap {
        package_name: package.into(),
        on: true,
        controls: vec![KeyControl {
            keys: vec![dsa_host_core::keys::keycode::SPACE],
            ..KeyControl::new(ControlKind::Tap, 0.5, 0.5)
        }],
    };

    // A window of Alice's watches her key maps and reads nothing more. Her change is kept all
    // the same.
    let (maps, mut changes) = connect("alice").watch_key_maps().unwrap();
    let mut alice = connect("alice");
    alice.set_key_map(&map("com.example.first")).unwrap();
    assert!(stuck.has_a_send_waiting(), "nothing was sent to the window");

    // Bob watches his, changes one, hears it and leaves, while that send still waits.
    let (bobs_maps, mut bobs) = connect("bob").watch_key_maps().unwrap();
    connect("bob")
        .set_key_map(&map("com.example.bobs"))
        .unwrap();
    let heard = a_watch_hears(
        bobs_maps,
        move || bobs.changed(),
        "of Bob's map",
        |maps| !maps.is_empty(),
    );
    assert_eq!(heard, vec![map("com.example.bobs")]);

    // So do another change and another watch of Alice's own.
    let kept = alice.set_key_map(&map("com.example.second")).unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!(connect("alice").watch_key_maps().unwrap().0, kept);

    // The window reads again, and the last it hears is the latest.
    stuck.reads_again();
    let heard = a_watch_hears(
        maps,
        move || changes.changed(),
        "of both maps",
        |maps| maps.len() == 2,
    );
    assert_eq!(heard, kept);
}

#[test]
fn fr44_the_games_page_hears_each_change_to_the_controllers_without_asking_again() {
    use dsa_host_core::gamepads::{GamepadDetails, GamepadLink, GamepadReport};
    let android = Arc::new(Following::default());
    let (mut connector, _service) = service(Arc::clone(&android));
    let page = HostApiClient::connect(&mut connector, "settings", WAIT).unwrap();
    let (now, mut changes) = page.watch_gamepad_list().unwrap();
    assert!(!now.watched && now.controllers.is_empty());

    // A window manager starts reading the controllers: the page hears it.
    let mut stream = HostApiClient::connect(&mut connector, "window manager", WAIT)
        .unwrap()
        .watch_gamepads()
        .unwrap();
    let joined = changes.changed().unwrap();
    assert!(joined.watched && joined.controllers.is_empty());

    // It tells of a controller plugged in over Bluetooth, with a button held.
    let report = GamepadReport {
        info: pad(),
        details: GamepadDetails {
            key: "bluetooth:aa:bb:cc:dd:ee:ff".into(),
            interface_name: "evdev".into(),
            link: GamepadLink::Bluetooth,
            battery_percent: Some(80),
        },
        android: true,
        state: GamepadState {
            pad_id: 0,
            buttons: buttons::A,
            ..GamepadState::default()
        },
    };
    stream.report(std::slice::from_ref(&report)).unwrap();
    let listed = changes.changed().unwrap();
    assert_eq!(listed.controllers.len(), 1);
    assert_eq!(listed.controllers[0].details, report.details);
    assert_eq!(listed.controllers[0].state.buttons, buttons::A);
    assert!(listed.controllers[0].android);

    // The user keeps it away from Android: the page hears the choice.
    HostApiClient::connect(&mut connector, "settings", WAIT)
        .unwrap()
        .set_gamepad_android("bluetooth:aa:bb:cc:dd:ee:ff", false)
        .unwrap();
    assert!(!changes.changed().unwrap().controllers[0].android);

    // The window manager goes: the page hears that nothing reads the controllers now.
    drop(stream);
    let gone = changes.changed().unwrap();
    assert!(!gone.watched && gone.controllers.is_empty());
}

#[test]
fn fr44_controllers_a_host_hears_reach_android_and_the_carrier_ends_when_stopped() {
    use dsa_host_core::gamepads::{follow_events, pad_signals, GamepadDetails};
    let android = Arc::new(Following::default());
    let (connector, _service) = service(Arc::clone(&android));
    let (signals, waits) = pad_signals();
    let stop = dsa_transport::Stop::new();
    let carrier = {
        let stop = stop.clone();
        thread::spawn(move || {
            let mut connect =
                move || -> Box<dyn dsa_transport::Connector> { Box::new(connector.clone()) };
            follow_events(
                &mut connect,
                &mut dsa_host_core::follower::NoStarts,
                "test",
                waits,
                &stop,
                &mut |_, _, _| {},
                &|_: &str| {},
            );
        })
    };
    // A window of Android is in front, and a controller is plugged in: the platform says so,
    // and Android hears it come.
    signals.active(true);
    signals.pads(vec![(
        pad(),
        GamepadState::default(),
        GamepadDetails::of(&pad()),
    )]);
    // Its state follows the connection, as for every controller that comes: nothing held.
    let idle = GamepadEvent::State(GamepadState {
        pad_id: 0,
        ..GamepadState::default()
    });
    assert_eq!(
        android.gamepads(2),
        vec![GamepadEvent::Connected(pad()), idle.clone()]
    );
    // It is unplugged: Android hears it go.
    signals.pads(Vec::new());
    assert_eq!(
        android.gamepads(3),
        vec![
            GamepadEvent::Connected(pad()),
            idle,
            GamepadEvent::Disconnected { pad_id: 0 }
        ]
    );
    // The owner stops the carrier: it ends at once, with nothing to wait for.
    stop.stop();
    carrier.join().unwrap();
}

/// How long a test watches for something that must not happen.
const QUIET: Duration = Duration::from_millis(300);

/// A service that is away while `away` is set: each try to connect counts in `tries`, and
/// fails while it is away.
#[derive(Clone)]
struct AwayWhile {
    connector: MemoryLocalConnector,
    away: Arc<std::sync::atomic::AtomicBool>,
    tries: Arc<std::sync::atomic::AtomicUsize>,
    /// Rung after each try is counted.
    tried: Bell,
}

impl dsa_transport::Connector for AwayWhile {
    fn connect(
        &mut self,
        timeout: Duration,
    ) -> Result<Box<dyn dsa_transport::Connection>, dsa_transport::TransportError> {
        use std::sync::atomic::Ordering;
        self.tries.fetch_add(1, Ordering::SeqCst);
        self.tried.ring();
        if self.away.load(Ordering::SeqCst) {
            return Err(dsa_transport::TransportError::Closed);
        }
        dsa_transport::Connector::connect(&mut self.connector, timeout)
    }
}

/// Starts a test sets off by hand: each `wait` returns when the test sends. Once the test lets
/// go of its end no start comes again, and the wait lasts, as for a service that never starts.
struct StartsByHand {
    started: std::sync::mpsc::Receiver<()>,
}

impl dsa_host_core::follower::ServiceStarts for StartsByHand {
    fn arm(&mut self) {}
    fn wait(&mut self, stop: &dsa_transport::Stop) {
        if self.started.recv().is_err() {
            stop.wait();
        }
    }
}

#[test]
fn fr44_nfr3_a_controller_carrier_that_cannot_reach_the_service_tries_again_only_when_it_starts() {
    use dsa_host_core::gamepads::{follow_events, pad_signals, GamepadDetails};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let android = Arc::new(Following::default());
    let (connector, _service) = service(Arc::clone(&android));
    let away = AwayWhile {
        connector,
        away: Arc::new(AtomicBool::new(true)),
        tries: Arc::new(AtomicUsize::new(0)),
        tried: Bell::new(),
    };
    let (start, started) = std::sync::mpsc::channel();
    let (signals, waits) = pad_signals();
    let stop = dsa_transport::Stop::new();
    let carrier = {
        let (stop, away) = (stop.clone(), away.clone());
        thread::spawn(move || {
            let mut connect =
                move || -> Box<dyn dsa_transport::Connector> { Box::new(away.clone()) };
            follow_events(
                &mut connect,
                &mut StartsByHand { started },
                "test",
                waits,
                &stop,
                &mut |_, _, _| {},
                &|_: &str| {},
            );
        })
    };
    // A controller is plugged in while the service is away: nothing reaches it, and the carrier
    // does not try again on its own.
    signals.active(true);
    signals.pads(vec![(
        pad(),
        GamepadState::default(),
        GamepadDetails::of(&pad()),
    )]);
    thread::sleep(QUIET);
    assert_eq!(
        away.tries.load(Ordering::SeqCst),
        1,
        "tried again without a start"
    );
    assert!(android.gamepads.lock().unwrap().is_empty());

    // The service starts: one try, and the controller plugged in meanwhile reaches Android.
    away.away.store(false, Ordering::SeqCst);
    start.send(()).unwrap();
    assert_eq!(android.gamepads(1)[0], GamepadEvent::Connected(pad()));
    assert_eq!(
        away.tries.load(Ordering::SeqCst),
        2,
        "one try for the start"
    );
    stop.stop();
    carrier.join().unwrap();
}

#[test]
fn fr44_nfr3_a_window_that_cannot_reach_the_service_watches_the_maps_again_only_when_it_starts() {
    use dsa_host_core::key_map::{ControlKind, KeyControl, KeyMap};
    use dsa_host_core::key_map_follow::{self, Connect, KeyMapSaver, Log};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    let android = Arc::new(Following::default());
    let (connector, _service) = service(android);
    let away = AwayWhile {
        connector,
        away: Arc::new(AtomicBool::new(true)),
        tries: Arc::new(AtomicUsize::new(0)),
        tried: Bell::new(),
    };
    let connect: Connect = {
        let away = away.clone();
        Arc::new(move || -> Box<dyn dsa_transport::Connector> { Box::new(away.clone()) })
    };
    let log: Log = Arc::new(|_: &str| {});
    let saver = KeyMapSaver::new(Arc::clone(&connect), "test", Arc::clone(&log));
    let (start, started) = std::sync::mpsc::channel();
    let (heard, maps) = std::sync::mpsc::channel();
    key_map_follow::follow(
        connect,
        Box::new(StartsByHand { started }),
        "test",
        "test-key-maps",
        Box::new(move |now: Vec<KeyMap>| {
            let _ = heard.send(now);
        }),
        saver.clone(),
        log,
    )
    .unwrap();
    // The watch could not be made, and nothing tries it again on a timer.
    assert!(maps.recv_timeout(QUIET).is_err());
    assert_eq!(
        away.tries.load(Ordering::SeqCst),
        1,
        "tried again without a start"
    );

    // The user makes a map on the game meanwhile: it cannot be kept yet, and it waits without
    // a thread trying it again.
    let map = KeyMap {
        package_name: "com.example.game".into(),
        on: true,
        controls: vec![KeyControl {
            keys: vec![dsa_host_core::keys::keycode::SPACE],
            ..KeyControl::new(ControlKind::Tap, 0.5, 0.5)
        }],
    };
    saver.save(map.clone());
    wait_until(&away.tried, || away.tries.load(Ordering::SeqCst) >= 2);
    thread::sleep(QUIET);
    assert_eq!(
        away.tries.load(Ordering::SeqCst),
        2,
        "the save was tried more than once"
    );
    assert_eq!(saver.waiting(), 1);

    // The service starts: the watch begins, the waiting map is kept, and the watch brings it.
    away.away.store(false, Ordering::SeqCst);
    start.send(()).unwrap();
    assert_eq!(maps.recv_timeout(WAIT).unwrap(), Vec::<KeyMap>::new());
    assert_eq!(maps.recv_timeout(WAIT).unwrap(), vec![map]);
    assert_eq!(saver.waiting(), 0);
}

#[test]
fn fr44_nfr3_no_controller_is_read_while_none_is_connected() {
    let android = Arc::new(Following::default());
    let (connector, _service) = service(Arc::clone(&android));
    for input_heard in [true, false] {
        let pads = FakePads::default();
        let host = HeardPads::start(&pads, &connector, input_heard);
        thread::sleep(QUIET);
        assert_eq!(
            pads.reads(),
            0,
            "read with nothing heard (input heard: {input_heard})"
        );
        // The host begins to listen and finds none: one read, and none after it.
        host.ear.arrived();
        wait_until(&pads.looked, || pads.reads() > 0);
        thread::sleep(QUIET);
        assert_eq!(
            pads.reads(),
            1,
            "read again with none connected (input heard: {input_heard})"
        );
        host.end();
    }
}

#[test]
fn fr44_nfr3_a_connected_controller_left_alone_is_not_read() {
    let android = Arc::new(Following::default());
    let (connector, _service) = service(Arc::clone(&android));
    let pads = FakePads::default();
    pads.now
        .lock()
        .unwrap()
        .push((pad(), GamepadState::default()));
    let host = HeardPads::start(&pads, &connector, true);
    host.signals.active(true);
    host.ear.arrived();
    assert_eq!(android.gamepads(1)[0], GamepadEvent::Connected(pad()));
    // The read for the word on the batteries the carrier passes on as it connects is not a
    // read of a controller left alone: it is counted before the controller is left alone.
    pads.battery_heard();
    let read = pads.reads();
    thread::sleep(QUIET);
    assert_eq!(pads.reads(), read, "an idle controller was read");

    // A button is pressed: the host hears it, and one read carries it to Android.
    let pressed = GamepadState {
        pad_id: 0,
        buttons: buttons::A,
        ..GamepadState::default()
    };
    pads.now.lock().unwrap()[0].1 = pressed;
    host.ear.input();
    let events = wait_for(
        &android.told,
        || {
            let events = android.gamepads.lock().unwrap().clone();
            if events.contains(&GamepadEvent::State(pressed)) {
                events
            } else {
                Vec::new()
            }
        },
        1,
    );
    assert!(events.contains(&GamepadEvent::State(pressed)));
    assert_eq!(pads.reads(), read + 1);
    host.end();
}

#[test]
fn fr44_where_input_is_not_heard_a_connected_controller_is_read_until_it_leaves() {
    let android = Arc::new(Following::default());
    let (connector, _service) = service(Arc::clone(&android));
    let pads = FakePads::default();
    pads.now
        .lock()
        .unwrap()
        .push((pad(), GamepadState::default()));
    let host = HeardPads::start(&pads, &connector, false);
    host.ear.arrived();
    assert_eq!(android.gamepads(1)[0], GamepadEvent::Connected(pad()));
    // Its input has no word of its own here, so it is read while it is connected.
    let read = pads.reads();
    wait_until(&pads.looked, || pads.reads() > read + 1);
    assert!(
        pads.reads() > read + 1,
        "a connected controller was not read"
    );

    // It leaves: the host says so, and nothing is read after that.
    pads.now.lock().unwrap().clear();
    host.ear.arrived();
    let gone = GamepadEvent::Disconnected { pad_id: 0 };
    let events = wait_for(
        &android.told,
        || {
            let events = android.gamepads.lock().unwrap().clone();
            if events.contains(&gone) {
                events
            } else {
                Vec::new()
            }
        },
        1,
    );
    assert!(events.contains(&gone));
    // The host reads on one thread, and said the controller left after the read that found
    // none: no read is under way now.
    let read = pads.reads();
    thread::sleep(QUIET);
    assert_eq!(pads.reads(), read, "read with none connected");
    host.end();
}

#[test]
fn fr44_a_controller_that_comes_and_goes_reaches_the_games_page() {
    let android = Arc::new(Following::default());
    let (mut connector, _service) = service(Arc::clone(&android));
    let pads = FakePads::default();
    let host = HeardPads::start(&pads, &connector, true);
    host.ear.arrived();
    let page = HostApiClient::connect(&mut connector, "settings", WAIT).unwrap();
    let (_, mut changes) = page.watch_gamepad_list().unwrap();
    let watched = |changes: &mut dsa_host_core::host_api::GamepadListStream, count: usize| loop {
        let list = changes.changed().unwrap();
        if list.watched && list.controllers.len() == count {
            return list;
        }
    };
    // Plugged in: the host hears it arrive, and the page lists it.
    pads.now
        .lock()
        .unwrap()
        .push((pad(), GamepadState::default()));
    host.ear.arrived();
    // The page shows what it lists of a controller: its name, the pad Android knows it by and
    // whether it rumbles. Its USB vendor and product IDs go only to Android's input device.
    let (listed, plugged) = (watched(&mut changes, 1).controllers[0].info.clone(), pad());
    assert_eq!(
        (listed.pad_id, listed.name, listed.rumble),
        (plugged.pad_id, plugged.name, plugged.rumble)
    );
    // Unplugged: the page's list is empty again.
    pads.now.lock().unwrap().clear();
    host.ear.arrived();
    assert!(watched(&mut changes, 0).controllers.is_empty());
    host.end();
}

#[test]
fn fr44_nfr3_an_idle_controllers_battery_is_read_again_on_a_word_or_when_the_games_page_opens() {
    let android = Arc::new(Following::default());
    let (mut connector, _service) = service(Arc::clone(&android));
    let pads = FakePads::default();
    *pads.battery.lock().unwrap() = Some(80);
    pads.now
        .lock()
        .unwrap()
        .push((pad(), GamepadState::default()));
    let host = HeardPads::start(&pads, &connector, true);
    host.ear.arrived();
    let page = HostApiClient::connect(&mut connector, "settings", WAIT).unwrap();
    let (_, mut changes) = page.watch_gamepad_list().unwrap();
    let battery = |changes: &mut dsa_host_core::host_api::GamepadListStream, percent: u8| loop {
        let list = changes.changed().unwrap();
        let now = list
            .controllers
            .first()
            .and_then(|controller| controller.details.battery_percent);
        if list.watched && now == Some(percent) {
            return;
        }
    };
    battery(&mut changes, 80);
    thread::sleep(QUIET);

    // The battery runs down while the controller lies idle: nothing reads it on a timer.
    *pads.battery.lock().unwrap() = Some(40);
    let read = pads.reads();
    thread::sleep(QUIET);
    assert_eq!(pads.reads(), read, "an idle controller's battery was read");

    // The Games page opens again: the window manager reads the battery, and the page shows it.
    let again = HostApiClient::connect(&mut connector, "settings", WAIT).unwrap();
    let (_, _again_changes) = again.watch_gamepad_list().unwrap();
    battery(&mut changes, 40);

    // The host says a battery may have changed (a battery's report, or a controller's own
    // report of its charge): it is read again, without any input.
    *pads.battery.lock().unwrap() = Some(20);
    host.ear.battery();
    battery(&mut changes, 20);
    host.end();
}

#[test]
fn fr35_the_settings_say_when_polkit_does_not_record_the_approving_admin() {
    use dsa_host_core::ui_language::UiLanguage;
    use dsa_host_core::ui_text::root_approval::{
        approver_unrecorded_notice, approver_unrecorded_words, POLKIT_INFO_COMMAND,
    };
    use std::sync::atomic::{AtomicBool, Ordering};
    let android = Arc::new(Following::default());
    let unrecorded = Arc::new(AtomicBool::new(true));
    let (listener, mut connector) = local::pair();
    let androids = Arc::new(PerUser::new(move |_: &str| {
        Ok(Arc::clone(&android) as Arc<dyn UserAndroid>)
    }));
    let read = Arc::clone(&unrecorded);
    let service = HostApiService::new(androids, "test service")
        .with_settings(Arc::new(MemorySettings::default()), ServiceFacts::default())
        .with_approver_record(Arc::new(move || read.load(Ordering::Relaxed)));
    let _service = RunningService::start_service(Box::new(listener), service);
    let mut client = HostApiClient::connect(&mut connector, "test", WAIT).unwrap();
    // A polkit after 126: the settings say the approver goes unrecorded.
    assert!(client.settings().unwrap().root_approver_unrecorded);
    // polkit was upgraded or its version read again: the next read says what holds now.
    unrecorded.store(false, Ordering::Relaxed);
    assert!(!client.settings().unwrap().root_approver_unrecorded);

    // The notice says what is missing and how to turn the record on, in every language.
    let dash = char::from_u32(0x2014).unwrap();
    for language in UiLanguage::ALL {
        let words = approver_unrecorded_words(language);
        assert!(words.contains("{command}"), "{language:?}");
        assert!(words.contains("polkit"), "{language:?}");
        assert!(words.contains("INFO"), "{language:?}");
        let notice = approver_unrecorded_notice(language);
        assert!(notice.contains(POLKIT_INFO_COMMAND), "{language:?}");
        assert!(!notice.contains('{'), "{language:?}: {notice}");
        assert!(!notice.contains(dash), "{language:?}: {notice}");
    }
    assert!(POLKIT_INFO_COMMAND.contains("LogLevel s info"));
}
