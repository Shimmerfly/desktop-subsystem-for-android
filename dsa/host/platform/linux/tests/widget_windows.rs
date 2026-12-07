//! The Linux widget windows through fakes: the widgets' watch of the window manager, run
//! against the local API service with a fake Android, drives the widget desk as the Wayland
//! compositor does, at an output's scale of 2, with the compositor's decoder, look and menu
//! rows. What the test does with the pointer is what the seat passes on; what reaches the fake
//! Android is what the service would tell the guest.

use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use dsa_host_core::host_api::HostApiClient;
use dsa_host_core::host_api_conformance::{FakeAndroid, FakeAndroids, RunningService};
use dsa_host_core::widget_windows::desk::{Button, Desk, Effect, Key};
use dsa_host_core::widget_windows::paint::Image;
use dsa_host_core::widget_windows::{
    android_density, edit_margin, WidgetWindows, WindowCommand, WindowReport,
};
use dsa_host_core::widgets::WidgetProvider;
use dsa_host_linux::compositor::widget_menu::{menu_key, rows, MenuKey, Row};
use dsa_host_linux::compositor::widget_windows::{dpi_of_scale, logical_size, look};
use dsa_protocol::control::PointerAction;

const WAIT: Duration = Duration::from_secs(10);

/// The widget desk as the compositor's main thread holds it, and what it asked of the
/// desktop.
#[derive(Clone)]
struct DeskWindows {
    desk: Arc<Mutex<Desk>>,
    effects: Arc<Mutex<Vec<Effect>>>,
    bell: Arc<Mutex<Option<dsa_host_core::queue::Bell>>>,
    /// Rung after each command the widgets' watch gives the desk.
    commanded: dsa_host_core::queue::Bell,
}

impl DeskWindows {
    fn new(scale: u32) -> DeskWindows {
        let decode = Box::new(|png: &[u8]| {
            dsa_host_linux::shell::png::decode(png)
                .map(|image| Image::from_rgba(image.width, image.height, &image.pixels))
        });
        DeskWindows {
            desk: Arc::new(Mutex::new(Desk::new(
                look(false, 0),
                dpi_of_scale(scale),
                dsa_host_core::ui_language::UiLanguage::English,
                decode,
            ))),
            effects: Arc::default(),
            bell: Arc::default(),
            commanded: dsa_host_core::queue::Bell::new(),
        }
    }

    /// Runs `f` on the desk, then keeps what it asked of the desktop.
    fn with<R>(&self, f: impl FnOnce(&mut Desk) -> R) -> R {
        let mut desk = self.desk.lock().unwrap();
        let out = f(&mut desk);
        let effects = desk.take_effects();
        self.effects.lock().unwrap().extend(effects);
        if let Some(bell) = self.bell.lock().unwrap().as_ref() {
            bell.ring();
        }
        out
    }

    fn take_effects(&self) -> Vec<Effect> {
        std::mem::take(&mut *self.effects.lock().unwrap())
    }
}

impl WidgetWindows for DeskWindows {
    fn ring_on_reports(&mut self, bell: &dsa_host_core::queue::Bell) {
        *self.bell.lock().unwrap() = Some(bell.clone());
        bell.ring();
    }

    fn command(&mut self, command: WindowCommand) {
        self.with(|desk| desk.command(command, Instant::now()));
        self.commanded.ring();
    }

    fn reports(&mut self) -> Vec<WindowReport> {
        self.desk.lock().unwrap().take_reports()
    }
}

/// Waits for `done` about the desk, looking again after each command the widgets' watch gives
/// it.
fn until(windows: &DeskWindows, what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    let mut seen = 0;
    while !done() {
        // The bell's wait returns at the deadline too, so the deadline is looked at here.
        assert!(Instant::now() < deadline, "{what} never happened");
        windows.commanded.wait_until(&mut seen, Some(deadline));
    }
}

/// Waits for `done` about what the fake Android was given, looking again each time it was
/// given something.
fn until_told(android: &FakeAndroid, what: &str, done: impl Fn(&FakeAndroid) -> bool) {
    android
        .wait_until(WAIT, |android| done(android).then_some(()))
        .unwrap_or_else(|| panic!("{what} never happened"));
}

fn weather() -> WidgetProvider {
    WidgetProvider {
        provider: "com.example.weather/.WeatherWidget".into(),
        package_name: "com.example.weather".into(),
        label: "Weather".into(),
        min_width_dp: 110,
        min_height_dp: 40,
        default_width_dp: 180,
        default_height_dp: 110,
        resize_mode: 3,
        reconfigurable: true,
        ..WidgetProvider::default()
    }
}

