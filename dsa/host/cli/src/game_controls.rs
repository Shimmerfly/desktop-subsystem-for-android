//! `dsa gamepads`, `dsa keymap` and `dsa key`: the Games page's controllers and keyboard to
//! touch maps, and keys pressed in a game's window from the command line.
//!
//! ```text
//! dsa gamepads [list | watch | android <key> on|off | rumble <key>] [--json]
//! dsa keymap [list | show <package> | on|off <package> | delete <package> |
//!             export <package> <file> | import <file>] [--json]
//! dsa key <package> <key>... [--hold <ms>] [--json]
//! ```
//!
//! `dsa gamepads` lists every controller the user's window manager sees, whether Android has it
//! or not, with its key, name, interface, link, battery and its buttons, sticks and triggers
//! now. `watch` prints the list again each time the service says it changed, one line each,
//! for the Games page's input test. `android <key> on|off` gives Android the controller or
//! keeps it away; `rumble <key>` runs its motors for half a second. With `--json`, the list is `watched` (whether a
//! window manager reads the controllers) and `controllers`, each with `key`, `name`,
//! `interface`, `link`, `battery_percent` (null when unknown), `rumble`, `android`, `pad_id`
//! and `state` (`buttons`, `held`, `left_x`, `left_y`, `right_x`, `right_y`, `left_trigger`,
//! `right_trigger`).
//!
//! `dsa keymap` lists the apps that have a key map, with whether it is on and its controls.
//! `on` and `off` turn an app's map on or off; `delete` removes it; `export` writes it to a file
//! and `import` reads one back, for the app the file names. With `--json`, the list is `maps`,
//! each with `package`, `label`, `icon_png`, `on` and `controls` (each with `kind`, `keys`,
//! `mouse_button`, `x`, `y`, `radius`, `dx`, `dy`, `interval_ms`, `sensitivity` and `label`).
//! A `mouse-view` control takes no key: its `label` is the shortcut that turns it on, and its
//! `sensitivity` the touch pixels it moves for each count of the mouse. A control the left
//! button works (`mouse_button` 1, `label` `LMB`) works only while the mouse view is on, and
//! the list says so; otherwise the left button is the app's click. `import` also
//! says how many of the file's controls it left out because they had no key or mouse button
//! and would do nothing (`left_out` with `--json`), so the Games page can say so.
//!
//! `dsa key` puts into the app's window the same key input the window gets from the keyboard,
//! without moving the desktop's focus to it, so a game and its key map can be tried without
//! touching the desktop. With the app's key map on, the keys go through it and become touches;
//! with it off, they go to the app as key events. Keys are named without regard to case (`W`,
//! `Space`, `Up`, `F5`, `Num+`), and keys joined by `+` (`Ctrl+C`) or written as separate
//! words are pressed together, in the order written. `--hold` is how long they stay down, in
//! milliseconds; without it they are released at once. The window is the app's task that
//! holds the focus in Android, else its newest. The command ends once the keys are released;
//! an app with no open window is refused with the reason, and the exit code is not zero. The
//! key map's shortcuts are never taken from these keys. The window that took the keys answers
//! how: the command says how many went through the key map and how many as key events. It is
//! refused, with the reason and an exit code other than zero, when the window refused them
//! (its key map editor is open), and when no window manager runs or none shows the app's
//! window. With `--json` it prints `package`, `keys`, `hold_ms`, `mapped` and `key_events`.

use dsa_host_core::gamepads::{buttons, GamepadReport};
use dsa_host_core::host_api::{GamepadList, HostApiClient};
use dsa_host_core::key_map::{self, KeyMap};
use dsa_host_core::keys::PressedKeys;
use serde_json::{json, Value};

use super::{base64, print_line, Invocation};

/// What `dsa gamepads` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GamepadsAction {
    List,
    Watch,
    Android(String, bool),
    Rumble(String),
}

