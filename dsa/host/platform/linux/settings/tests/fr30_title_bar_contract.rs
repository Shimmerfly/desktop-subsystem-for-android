//! The "Draw in the title bar" switch of each app, on the Apps page of DSA Settings for Linux,
//! without a display: as read from and sent to `dsa`.

use std::sync::{Arc, Mutex};

use dsa_settings_linux::api::{Dsa, Failure, Problem};
use dsa_settings_linux::model::Client;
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

#[test]
fn fr30_the_title_bar_contract_switch_is_read_and_changed() {
    let fake = Fake::new(&[
        (
            "app-window --json",
            json!({
                "apps": [
                    {"package": "org.mozilla.firefox", "fixed_size": true, "start_size": null,
                     "title_bar_contract": false},
                    {"package": "org.example.browser", "fixed_size": false, "start_size": null,
                     "title_bar_contract": true},
                    {"package": "com.example.notes", "fixed_size": true, "start_size": null},
                ],
                "title_bar_contract_by_default": ["org.mozilla.firefox", ""],
            }),
        ),
        (
            "app-window com.example.notes --title-bar-contract on --json",
            json!({"apps": [{"package": "com.example.notes", "fixed_size": true,
                             "start_size": null, "title_bar_contract": true}]}),
        ),
        (
            "app-window org.mozilla.firefox --title-bar-contract on --json",
            json!({"apps": []}),
        ),
        (
            "app-window com.example.reader --fixed-size on --start-size auto --dpi-scaling auto --json",
            json!({"apps": []}),
        ),
    ]);
    let c = client(fake.clone());
    let list = c.app_window_list().unwrap();
    assert_eq!(list.title_bar_contract_by_default, ["org.mozilla.firefox"]);
    let listed = |package: &str| {
        list.title_bar_contract_by_default
            .iter()
            .any(|listed| listed == package)
    };
    let window = |package: &str| list.apps.iter().find(|w| w.package == package);
    // On, off, and an entry from a dsa that does not name the switch, which is off.
    assert!(window("org.example.browser").unwrap().title_bar_contract);
    assert!(!window("org.mozilla.firefox").unwrap().title_bar_contract);
    assert!(!window("com.example.notes").unwrap().title_bar_contract);
    // An app on the list, with no choice of the user's, shows as on; any other app as off. The
    // user's choice wins over the list.
    assert!(view::draws_in_title_bar(
        None,
        listed("org.mozilla.firefox")
    ));
    assert!(!view::draws_in_title_bar(
        window("org.mozilla.firefox"),
        listed("org.mozilla.firefox")
    ));
    assert!(view::draws_in_title_bar(
        window("org.example.browser"),
        listed("org.example.browser")
    ));
    assert!(!view::draws_in_title_bar(
        None,
        listed("com.example.reader")
    ));

    // The switch is sent on its own, so the app's other window settings stay as they are.
    c.set_app_title_bar_contract("com.example.notes", true)
        .unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        "app-window com.example.notes --title-bar-contract on --json"
    );
    c.set_app_title_bar_contract("org.mozilla.firefox", true)
        .unwrap();
    assert_eq!(
        fake.calls().last().unwrap(),
        "app-window org.mozilla.firefox --title-bar-contract on --json"
    );
    // Changing another window setting never sends the switch, so an app keeps following the
    // list.
    c.set_app_window(
        "com.example.reader",
        true,
        None,
        dsa_settings_linux::model::DpiScaling::Auto,
    )
    .unwrap();
    assert!(!fake
        .calls()
        .last()
        .unwrap()
        .contains("--title-bar-contract"));
}

#[test]
fn fr30_a_dsa_that_names_no_title_bar_contract_list_lets_no_app_draw_in_the_title_bar() {
    let fake = Fake::new(&[("app-window --json", json!({"apps": []}))]);
    let list = client(fake).app_window_list().unwrap();
    assert!(list.title_bar_contract_by_default.is_empty());
    assert!(!view::draws_in_title_bar(None, false));
}