/// A service with the caller's Android running and offering the weather widget, placed.
fn placed() -> (
    RunningService,
    Arc<FakeAndroid>,
    i32,
    impl Fn() -> Box<dyn dsa_transport::Connector>,
) {
    let (listener, connector) = dsa_transport::local::pair();
    let androids = Arc::new(FakeAndroids::default());
    let service = RunningService::start(Box::new(listener), androids.clone());
    let mut client =
        HostApiClient::connect(&mut connector.clone(), "test", WAIT).expect("connecting");
    client.start().expect("starting Android");
    let android = androids
        .androids
        .lock()
        .unwrap()
        .values()
        .next()
        .cloned()
        .expect("the caller's Android");
    android.widget_offer.lock().unwrap().push(weather());
    let widget = client
        .add_widget(&weather().provider, WAIT)
        .expect("placing the widget");
    let connect = move || Box::new(connector.clone()) as Box<dyn dsa_transport::Connector>;
    (service, android, widget.widget_id, connect)
}

#[test]
fn fr12_long_pressing_a_widget_edits_it_like_a_home_screen() {
    let (_service, android, widget_id, connect) = placed();
    let windows = DeskWindows::new(2);
    let stop = dsa_transport::Stop::new();
    let syncing = {
        let mut windows = windows.clone();
        let stop = stop.clone();
        let connector = connect();
        thread::spawn(move || {
            dsa_host_core::widget_windows::sync(
                connector,
                &mut dsa_host_core::follower::NoStarts,
                &mut windows,
                &stop,
                "widget-test",
                Arc::new(|_: &str| {}),
            )
        })
    };

    // The widget's window opens on the desktop layer at its place, 180 x 110 dp at a scale of
    // 2, where Android draws at 262 dpi: 295 x 180 pixels, 148 x 90 logical pixels.
    until(&windows, "the widget's window opening", || {
        windows.with(|desk| desk.window(widget_id).is_some())
    });
    let opened = windows.take_effects();
    let Some(Effect::Open { origin, size, .. }) = opened
        .iter()
        .find(|e| matches!(e, Effect::Open { widget_id: id, .. } if *id == widget_id))
        .cloned()
    else {
        panic!("no window opened: {opened:?}");
    };
    assert_eq!(size, (295, 180));
    assert_eq!(
        (logical_size(size.0, 2), logical_size(size.1, 2)),
        (148, 90)
    );
    assert_eq!(origin, (64, 64), "where the service placed it");

    // A press held still for half a second lifts it: Android's press is cancelled.
    let now = Instant::now();
    windows.with(|desk| desk.down(widget_id, (60, 60), Button::Primary, false, now));
    windows.with(|desk| desk.tick(now + Duration::from_millis(500)));
    assert!(windows.with(|desk| desk.window(widget_id).unwrap().editing()));
    until_told(&android, "Android's press being cancelled", |android| {
        android.widget_pointers.lock().unwrap().len() >= 2
    });
    let actions: Vec<i32> = android
        .widget_pointers
        .lock()
        .unwrap()
        .iter()
        .map(|p| p.action)
        .collect();
    assert_eq!(
        actions,
        vec![PointerAction::Down as i32, PointerAction::Cancel as i32]
    );
    let lifted = windows.take_effects();
    assert!(
        lifted.contains(&Effect::Focus { widget_id }),
        "it takes the keyboard"
    );

    // Letting go opens the menu under it, as the compositor draws it: Widget settings, then
    // Resize with its sizes, then Remove.
    let margin = edit_margin(dpi_of_scale(2));
    windows.with(|desk| desk.up(widget_id, (60 + margin, 60 + margin), Button::Primary));
    let menu = windows.take_effects();
    let Some(Effect::Menu { entries, .. }) = menu
        .iter()
        .find(|e| matches!(e, Effect::Menu { .. }))
        .cloned()
    else {
        panic!("no menu opened: {menu:?}");
    };
    let shown = rows(&entries);
    assert!(matches!(&shown[0], Row::Item { label, .. } if label == "Widget settings"));
    assert_eq!(shown[1], Row::Header("Resize".into()));
    assert!(matches!(shown.last(), Some(Row::Item { label, .. }) if label == "Remove"));
    let Row::Item { command, .. } = &shown[0] else {
        unreachable!()
    };

    // Widget settings opens its setup in Android again.
    let command = *command;
    windows.with(|desk| desk.menu_closed(widget_id, Some(command), false, false));
    until_told(
        &android,
        "the widget's settings reaching Android",
        |android| !android.widget_reconfigures.lock().unwrap().is_empty(),
    );
    assert_eq!(
        *android.widget_reconfigures.lock().unwrap(),
        vec![widget_id]
    );
    assert!(!windows.with(|desk| desk.window(widget_id).unwrap().editing()));

    // Lifted again and dragged, the widget moves; letting go tells the service where, in dp
    // at Android's density on the output, 262 at a scale of 2.
    let sizes_before = android.widget_sizes.lock().unwrap().len();
    windows.with(|desk| desk.down(widget_id, (60, 60), Button::Primary, false, now));
    windows.with(|desk| desk.tick(now + Duration::from_millis(600)));
    windows.with(|desk| desk.moved(widget_id, (60 + margin + 40, 60 + margin + 20)));
    windows.with(|desk| {
        desk.up(
            widget_id,
            (60 + margin + 40, 60 + margin + 20),
            Button::Primary,
        )
    });
    assert_eq!(
        windows.with(|desk| desk.window(widget_id).unwrap().origin),
        (104, 84)
    );
    until_told(&android, "the new place reaching Android", |android| {
        android.widget_sizes.lock().unwrap().len() > sizes_before
    });
    let (id, told) = *android.widget_sizes.lock().unwrap().last().unwrap();
    assert_eq!(id, widget_id);
    assert_eq!(
        (told.width_dp, told.height_dp, told.density_dpi),
        (180, 110, android_density(dpi_of_scale(2)))
    );

    // Esc ends an edit without a choice.
    windows.with(|desk| desk.down(widget_id, (60, 60), Button::Primary, false, now));
    windows.with(|desk| desk.tick(now + Duration::from_millis(600)));
    windows.with(|desk| desk.up(widget_id, (60 + margin, 60 + margin), Button::Primary));
    windows.with(|desk| desk.menu_closed(widget_id, None, false, false));
    windows.with(|desk| desk.key(widget_id, Key::Escape));
    assert!(!windows.with(|desk| desk.window(widget_id).unwrap().editing()));

    // Esc on the menu of a widget being edited closes the menu and ends the edit with it, as
    // the compositor tells the desk: one Esc leaves no frame on the desktop.
    const ESC: u32 = 1;
    assert_eq!(menu_key(ESC), Some(MenuKey::Close));
    windows.with(|desk| desk.down(widget_id, (60, 60), Button::Primary, false, now));
    windows.with(|desk| desk.tick(now + Duration::from_millis(600)));
    windows.with(|desk| desk.up(widget_id, (60 + margin, 60 + margin), Button::Primary));
    assert!(windows.with(|desk| desk.window(widget_id).unwrap().editing()));
    windows.with(|desk| desk.menu_closed(widget_id, None, false, true));
    assert!(
        !windows.with(|desk| desk.window(widget_id).unwrap().editing()),
        "Esc that closed the menu ends the edit"
    );

    stop.stop();
    syncing.join().unwrap();
}