/// What `dsa keymap` does.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyMapAction {
    List,
    Show(String),
    Turn(String, bool),
    Delete(String),
    Export(String, String),
    Import(String),
}

/// What `dsa key` presses: the app, its keys (the guest's key codes, in the order they go
/// down) with the names they were written as, and how long they are held.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeyPress {
    pub package: String,
    pub key_codes: Vec<u32>,
    pub names: Vec<String>,
    pub hold_ms: u32,
}

/// The usage of the commands, for their errors.
pub const GAMEPADS_USAGE: &str =
    "dsa gamepads [list | watch | android <key> on|off | rumble <key>] [--json]";
pub const KEYMAP_USAGE: &str = "dsa keymap [list | show <package> | on|off <package> | \
     delete <package> | export <package> <file> | import <file>] [--json]";
pub const KEY_USAGE: &str =
    "dsa key <package> <key>... [--hold <ms>] [--json], such as dsa key com.example.game W --hold 500";

fn on_off(value: &str) -> Option<bool> {
    match value.to_ascii_lowercase().as_str() {
        "on" | "true" | "yes" | "1" => Some(true),
        "off" | "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

/// The action the words after `dsa gamepads` name.
pub fn parse_gamepads(words: &[String]) -> Result<GamepadsAction, String> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    match words.as_slice() {
        [] | ["list"] => Ok(GamepadsAction::List),
        ["watch"] => Ok(GamepadsAction::Watch),
        ["android", key, value] => match on_off(value) {
            Some(on) => Ok(GamepadsAction::Android(key.to_string(), on)),
            None => Err(format!(
                "dsa gamepads android takes on or off, not {value:?}\n{GAMEPADS_USAGE}"
            )),
        },
        ["rumble", key] => Ok(GamepadsAction::Rumble(key.to_string())),
        _ => Err(GAMEPADS_USAGE.into()),
    }
}

/// The action the words after `dsa keymap` name.
pub fn parse_keymap(words: &[String]) -> Result<KeyMapAction, String> {
    let words: Vec<&str> = words.iter().map(String::as_str).collect();
    let package = |name: &str| {
        if super::is_package_name(name) {
            Ok(name.to_string())
        } else {
            Err(format!(
                "{name:?} is not a package name, such as com.example.game\n{KEYMAP_USAGE}"
            ))
        }
    };
    match words.as_slice() {
        [] | ["list"] => Ok(KeyMapAction::List),
        ["show", name] => Ok(KeyMapAction::Show(package(name)?)),
        ["delete", name] => Ok(KeyMapAction::Delete(package(name)?)),
        ["export", name, file] => Ok(KeyMapAction::Export(package(name)?, file.to_string())),
        ["import", file] => Ok(KeyMapAction::Import(file.to_string())),
        [value, name] if on_off(value).is_some() => Ok(KeyMapAction::Turn(
            package(name)?,
            on_off(value).unwrap_or(false),
        )),
        _ => Err(KEYMAP_USAGE.into()),
    }
}

/// What the words after `dsa key` press, held for `hold` milliseconds (the value of `--hold`;
/// without it the keys are released at once): the app's package, then the keys' names, each
/// word one key or keys joined by `+`, all pressed together.
pub fn parse_key(words: &[String], hold: Option<&str>) -> Result<KeyPress, String> {
    let Some((package, names)) = words.split_first() else {
        return Err(format!(
            "dsa key needs the app's package and the keys\n{KEY_USAGE}"
        ));
    };
    if !super::is_package_name(package) {
        return Err(format!(
            "{package:?} is not a package name, such as com.example.game\n{KEY_USAGE}"
        ));
    }
    if names.is_empty() {
        return Err(format!("dsa key needs the keys to press\n{KEY_USAGE}"));
    }
    let words: Vec<&str> = names.iter().map(String::as_str).collect();
    let key_codes = dsa_host_core::keys::parse_key_names(&words)?;
    let hold_ms = match hold {
        None => 0,
        Some(value) => value.parse::<u32>().map_err(|_| {
            format!(
                "--hold takes the milliseconds to hold the keys, such as --hold 500, not {value:?}"
            )
        })?,
    };
    Ok(KeyPress {
        package: package.clone(),
        key_codes,
        names: names.to_vec(),
        hold_ms,
    })
}

/// Presses the keys in the app's window through the service, which answers once they are
/// released, and says what it pressed. An app with no open window is refused with the reason.
pub fn press_key(
    invocation: &Invocation,
    client: HostApiClient,
    press: KeyPress,
) -> Result<String, String> {
    let pressed = client
        .press_keys(&press.package, &press.key_codes, press.hold_ms)
        .map_err(|e| e.to_string())?;
    Ok(key_press_text(&press, pressed, invocation.json))
}

/// What `dsa key` prints once the keys were released: what was pressed, and how the window
/// took it, as its answer says.
pub fn key_press_text(press: &KeyPress, pressed: PressedKeys, json: bool) -> String {
    if json {
        return json!({
            "package": press.package,
            "keys": press.names,
            "hold_ms": press.hold_ms,
            "mapped": pressed.mapped,
            "key_events": pressed.key_events,
        })
        .to_string();
    }
    let held = if press.hold_ms > 0 {
        format!(" for {} ms", press.hold_ms)
    } else {
        String::new()
    };
    format!(
        "Pressed {} in {}{held}, and released: {} through the key map, {} as key events",
        press.names.join(" "),
        press.package,
        pressed.mapped,
        pressed.key_events
    )
}

/// The names of the buttons `held` holds, as the Games page's test shows them.
pub fn held_buttons(held: u32) -> Vec<&'static str> {
    const NAMES: [(u32, &str); 15] = [
        (buttons::A, "A"),
        (buttons::B, "B"),
        (buttons::X, "X"),
        (buttons::Y, "Y"),
        (buttons::LEFT_SHOULDER, "LB"),
        (buttons::RIGHT_SHOULDER, "RB"),
        (buttons::BACK, "Back"),
        (buttons::START, "Start"),
        (buttons::GUIDE, "Guide"),
        (buttons::LEFT_THUMB, "LS"),
        (buttons::RIGHT_THUMB, "RS"),
        (buttons::DPAD_UP, "Up"),
        (buttons::DPAD_DOWN, "Down"),
        (buttons::DPAD_LEFT, "Left"),
        (buttons::DPAD_RIGHT, "Right"),
    ];
    NAMES
        .iter()
        .filter(|(bit, _)| held & bit != 0)
        .map(|(_, name)| *name)
        .collect()
}

