//! The first setup of DSA Settings for Linux, without a display: the way through the steps `dsa
//! first-setup` describes, what is passed on to be done, how each part went, and that its texts
//! are in every installed language.

use std::collections::BTreeSet;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use dsa_settings_linux::api::{Dsa, Failure};
use dsa_settings_linux::guide::{store_text, Guide, Next, Phase};
use dsa_settings_linux::model::{Client, Settings};
use serde_json::{json, Value};

fn choice(id: &str, name: Option<&str>, chosen: bool, can: &str) -> Value {
    json!({
        "id": id, "name": name, "recommended": false, "unless": null, "chosen": chosen,
        "can": can, "needs_folder": id == "arm-own",
    })
}

fn recommended(mut choice: Value, unless: Option<&str>) -> Value {
    choice["recommended"] = true.into();
    choice["unless"] = unless.into();
    choice
}

fn step(id: &str, single: bool, choices: Vec<Value>) -> Value {
    json!({ "id": id, "single": single, "scrolls": id == "stores", "choices": choices })
}

fn status() -> Value {
    let play = Some("google-play");
    json!({ "due": true, "steps": [
        step("welcome", false, vec![]),
        step("google", true, vec![
            recommended(choice("google-play", Some("Google Play"), false, "choose"), None),
            choice("microg", Some("microG"), false, "choose"),
            choice("no-google", None, false, "choose"),
        ]),
        step("stores", false, vec![
            recommended(choice("aurora", Some("Aurora Store"), false, "choose"), play),
            recommended(choice("fdroid", Some("F-Droid"), true, "installed"), play),
            choice("epic", Some("Epic Games Store"), false, "managed"),
        ]),
        step("arm", true, vec![
            recommended(choice("arm-default", Some("Digitalis"), true, "choose"), None),
            choice("arm-own", None, false, "choose"),
        ]),
        step("computer", false, vec![choice("folder-Documents", None, true, "choose")]),
        step("check", false, vec![]),
    ]})
}

fn to_last(guide: &mut Guide) {
    while !guide.is_last() {
        assert!(matches!(guide.go_on(), Next::Shown | Next::Ask));
    }
    guide.take_downloads(Some(&json!({ "downloads": [] })));
}

fn title(guide: &Guide, id: &str) -> String {
    let mut choices = guide.steps.iter().flat_map(|step| &step.choices);
    choices
        .find(|choice| choice.id == id)
        .unwrap()
        .title
        .clone()
}

fn is_recommended(guide: &Guide, id: &str) -> bool {
    let mut choices = guide.steps.iter().flat_map(|step| &step.choices);
    guide.is_recommended(choices.find(|choice| choice.id == id).unwrap())
}

#[test]
fn fr17_the_first_setup_goes_through_its_steps_and_back() {
    let mut guide = Guide::read(&status());
    assert_eq!(guide.current().id, "welcome");
    assert!(!guide.can_go_back());
    // A step that was not reached cannot be opened from the list.
    assert!(!guide.can_open(3));
    guide.open(3);
    assert_eq!(guide.current().id, "welcome");
    to_last(&mut guide);
    assert_eq!(guide.next_text().unwrap(), "Apply and finish");
    let answers: Vec<String> = guide
        .summary()
        .into_iter()
        .map(|(_, answer)| answer)
        .collect();
    assert_eq!(
        answers,
        [
            "Nothing chosen",
            "F-Droid",
            "Default translator (Digitalis)",
            "Documents"
        ]
    );
    assert!(!guide.open(1), "nothing is asked for a step in the middle");
    assert_eq!(guide.next_text().unwrap(), "Next");
    guide.back();
    assert_eq!(guide.current().id, "welcome");
}

#[test]
fn fr17_it_opens_by_itself_only_while_the_service_says_it_is_due() {
    assert!(Settings::read(&json!({ "first_setup_due": true })).first_setup_due);
    assert!(!Settings::read(&json!({ "first_setup_due": false })).first_setup_due);
    assert!(!Settings::read(&json!({})).first_setup_due);
}