#[test]
fn fr12_right_clicking_a_widget_resizes_or_removes_it() {
    let (_service, android, widget_id, connect) = placed();
    let windows = DeskWindows::new(1);
    let stop = dsa_transport::Stop::new();
    let syncing = {
        let mut windows = windows.clone();
        let stop = stop.clone();
        let connector = connect();
        thread::spawn(move || {
            dsa_host_core::widget_windows::sync(
                connector,
                &mut dsa_host_core::follower::NoStarts,
                &mut windows,
                &stop,
                "widget-test",
                Arc::new(|_: &str| {}),
            )
        })
    };
    until(&windows, "the widget's window opening", || {
        windows.with(|desk| desk.window(widget_id).is_some())
    });
    // The window reports the place it opened at, and Android is told that size (its default)
    // after the window opens. Waited for here, so the size counted below is the Large one.
    until_told(
        &android,
        "the opened window's size reaching Android",
        |android| !android.widget_sizes.lock().unwrap().is_empty(),
    );
    windows.take_effects();
    // A right click opens the menu at the pointer; its Large size makes the widget one and a
    // half times its default, which Android is told.
    windows.with(|desk| {
        desk.down(
            widget_id,
            (20, 10),
            Button::Secondary,
            false,
            Instant::now(),
        )
    });
    let effects = windows.take_effects();
    let Some(Effect::Menu { entries, .. }) = effects
        .iter()
        .find(|e| matches!(e, Effect::Menu { .. }))
        .cloned()
    else {
        panic!("no menu: {effects:?}");
    };
    let shown = rows(&entries);
    // Resize is a section of the menu, with its sizes under it, then Remove.
    assert!(shown.contains(&Row::Header("Resize".into())), "{shown:?}");
    assert!(matches!(shown.last(), Some(Row::Item { label, .. }) if label == "Remove"));
    let large = shown
        .iter()
        .find_map(|row| match row {
            Row::Item { command, label, .. } if label.starts_with("Large") => Some(*command),
            _ => None,
        })
        .expect("a Large size");
    let before = android.widget_sizes.lock().unwrap().len();
    windows.with(|desk| desk.menu_closed(widget_id, Some(large), false, false));
    until_told(&android, "the new size reaching Android", |android| {
        android.widget_sizes.lock().unwrap().len() > before
    });
    let (_, told) = *android.widget_sizes.lock().unwrap().last().unwrap();
    assert_eq!(
        (told.width_dp, told.height_dp, told.density_dpi),
        (270, 165, android_density(dpi_of_scale(1)))
    );

    // Remove takes it off the desktop: its window closes once the service says it is gone.
    windows.with(|desk| {
        desk.down(
            widget_id,
            (20, 10),
            Button::Secondary,
            false,
            Instant::now(),
        )
    });
    windows.take_effects();
    windows.with(|desk| {
        desk.menu_closed(
            widget_id,
            Some(dsa_host_core::widget_windows::menu::REMOVE),
            false,
            false,
        )
    });
    until(&windows, "the window closing", || {
        windows.with(|desk| desk.window(widget_id).is_none())
    });
    assert!(windows
        .take_effects()
        .contains(&Effect::Close { widget_id }));

    stop.stop();
    syncing.join().unwrap();
}
