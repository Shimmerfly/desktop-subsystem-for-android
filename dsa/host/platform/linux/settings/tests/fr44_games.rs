//! The Games page of DSA Settings for Linux, without a display: the keep game focus list as
//! read from `dsa games`, Add app and Remove as sent to it, and what the rows say.

use std::sync::{Arc, Mutex};

use dsa_settings_linux::api::{Dsa, Failure, Problem};
use dsa_settings_linux::model::{Client, GameApp, GamepadList, GAMEPADS_WATCH, GAMES_WATCH};
use dsa_settings_linux::pages::Page;
use dsa_settings_linux::view;
use serde_json::json;

/// A stand-in for the service: it records each command line and gives the answer the test
/// set for it.
struct Fake {
    calls: Mutex<Vec<String>>,
    answers: Vec<(String, String)>,
}

impl Fake {
    fn new(answers: &[(&str, serde_json::Value)]) -> Arc<Fake> {
        Arc::new(Fake {
            calls: Mutex::new(Vec::new()),
            answers: answers
                .iter()
                .map(|(line, json)| (line.to_string(), json.to_string()))
                .collect(),
        })
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl Dsa for Fake {
    fn run(&self, args: &[String]) -> Result<String, Failure> {
        let line = args.join(" ");
        self.calls.lock().unwrap().push(line.clone());
        match self.answers.iter().find(|(l, _)| *l == line) {
            Some((_, out)) => Ok(out.clone()),
            None => Err(Failure::new(
                Problem::Refused,
                format!("no answer for {line}"),
            )),
        }
    }
}

fn client(fake: Arc<Fake>) -> Client {
    Client::new(fake.clone(), fake, false)
}

fn game(package: &str, label: &str, on: bool) -> serde_json::Value {
    json!({"package": package, "label": label, "game": true, "added": false,
           "removable": false, "keep_focus": on, "icon_png": "iVBORw=="})
}

fn added(package: &str, label: &str, on: bool) -> serde_json::Value {
    json!({"package": package, "label": label, "game": false, "added": true,
           "removable": true, "keep_focus": on, "icon_png": ""})
}

#[test]
fn fr44_the_list_holds_the_games_and_the_apps_added() {
    let fake = Fake::new(&[(
        "games list --json",
        json!({"apps": [game("com.ustwo.monumentvalley", "Monument Valley", false),
                        added("com.example.notes", "", true)]}),
    )]);
    let list = client(fake.clone()).games().unwrap();
    assert_eq!(list.len(), 2);
    let valley = &list[0];
    assert!(valley.game && !valley.removable && !valley.keep_focus);
    assert_eq!(valley.icon_png, vec![0x89, b'P', b'N', b'G']);
    assert_eq!(view::game_detail(valley), "Game · com.ustwo.monumentvalley");
    let notes = &list[1];
    assert!(notes.added && notes.removable && notes.keep_focus);
    assert_eq!(view::game_label(notes), "com.example.notes");
    assert_eq!(view::game_detail(notes), "Added · com.example.notes");
    assert_eq!(fake.calls(), vec!["games list --json"]);
}

#[test]
fn fr44_add_app_offers_the_others_and_adds_the_ones_picked() {
    let offered = json!({"apps": [
        {"package": "com.example.notes", "label": "Notes", "game": false, "added": false,
         "removable": true, "keep_focus": false, "icon_png": ""},
        {"package": "com.example.maps", "label": "Maps", "game": false, "added": false,
         "removable": true, "keep_focus": false, "icon_png": ""},
    ]});
    let fake = Fake::new(&[
        ("games addable --json", offered),
        (
            "games add com.example.notes com.example.maps --json",
            json!({"apps": [added("com.example.maps", "Maps", false),
                            added("com.example.notes", "Notes", false)]}),
        ),
        (
            "games remove com.example.maps --json",
            json!({"apps": [added("com.example.notes", "Notes", false)]}),
        ),
    ]);
    let c = client(fake.clone());
    let offered = c.games_addable().unwrap();
    // The picker's search matches a name or a package.
    let found: Vec<&str> = view::filter_games(&offered, "MAP")
        .iter()
        .map(|a| a.package.as_str())
        .collect();
    assert_eq!(found, vec!["com.example.maps"]);
    assert_eq!(view::filter_games(&offered, "example.").len(), 2);
    assert!(view::filter_games(&offered, "zzz").is_empty());
    let list = c
        .games_add(&["com.example.notes".into(), "com.example.maps".into()])
        .unwrap();
    assert_eq!(list.len(), 2);
    let list = c.games_remove("com.example.maps").unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(
        fake.calls(),
        vec![
            "games addable --json",
            "games add com.example.notes com.example.maps --json",
            "games remove com.example.maps --json",
        ]
    );
}

#[test]
fn fr44_switches_and_select_all_go_through_dsa_games() {
    let fake = Fake::new(&[
        (
            "games keep-focus on com.ustwo.monumentvalley --json",
            json!({"apps": [game("com.ustwo.monumentvalley", "Monument Valley", true)]}),
        ),
        (
            "games select-all --json",
            json!({"apps": [game("com.ustwo.monumentvalley", "Monument Valley", false)]}),
        ),
    ]);
    let c = client(fake.clone());
    assert!(
        c.games_keep_focus("com.ustwo.monumentvalley", true)
            .unwrap()[0]
            .keep_focus
    );
    assert!(!c.games_select_all().unwrap()[0].keep_focus);
}

#[test]
fn fr44_the_page_follows_the_list_dsa_games_watch_prints() {
    assert_eq!(GAMES_WATCH, ["games", "watch", "--json"]);
    let line = json!({"apps": [game("com.example.chess", "Chess", false)]}).to_string();
    let list = GameApp::read_watch_line(&line).unwrap();
    assert_eq!(list[0].package, "com.example.chess");
    assert_eq!(GameApp::read_watch_line("not json"), None);
    assert_eq!(GameApp::read_watch_line("{\"event\":\"other\"}"), None);
    assert_eq!(GameApp::read_watch_line("{\"apps\":[]}"), Some(Vec::new()));
}

#[test]
fn fr44_the_games_page_is_in_the_sidebar() {
    assert!(Page::ALL.contains(&Page::Games));
    assert_eq!(Page::Games.title(), "Games");
}

fn pad(
    key: &str,
    name: &str,
    link: &str,
    battery: serde_json::Value,
    android: bool,
) -> serde_json::Value {
    json!({"key": key, "name": name, "interface": "evdev", "link": link,
           "battery_percent": battery, "rumble": link == "bluetooth", "android": android,
           "pad_id": 0,
           "state": {"buttons": 3, "held": ["A", "B"], "left_x": -32768, "left_y": 5,
                     "right_x": 0, "right_y": 32767, "left_trigger": 255, "right_trigger": 0}})
}

fn key_map(package: &str, label: &str, on: bool) -> serde_json::Value {
    json!({"package": package, "label": label, "icon_png": "iVBORw==", "on": on,
           "controls": [{"kind": "tap", "label": "Space", "x": 0.5, "y": 0.5},
                        {"kind": "joystick", "label": "WASD"}]})
}

#[test]
fn fr44_the_controllers_are_read_from_dsa_gamepads_list() {
    let fake = Fake::new(&[(
        "gamepads list --json",
        json!({"watched": true, "controllers": [
            pad("evdev:1", "Xbox Wireless Controller", "bluetooth", json!(60), true),
            pad("evdev:2", "", "usb", serde_json::Value::Null, false),
        ]}),
    )]);
    let list = client(fake.clone()).gamepads().unwrap();
    assert!(list.watched);
    assert_eq!(list.controllers.len(), 2);
    assert_eq!(view::gamepads_note(&list), None);

    let xbox = &list.controllers[0];
    assert!(xbox.android && xbox.rumble);
    assert_eq!(xbox.battery_percent, Some(60));
    assert_eq!(view::gamepad_label(xbox), "Xbox Wireless Controller");
    assert_eq!(view::gamepad_detail(xbox), "evdev · Bluetooth");
    assert_eq!(
        view::gamepad_battery(xbox).as_deref(),
        Some("Battery about 60%")
    );
    assert_eq!(
        view::gamepad_subtitle(xbox),
        "evdev · Bluetooth\nBattery about 60%"
    );
    assert_eq!(xbox.input.held, vec!["A", "B"]);
    assert_eq!(
        view::gamepad_values(xbox),
        "Buttons: A B\nLeft stick -32768, 5 · Right stick 0, 32767\nTriggers 255, 0"
    );

    // A controller without a name is called by its key, and one that does not say its battery
    // has no battery line.
    let other = &list.controllers[1];
    assert!(!other.android && !other.rumble);
    assert_eq!(other.battery_percent, None);
    assert_eq!(view::gamepad_label(other), "evdev:2");
    assert_eq!(view::gamepad_battery(other), None);
    assert_eq!(view::gamepad_detail(other), "evdev · Connection unknown");
    assert_eq!(view::gamepad_subtitle(other), "evdev · Connection unknown");
    assert_eq!(fake.calls(), vec!["gamepads list --json"]);
}

#[test]
fn fr44_the_input_test_says_none_when_no_button_is_held() {
    let mut no_buttons = pad("evdev:1", "Pad", "wired", json!(null), true);
    no_buttons["state"] = json!({"buttons": 0, "held": [], "left_x": 0, "left_y": 0,
                                 "right_x": 0, "right_y": 0, "left_trigger": 0,
                                 "right_trigger": 0});
    let list = GamepadList::read(&json!({"watched": true, "controllers": [no_buttons]}));
    let pad = &list.controllers[0];
    assert_eq!(view::gamepad_detail(pad), "evdev · Wired");
    assert_eq!(
        view::gamepad_values(pad),
        "Buttons: none\nLeft stick 0, 0 · Right stick 0, 0\nTriggers 0, 0"
    );
}

#[test]
fn fr44_before_the_desktop_is_signed_in_the_page_says_controllers_are_read_then() {
    let fake = Fake::new(&[(
        "gamepads list --json",
        json!({"watched": false, "controllers": []}),
    )]);
    let list = client(fake).gamepads().unwrap();
    assert!(!list.watched);
    assert_eq!(
        view::gamepads_note(&list).as_deref(),
        Some("Controllers are read once you are signed in to your desktop.")
    );
    // Watched and empty: no controller is connected.
    let none = GamepadList::read(&json!({"watched": true, "controllers": []}));
    assert_eq!(
        view::gamepads_note(&none).as_deref(),
        Some("No game controller is connected.")
    );
}

#[test]
fn fr44_the_android_switch_and_vibrate_go_through_dsa_gamepads() {
    let fake = Fake::new(&[
        (
            "gamepads android evdev:1 off --json",
            json!({"watched": true, "controllers": [
                pad("evdev:1", "Pad", "bluetooth", json!(null), false)]}),
        ),
        (
            "gamepads android evdev:1 on --json",
            json!({"watched": true, "controllers": [
                pad("evdev:1", "Pad", "bluetooth", json!(null), true)]}),
        ),
        (
            "gamepads rumble evdev:1 --json",
            json!({"rumbled": "evdev:1"}),
        ),
    ]);
    let c = client(fake.clone());
    assert!(!c.gamepads_android("evdev:1", false).unwrap().controllers[0].android);
    assert!(c.gamepads_android("evdev:1", true).unwrap().controllers[0].android);
    c.gamepads_rumble("evdev:1").unwrap();
    assert_eq!(
        fake.calls(),
        vec![
            "gamepads android evdev:1 off --json",
            "gamepads android evdev:1 on --json",
            "gamepads rumble evdev:1 --json",
        ]
    );
    // The switch and the button say whose they are.
    assert_eq!(
        view::item_name("Connect to Android", "Pad"),
        "Connect to Android, Pad"
    );
    assert_eq!(view::item_name("Vibrate", "Pad"), "Vibrate, Pad");
}

#[test]
fn fr44_the_controllers_follow_what_dsa_gamepads_watch_prints() {
    assert_eq!(GAMEPADS_WATCH, ["gamepads", "watch", "--json"]);
    let line = json!({"watched": true, "controllers": [
        pad("evdev:1", "Pad", "wireless", json!(15), true)]})
    .to_string();
    let list = GamepadList::read_watch_line(&line).unwrap();
    assert_eq!(list.controllers[0].key, "evdev:1");
    assert_eq!(
        view::gamepad_detail(&list.controllers[0]),
        "evdev · Wireless"
    );
    assert_eq!(GamepadList::read_watch_line("not json"), None);
    assert_eq!(GamepadList::read_watch_line("{\"apps\":[]}"), None);
    assert_eq!(
        GamepadList::read_watch_line("{\"watched\":false,\"controllers\":[]}"),
        Some(GamepadList::default())
    );
}

#[test]
fn fr44_key_maps_are_listed_turned_on_and_off_exported_imported_and_deleted() {
    let fake = Fake::new(&[
        (
            "keymap list --json",
            json!({"maps": [key_map("com.example.chess", "Chess", false),
                            key_map("com.example.racer", "", true)]}),
        ),
        (
            "keymap on com.example.chess --json",
            json!({"maps": [key_map("com.example.chess", "Chess", true)]}),
        ),
        (
            "keymap off com.example.chess --json",
            json!({"maps": [key_map("com.example.chess", "Chess", false)]}),
        ),
        (
            "keymap export com.example.chess /home/user/chess.keymap.json --json",
            json!({"exported": "com.example.chess", "file": "/home/user/chess.keymap.json"}),
        ),
        (
            "keymap import /home/user/chess.keymap.json --json",
            json!({"maps": [key_map("com.example.chess", "Chess", true)]}),
        ),
        (
            "keymap delete com.example.chess --json",
            json!({"maps": []}),
        ),
    ]);
    let c = client(fake.clone());
    let maps = c.key_maps().unwrap();
    assert_eq!(maps.len(), 2);
    let chess = &maps[0];
    assert!(!chess.on);
    assert_eq!(chess.icon_png, vec![0x89, b'P', b'N', b'G']);
    assert_eq!(chess.controls.len(), 2);
    assert_eq!(chess.controls[0].kind, "tap");
    assert_eq!(view::key_map_label(chess), "Chess");
    assert_eq!(view::key_map_detail(chess), "2 controls: Space, WASD");
    assert_eq!(view::key_map_label(&maps[1]), "com.example.racer");
    assert_eq!(
        view::key_map_file_name("com.example.chess"),
        "com.example.chess.keymap.json"
    );

    assert!(c.key_map_on("com.example.chess", true).unwrap()[0].on);
    assert!(!c.key_map_on("com.example.chess", false).unwrap()[0].on);
    c.key_map_export("com.example.chess", "/home/user/chess.keymap.json")
        .unwrap();
    let imported = c.key_map_import("/home/user/chess.keymap.json").unwrap();
    assert!(imported.maps[0].on);
    assert_eq!(imported.left_out, 0);
    assert_eq!(view::key_map_left_out(imported.left_out), None);
    assert!(c.key_map_delete("com.example.chess").unwrap().is_empty());
    assert_eq!(
        fake.calls(),
        vec![
            "keymap list --json",
            "keymap on com.example.chess --json",
            "keymap off com.example.chess --json",
            "keymap export com.example.chess /home/user/chess.keymap.json --json",
            "keymap import /home/user/chess.keymap.json --json",
            "keymap delete com.example.chess --json",
        ]
    );
    // The buttons of every row say whose they are.
    assert_eq!(view::item_name("Export", "Chess"), "Export, Chess");
    assert_eq!(view::item_name("Delete", "Chess"), "Delete, Chess");
}

#[test]
fn fr44_nfr3_the_controllers_watch_starts_again_on_a_status_and_never_on_a_timer() {
    let text = std::fs::read_to_string(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/ui/games.rs"),
    )
    .unwrap();
    // The controllers and the list share the page's one watch, which starts a watch that
    // ended again when the status watch says a status.
    assert!(text.contains("watch(&root, &crate::model::GAMEPADS_WATCH"));
    assert!(text.contains("watch(&root, &crate::model::GAMES_WATCH"));
    let body = &text[text.find("\nfn watch(").expect("the page's watch")..];
    assert!(body.contains("follow_status(") && body.contains("News::Status(_)"));
    for timer in [
        "timeout_add_local(",
        "timeout_future(",
        "thread::sleep(",
        "WATCH_RETRY",
    ] {
        assert!(!text.contains(timer), "the Games page uses {timer}");
    }
}

#[test]
fn fr44_an_import_that_left_out_controls_without_a_key_says_how_many() {
    let fake = Fake::new(&[(
        "keymap import /home/user/old.keymap.json --json",
        json!({"maps": [key_map("com.example.chess", "Chess", true)], "left_out": 2}),
    )]);
    let imported = client(fake)
        .key_map_import("/home/user/old.keymap.json")
        .unwrap();
    assert_eq!(imported.left_out, 2);
    assert_eq!(imported.maps.len(), 1);
    assert_eq!(
        view::key_map_left_out(imported.left_out).as_deref(),
        Some("Left out 2 controls with no key or mouse button, which would do nothing.")
    );
}

#[test]
fn fr44_a_left_button_control_says_it_works_with_the_mouse_view() {
    let fake = Fake::new(&[(
        "keymap list --json",
        json!({"maps": [{"package": "com.example.shooter", "label": "Shooter",
                         "icon_png": "", "on": true,
                         "controls": [{"kind": "repeat", "label": "LMB", "mouse_button": 1},
                                      {"kind": "tap", "label": "RMB", "mouse_button": 2},
                                      {"kind": "mouse-view", "label": "Ctrl+Shift+M",
                                       "sensitivity": 1.0}]}]}),
    )]);
    let maps = client(fake).key_maps().unwrap();
    let shooter = &maps[0];
    assert_eq!(shooter.controls[0].mouse_button, 1);
    assert_eq!(
        view::key_map_detail(shooter),
        "3 controls: LMB (only while the mouse view is on), RMB, \
         Mouse view (Ctrl+Shift+M, sensitivity \u{d7}1)"
    );
}

#[test]
fn fr44_a_mouse_view_is_listed_with_its_shortcut_and_sensitivity() {
    let fake = Fake::new(&[(
        "keymap list --json",
        json!({"maps": [{"package": "com.example.shooter", "label": "Shooter",
                         "icon_png": "", "on": true,
                         "controls": [{"kind": "tap", "label": "Space"},
                                      {"kind": "mouse-view", "label": "Ctrl+Shift+M",
                                       "sensitivity": 1.5}]}]}),
    )]);
    let maps = client(fake).key_maps().unwrap();
    let shooter = &maps[0];
    assert_eq!(shooter.controls[1].kind, "mouse-view");
    assert_eq!(shooter.controls[1].sensitivity, 150);
    assert_eq!(shooter.controls[0].sensitivity, 0);
    assert_eq!(
        view::key_map_detail(shooter),
        "2 controls: Space, Mouse view (Ctrl+Shift+M, sensitivity \u{d7}1.5)"
    );
}