#[test]
fn fr32_one_of_google_play_and_microg_is_chosen_and_none_beforehand() {
    let mut guide = Guide::read(&status());
    assert!(guide.steps[1].choices.iter().all(|choice| !choice.chosen));
    assert!(is_recommended(&guide, "google-play") && is_recommended(&guide, "aurora"));
    guide.choose("microg", true);
    guide.choose("google-play", true);
    let chosen: Vec<&str> = guide.steps[1]
        .choices
        .iter()
        .filter(|choice| choice.chosen)
        .map(|choice| choice.id.as_str())
        .collect();
    assert_eq!(chosen, ["google-play"]);
    // Aurora Store is recommended to somebody who does not take Google Play.
    assert!(!is_recommended(&guide, "aurora"));
}

#[test]
fn fr45_what_is_managed_or_installed_does_not_move() {
    let mut guide = Guide::read(&status());
    guide.choose("epic", true);
    guide.choose("fdroid", false);
    let stores = &guide.steps[2].choices;
    assert!(stores[1].chosen && !stores[1].can_change);
    assert!(!stores[2].chosen);
    assert_eq!(stores[2].note, "Managed by your organization");
}

#[test]
fn fr25_the_default_translator_goes_by_its_name_and_the_users_own_needs_a_folder() {
    let mut guide = Guide::read(&status());
    assert_eq!(
        title(&guide, "arm-default"),
        "Default translator (Digitalis)"
    );
    let mut unnamed = status();
    unnamed["steps"][3]["choices"][0]["name"] = Value::Null;
    assert_eq!(
        title(&Guide::read(&unnamed), "arm-default"),
        "Default translator"
    );

    guide.choose("arm-own", true);
    while guide.current().id != "arm" {
        guide.go_on();
    }
    let Next::Stay(why) = guide.go_on() else {
        panic!("it went on without the folder")
    };
    assert!(why.contains("folder"), "{why}");
    guide.take_folder("arm-own", "/home/me/mine".into());
    to_last(&mut guide);
    assert_eq!(
        guide.command("apply"),
        [
            "first-setup",
            "apply",
            "fdroid",
            "arm-own",
            "folder-Documents",
            "--arm-folder",
            "/home/me/mine",
            "--cancel-with-input",
            "--yes",
            "--json"
        ]
    );
}

#[test]
fn fr17_the_last_step_says_what_is_downloaded_from_whom_and_whose_terms_apply() {
    let mut guide = Guide::read(&status());
    guide.choose("google-play", true);
    while !guide.is_last() {
        guide.go_on();
    }
    assert_eq!(guide.phase, Phase::Asking);
    guide.take_downloads(Some(&json!({ "downloads": [
        { "id": "aurora", "from": "auroraoss.com", "size": null, "terms_url": null },
        { "id": "google-play", "from": "LiteGapps", "size": 314_572_800,
          "terms_url": "https://policies.google.com/terms" },
    ]})));
    assert_eq!(guide.downloads[0].detail, "From auroraoss.com");
    assert_eq!(guide.downloads[1].title, "Google Play");
    assert_eq!(guide.downloads[1].detail, "From LiteGapps, 300 MB");
    assert_eq!(
        guide.downloads[1].terms.as_deref(),
        Some("https://policies.google.com/terms")
    );
    assert_eq!(guide.next_text().unwrap(), "Get and start");
}