fn report_json(report: &GamepadReport) -> Value {
    let state = &report.state;
    json!({
        "key": report.details.key,
        "name": report.info.name,
        "interface": report.details.interface_name,
        "link": report.details.link.name(),
        "battery_percent": report.details.battery_percent,
        "rumble": report.info.rumble,
        "android": report.android,
        "pad_id": report.info.pad_id,
        "state": {
            "buttons": state.buttons,
            "held": held_buttons(state.buttons),
            "left_x": state.left_x,
            "left_y": state.left_y,
            "right_x": state.right_x,
            "right_y": state.right_y,
            "left_trigger": state.left_trigger,
            "right_trigger": state.right_trigger,
        },
    })
}

/// The controller list as `dsa gamepads` prints it.
pub fn gamepads_text(list: &GamepadList, json: bool) -> String {
    if json {
        let controllers: Vec<Value> = list.controllers.iter().map(report_json).collect();
        return json!({ "watched": list.watched, "controllers": controllers }).to_string();
    }
    if !list.watched {
        return "No window manager of yours reads the controllers; sign in to your desktop".into();
    }
    if list.controllers.is_empty() {
        return "No game controller is connected".into();
    }
    list.controllers
        .iter()
        .map(|report| {
            let battery = report
                .details
                .battery_percent
                .map(|percent| format!(", battery {percent}%"))
                .unwrap_or_default();
            format!(
                "{} ({}, {} {}{battery}): {} Android [{}]",
                report.info.name,
                report.details.key,
                report.details.interface_name,
                report.details.link.name(),
                if report.android { "in" } else { "not in" },
                held_buttons(report.state.buttons).join(" "),
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// How long `dsa gamepads rumble` runs the motors.
const TEST_RUMBLE_MS: u32 = 500;

pub fn gamepads(
    invocation: &Invocation,
    mut client: HostApiClient,
    action: GamepadsAction,
) -> Result<String, String> {
    let list = match action {
        GamepadsAction::List => client.gamepads(),
        GamepadsAction::Android(key, on) => client.set_gamepad_android(&key, on),
        GamepadsAction::Rumble(key) => {
            client
                .test_gamepad_rumble(&key, 40_000, 40_000, TEST_RUMBLE_MS)
                .map_err(|e| e.to_string())?;
            return Ok(if invocation.json {
                json!({ "rumbled": key }).to_string()
            } else {
                format!("Rumbled {key}")
            });
        }
        GamepadsAction::Watch => {
            // The service sends the list each time it changes; nothing is asked again.
            let (mut list, mut changes) = client.watch_gamepad_list().map_err(|e| e.to_string())?;
            let stdout = std::io::stdout();
            let mut out = stdout.lock();
            let mut last: Option<String> = None;
            loop {
                let line = gamepads_text(&list, invocation.json);
                if last.as_deref() != Some(line.as_str()) {
                    if !print_line(&mut out, &line) {
                        return Ok(String::new());
                    }
                    last = Some(line);
                }
                list = changes.changed().map_err(|e| e.to_string())?;
            }
        }
    }
    .map_err(|e| e.to_string())?;
    Ok(gamepads_text(&list, invocation.json))
}

/// How this host writes the key map's shortcuts, which name a mouse view: Command on a Mac,
/// Ctrl elsewhere, as its windows take them.
const SHORTCUTS: key_map::ShortcutStyle = if cfg!(target_os = "macos") {
    key_map::ShortcutStyle::Command
} else {
    key_map::ShortcutStyle::Control
};

fn control_json(control: &key_map::KeyControl) -> Value {
    let mut value = serde_json::to_value(control).unwrap_or(Value::Null);
    if let Value::Object(fields) = &mut value {
        fields.insert(
            "label".into(),
            json!(key_map::control_label_in(control, SHORTCUTS)),
        );
    }
    value
}

/// The maps as `--json` prints them: `maps`, each with its app's name and icon.
fn key_maps_json(maps: &[KeyMap], apps: &[dsa_host_core::tasks::AppInfo]) -> Value {
    let app = |package: &str| apps.iter().find(|app| app.package_name == package);
    let maps: Vec<Value> = maps
        .iter()
        .map(|map| {
            let found = app(&map.package_name);
            json!({
                "package": map.package_name,
                "label": found.map(|app| app.label.clone()).unwrap_or_default(),
                "icon_png": found.map(|app| base64(&app.icon_png)).unwrap_or_default(),
                "on": map.on,
                "controls": map.controls.iter().map(control_json).collect::<Vec<_>>(),
            })
        })
        .collect();
    json!({ "maps": maps })
}

/// What `dsa keymap import` prints: the maps, and how many of the file's controls it left out
/// because they had no key or mouse button (`left_out` with `--json`, a line otherwise).
pub fn imported_text(
    maps: &[KeyMap],
    apps: &[dsa_host_core::tasks::AppInfo],
    json: bool,
    left_out: usize,
) -> String {
    if json {
        let mut value = key_maps_json(maps, apps);
        value["left_out"] = json!(left_out);
        return value.to_string();
    }
    let text = key_maps_text(maps, apps, false);
    if left_out == 0 {
        return text;
    }
    format!(
        "{text}\nLeft out {left_out} control(s) with no key or mouse button, which would do \
         nothing"
    )
}

/// The key maps as `dsa keymap` prints them, each named as Android names its app.
pub fn key_maps_text(
    maps: &[KeyMap],
    apps: &[dsa_host_core::tasks::AppInfo],
    json: bool,
) -> String {
    if json {
        return key_maps_json(maps, apps).to_string();
    }
    let app = |package: &str| apps.iter().find(|app| app.package_name == package);
    if maps.is_empty() {
        return "No app has a key map yet; open one on the game's window with Ctrl+Shift+E or \
                its window menu"
            .into();
    }
    maps.iter()
        .map(|map| {
            let label = app(&map.package_name)
                .map(|app| app.label.clone())
                .unwrap_or_default();
            let controls: Vec<String> = map
                .controls
                .iter()
                .map(|control| {
                    let mut line = format!(
                        "{} {}",
                        control.kind.name(),
                        key_map::control_label_in(control, SHORTCUTS)
                    );
                    if control.kind == key_map::ControlKind::MouseView {
                        line.push(' ');
                        line.push_str(&key_map::sensitivity_label(control.sensitivity));
                    }
                    if control.mouse_button == key_map::LEFT_BUTTON {
                        line.push_str(" (only while the mouse view is on)");
                    }
                    line
                })
                .collect();
            format!(
                "{label} ({}): {}, {}",
                map.package_name,
                if map.on { "on" } else { "off" },
                if controls.is_empty() {
                    "no controls".to_string()
                } else {
                    controls.join(", ")
                }
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn keymap(
    invocation: &Invocation,
    mut client: HostApiClient,
    action: KeyMapAction,
) -> Result<String, String> {
    let maps = client.key_maps().map_err(|e| e.to_string())?;
    let maps = match action {
        KeyMapAction::List => maps,
        KeyMapAction::Show(package) => vec![key_map::map_of(&maps, &package)],
        KeyMapAction::Turn(package, on) => {
            let map = KeyMap {
                on,
                ..key_map::map_of(&maps, &package)
            };
            client.set_key_map(&map).map_err(|e| e.to_string())?
        }
        KeyMapAction::Delete(package) => client
            .set_key_map(&KeyMap::empty(&package))
            .map_err(|e| e.to_string())?,
        KeyMapAction::Export(package, file) => {
            let map = key_map::map_of(&maps, &package);
            if map.controls.is_empty() {
                return Err(format!("{package} has no key map to export"));
            }
            std::fs::write(&file, key_map::export(&map))
                .map_err(|e| format!("writing {file}: {e}"))?;
            return Ok(if invocation.json {
                json!({ "exported": package, "file": file }).to_string()
            } else {
                format!("Exported the key map of {package} to {file}")
            });
        }
        KeyMapAction::Import(file) => {
            let text =
                std::fs::read_to_string(&file).map_err(|e| format!("reading {file}: {e}"))?;
            let (map, left_out) = key_map::import(&text)?;
            let maps = client.set_key_map(&map).map_err(|e| e.to_string())?;
            let apps = client.installed_apps().ok().flatten().unwrap_or_default();
            return Ok(imported_text(&maps, &apps, invocation.json, left_out));
        }
    };
    // The names and icons are the ones the service keeps; a map is listed without them when
    // Android has not said yet.
    let apps = client.installed_apps().ok().flatten().unwrap_or_default();
    Ok(key_maps_text(&maps, &apps, invocation.json))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn words(line: &str) -> Vec<String> {
        line.split_whitespace().map(str::to_string).collect()
    }

    #[test]
    fn fr44_an_import_says_how_many_controls_without_a_key_it_left_out() {
        let maps = [KeyMap::empty("com.example.game")];
        let json: Value = serde_json::from_str(&imported_text(&maps, &[], true, 2)).unwrap();
        assert_eq!(json["left_out"], 2);
        assert_eq!(json["maps"][0]["package"], "com.example.game");
        let none: Value = serde_json::from_str(&imported_text(&maps, &[], true, 0)).unwrap();
        assert_eq!(none["left_out"], 0);
        assert!(imported_text(&maps, &[], false, 2).contains("Left out 2 control(s)"));
        assert!(!imported_text(&maps, &[], false, 0).contains("Left out"));
    }

    #[test]
    fn fr44_the_key_map_list_names_a_mouse_view_and_its_sensitivity() {
        let mut view = key_map::KeyControl::new(key_map::ControlKind::MouseView, 0.6, 0.5);
        view.sensitivity = 1.5;
        let map = KeyMap {
            package_name: "com.example.game".into(),
            on: true,
            controls: vec![view],
        };
        // The shortcut as this host's windows take it: Command on a Mac, Ctrl elsewhere.
        let keys = key_map::MapShortcut::View.keys_in(SHORTCUTS);
        assert_eq!(
            keys,
            if cfg!(target_os = "macos") {
                "\u{21e7}\u{2318}M"
            } else {
                "Ctrl+Shift+M"
            }
        );
        let text = key_maps_text(std::slice::from_ref(&map), &[], false);
        assert!(
            text.contains(&format!("mouse-view {keys} \u{d7}1.5")),
            "{text}"
        );
        let json: Value =
            serde_json::from_str(&key_maps_text(std::slice::from_ref(&map), &[], true)).unwrap();
        let control = &json["maps"][0]["controls"][0];
        assert_eq!(control["kind"], "mouse-view");
        assert_eq!(control["sensitivity"], 1.5);
        assert_eq!(control["label"], keys);
    }

    #[test]
    fn fr44_the_key_map_list_says_the_left_button_works_only_with_the_mouse_view() {
        let fire = key_map::KeyControl {
            mouse_button: key_map::LEFT_BUTTON,
            ..key_map::KeyControl::new(key_map::ControlKind::Repeat, 0.8, 0.7)
        };
        let map = KeyMap {
            package_name: "com.example.game".into(),
            on: true,
            controls: vec![
                fire,
                key_map::KeyControl::new(key_map::ControlKind::MouseView, 0.5, 0.5),
            ],
        };
        let text = key_maps_text(std::slice::from_ref(&map), &[], false);
        assert!(
            text.contains("repeat LMB (only while the mouse view is on)"),
            "{text}"
        );
        let json: Value =
            serde_json::from_str(&key_maps_text(std::slice::from_ref(&map), &[], true)).unwrap();
        let control = &json["maps"][0]["controls"][0];
        assert_eq!(control["mouse_button"], 1);
        assert_eq!(control["label"], "LMB");
        // Exported and imported as it is.
        let (imported, left_out) = key_map::import(&key_map::export(&map)).unwrap();
        assert_eq!((imported, left_out), (map, 0));
    }

    #[test]
    fn fr44_gamepads_and_keymap_parse_their_actions() {
        assert_eq!(parse_gamepads(&[]).unwrap(), GamepadsAction::List);
        assert_eq!(
            parse_gamepads(&words("watch")).unwrap(),
            GamepadsAction::Watch
        );
        assert_eq!(
            parse_gamepads(&words("android xinput:0 off")).unwrap(),
            GamepadsAction::Android("xinput:0".into(), false)
        );
        assert!(parse_gamepads(&words("android xinput:0 maybe")).is_err());
        assert_eq!(
            parse_keymap(&words("on com.example.game")).unwrap(),
            KeyMapAction::Turn("com.example.game".into(), true)
        );
        assert_eq!(
            parse_keymap(&words("export com.example.game map.json")).unwrap(),
            KeyMapAction::Export("com.example.game".into(), "map.json".into())
        );
        assert!(parse_keymap(&words("on not/a/package")).is_err());
        assert!(parse_keymap(&words("frobnicate")).is_err());
    }

    #[test]
    fn fr44_dsa_key_reads_the_app_its_keys_and_the_hold() {
        use dsa_host_core::keys::keycode;
        let w = keycode::letter('w').unwrap();
        let c = keycode::letter('c').unwrap();
        let press = parse_key(&words("com.example.game W"), None).unwrap();
        assert_eq!(press.package, "com.example.game");
        assert_eq!(press.key_codes, vec![w]);
        assert_eq!(press.hold_ms, 0, "released at once");
        let press = parse_key(&words("com.example.game ctrl+c space"), Some("500")).unwrap();
        assert_eq!(press.key_codes, vec![keycode::CTRL_LEFT, c, keycode::SPACE]);
        assert_eq!(press.hold_ms, 500);
        let taken = PressedKeys {
            mapped: 1,
            key_events: 2,
        };
        assert_eq!(
            key_press_text(&press, taken, false),
            "Pressed ctrl+c space in com.example.game for 500 ms, and released: 1 through the \
             key map, 2 as key events"
        );
        let json: Value = serde_json::from_str(&key_press_text(&press, taken, true)).unwrap();
        assert_eq!(json["keys"][0], "ctrl+c");
        assert_eq!(json["hold_ms"], 500);
        assert_eq!(json["mapped"], 1);
        assert_eq!(json["key_events"], 2);
        for (wrong, hold) in [
            ("", None),
            ("com.example.game", None),
            ("not/a/package W", None),
            ("com.example.game Jump", None),
            ("com.example.game W", Some("soon")),
            ("com.example.game W", Some("-5")),
        ] {
            assert!(parse_key(&words(wrong), hold).is_err(), "{wrong} {hold:?}");
        }
        let unknown = parse_key(&words("com.example.game Jump"), None).unwrap_err();
        assert!(
            unknown.contains("Space"),
            "names the keys there are: {unknown}"
        );
    }

    #[test]
    fn fr44_the_list_names_each_controllers_interface_link_and_battery() {
        use dsa_host_core::gamepads::{GamepadDetails, GamepadInfo, GamepadLink, GamepadState};
        let pad = GamepadReport {
            info: GamepadInfo {
                pad_id: 0,
                name: "Wireless Controller".into(),
                vendor_id: 0x054c,
                product_id: 0x0ce6,
                rumble: true,
            },
            details: GamepadDetails {
                key: "bluetooth:aa:bb:cc:dd:ee:ff".into(),
                interface_name: "evdev".into(),
                link: GamepadLink::Bluetooth,
                battery_percent: Some(70),
            },
            android: true,
            state: GamepadState {
                pad_id: 0,
                buttons: buttons::A,
                ..GamepadState::default()
            },
        };
        let list = GamepadList {
            controllers: vec![pad],
            watched: true,
        };
        assert_eq!(
            gamepads_text(&list, false),
            "Wireless Controller (bluetooth:aa:bb:cc:dd:ee:ff, evdev bluetooth, battery 70%): \
             in Android [A]"
        );
        let json: Value = serde_json::from_str(&gamepads_text(&list, true)).unwrap();
        assert_eq!(json["watched"], true);
        assert_eq!(json["controllers"][0]["interface"], "evdev");
        assert_eq!(json["controllers"][0]["link"], "bluetooth");
        assert_eq!(json["controllers"][0]["battery_percent"], 70);
        assert_eq!(json["controllers"][0]["state"]["held"][0], "A");
        let unwatched = GamepadList {
            controllers: Vec::new(),
            watched: false,
        };
        assert!(gamepads_text(&unwatched, false).starts_with("No window manager"));
        assert_eq!(
            serde_json::from_str::<Value>(&gamepads_text(&unwatched, true)).unwrap()["watched"],
            false
        );
    }

    #[test]
    fn fr44_the_input_test_names_the_buttons_held() {
        assert_eq!(
            held_buttons(buttons::A | buttons::DPAD_LEFT | buttons::RIGHT_SHOULDER),
            vec!["A", "RB", "Left"]
        );
        assert!(held_buttons(0).is_empty());
    }
}
