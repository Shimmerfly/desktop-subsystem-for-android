//! The Games page of DSA Settings for Linux, without a display: the keep game focus list as
//! read from `dsa games`, Add app and Remove as sent to it, and what the rows say.

use std::sync::{Arc, Mutex};

use dsa_settings_linux::api::{Dsa, Failure, Problem};
use dsa_settings_linux::model::{Client, GameApp, GAMES_WATCH};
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
    assert_eq!(
        GameApp::read_watch_line("{\"apps\":[]}"),
        Some(Vec::new())
    );
}

#[test]
fn fr44_the_games_page_is_in_the_sidebar() {
    assert!(Page::ALL.contains(&Page::Games));
    assert_eq!(Page::Games.title(), "Games");
}