#[test]
fn fr17_a_part_that_failed_says_why_and_is_done_when_tried_again() {
    let mut guide = Guide::read(&status());
    to_last(&mut guide);
    assert_eq!(guide.go_on(), Next::Work);
    for line in [
        json!({ "tasks": ["computer", "aurora", "restart"] }),
        json!({ "task": "computer", "state": "done" }),
        json!({ "task": "aurora", "state": "working", "percent": 40 }),
    ] {
        guide.take_line(&line);
    }
    assert_eq!(guide.tasks[1].state_text(), "In progress, 40%");
    assert_eq!(guide.next_text(), None);
    for line in [
        json!({ "task": "aurora", "state": "failed", "problem": "the server is away" }),
        json!({ "task": "restart", "state": "not-needed" }),
        json!({ "finished": true, "failed": 1, "canceled": false }),
    ] {
        guide.take_line(&line);
    }
    guide.ended();
    let states: Vec<String> = guide.tasks.iter().map(|task| task.state_text()).collect();
    assert_eq!(states, ["Done", "Not done: the server is away"]);
    assert_eq!(guide.phase, Phase::Failed);
    assert_eq!(guide.next_text().unwrap(), "Try again");
    assert_eq!(guide.go_on(), Next::Work);
    guide.take_line(&json!({ "finished": true, "failed": 0, "canceled": false }));
    assert_eq!(guide.phase, Phase::Done);
    assert_eq!(guide.result(), "Everything is done.");
}

#[test]
fn fr17_canceling_says_what_stays_and_a_dsa_that_ended_can_be_tried_again() {
    let mut guide = Guide::read(&status());
    to_last(&mut guide);
    guide.go_on();
    assert_eq!(guide.leave_text(), "Cancel");
    guide.stop();
    assert_eq!(guide.leave_text(), "Stopping");
    guide.take_line(&json!({ "finished": true, "failed": 0, "canceled": true }));
    guide.ended();
    assert_eq!(guide.phase, Phase::Canceled);
    assert!(guide.result().starts_with("Canceled."));

    guide.go_on();
    guide.ended();
    assert_eq!(guide.phase, Phase::Failed);
}

#[test]
fn fr17_closing_it_is_told_to_the_service_alone() {
    struct Fake(Mutex<Vec<String>>);
    impl Dsa for Fake {
        fn run(&self, args: &[String]) -> Result<String, Failure> {
            self.0.lock().unwrap().push(args.join(" "));
            Ok(status().to_string())
        }
    }
    let fake = Arc::new(Fake(Mutex::default()));
    let client = Client::new(fake.clone(), fake.clone(), false);
    assert_eq!(client.first_setup().unwrap().steps.len(), 6);
    client.close_first_setup().unwrap();
    assert_eq!(
        *fake.0.lock().unwrap(),
        ["first-setup status --json", "first-setup close --json"]
    );
}

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// The English texts that `code` gives [`tr`](dsa_settings_linux::i18n::tr) and `trf`.
fn texts_of(code: &str) -> BTreeSet<String> {
    let mut texts = BTreeSet::new();
    for (at, _) in code.match_indices("tr(").chain(code.match_indices("trf(")) {
        let rest = code[at..].split_once('(').unwrap().1.trim_start();
        if rest.starts_with('"') {
            let mut json = serde_json::Deserializer::from_str(rest).into_iter::<String>();
            texts.insert(json.next().unwrap().unwrap());
        }
    }
    texts
}

#[test]
fn fr17_the_texts_of_the_first_setup_are_in_every_language() {
    let read = |path: &str| std::fs::read_to_string(crate_dir().join(path)).unwrap();
    let mut texts = texts_of(&read("src/guide.rs"));
    texts.extend(texts_of(&read("src/ui/guide.rs")));
    assert!(texts.len() > 60, "{}", texts.len());
    for language in read("po/LINGUAS")
        .split_whitespace()
        .filter(|l| !l.starts_with('#'))
    {
        let catalogue = read(&format!("po/{language}.po"));
        let ids: BTreeSet<String> = catalogue
            .lines()
            .filter_map(|line| line.strip_prefix("msgid "))
            .map(|id| serde_json::from_str(id.trim()).unwrap())
            .collect();
        let missing: Vec<&String> = texts.difference(&ids).collect();
        assert!(missing.is_empty(), "po/{language}.po lacks {missing:?}");
    }
}

#[test]
fn fr43_every_store_says_what_it_is() {
    use dsa_host_core::alt_stores::{Role, ALL};
    for id in ALL.into_iter().filter(|id| id.store().role == Role::Store) {
        assert!(!store_text(id.code()).is_empty(), "{}", id.code());
    }
}
