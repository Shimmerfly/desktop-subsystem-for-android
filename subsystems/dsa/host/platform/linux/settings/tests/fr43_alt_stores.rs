//! The alternative stores item of DSA Settings for Linux, without a display: the requests it
//! makes through `dsa stores`, what it reads from the answers, what each row says, and that its
//! texts are in every installed language.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dsa_settings_linux::api::{Dsa, Failure, Problem};
use dsa_settings_linux::model::{AltStore, Client};
use dsa_settings_linux::view;
use serde_json::json;

struct Fake {
    calls: Mutex<Vec<Vec<String>>>,
    answer: String,
}

impl Dsa for Fake {
    fn run(&self, args: &[String]) -> Result<String, Failure> {
        self.calls.lock().unwrap().push(args.to_vec());
        Ok(self.answer.clone())
    }
}

fn answer(aurora_installed: bool) -> serde_json::Value {
    json!({"stores": [
        {"id": "onestore", "name": "ONE store", "package": "com.skt.skaf.A000Z00040",
         "homepage": "https://m.onestore.co.kr/", "installed": false, "version": ""},
        {"id": "aurora", "name": "Aurora Store", "package": "com.aurora.store",
         "homepage": "https://auroraoss.com/", "installed": aurora_installed,
         "version": if aurora_installed { "4.8.4" } else { "" }},
        {"id": "fdroid", "name": "F-Droid", "package": "org.fdroid.fdroid",
         "homepage": "https://f-droid.org/", "installed": false, "version": ""},
    ]})
}

fn client(answer: serde_json::Value) -> (Arc<Fake>, Client) {
    let fake = Arc::new(Fake {
        calls: Mutex::new(Vec::new()),
        answer: answer.to_string(),
    });
    (fake.clone(), Client::new(fake.clone(), fake, false))
}

#[test]
fn fr43_the_item_reads_each_store_and_installs_through_dsa_stores() {
    let (fake, client) = client(answer(true));
    let stores = client.stores().unwrap();
    assert_eq!(
        stores.iter().map(|s| s.name.as_str()).collect::<Vec<_>>(),
        ["ONE store", "Aurora Store", "F-Droid"]
    );
    assert!(stores[1].installed);
    assert_eq!(stores[1].version, "4.8.4");
    assert!(!stores[1].can_install(false));
    assert!(stores[1].can_open(false));
    assert!(stores[0].can_install(false));
    assert!(!stores[0].can_install(true));
    client.install_store("fdroid").unwrap();
    let calls = fake.calls.lock().unwrap().clone();
    assert_eq!(calls[0], ["stores", "status", "--json"]);
    assert_eq!(calls[1], ["stores", "install", "fdroid", "--json"]);
}

#[test]
fn fr43_each_row_says_where_its_store_stands() {
    let stores = AltStore::read_all(&answer(true));
    assert_eq!(
        view::alt_store_status(&stores[0], false, None),
        "Not installed"
    );
    assert_eq!(
        view::alt_store_status(&stores[1], false, None),
        "Installed, version 4.8.4"
    );
    assert_eq!(
        view::alt_store_status(&stores[0], true, None),
        "Downloading and installing\u{2026}"
    );
    let refused = Failure::new(Problem::Refused, "signed by another certificate");
    let text = view::alt_store_status(&stores[2], false, Some(&refused));
    assert!(text.starts_with("Not installed: "), "{text}");
    assert!(text.contains("signed by another certificate"), "{text}");
    // A service from before `dsa stores` still leaves every store offered.
    assert_eq!(AltStore::read_all(&json!({})), AltStore::defaults());
    assert_eq!(
        AltStore::defaults()
            .iter()
            .map(|s| s.id.as_str())
            .collect::<Vec<_>>(),
        [
            "microg",
            "onestore",
            "aurora",
            "fdroid",
            "epic",
            "appgallery",
            "taptap",
            "qooapp",
            "apkpure",
            "droidify",
            "neostore",
            "obtainium",
            "accrescent"
        ]
    );
}

#[test]
fn fr43_microg_is_told_apart_from_the_stores() {
    let of = |json: serde_json::Value| AltStore::read_all(&json);
    for stores in [
        AltStore::defaults(),
        of(json!({"stores": [
            {"id": "microg", "role": "foundation"}, {"id": "fdroid", "role": "store"},
        ]})),
    ] {
        assert!(stores[0].foundation && stores[0].id == "microg");
        assert!(stores[1..].iter().all(|store| !store.foundation));
    }
}

#[test]
fn fr43_microg_and_google_play_exclude_each_other() {
    // Google Play installed: microG's Install is off and its row says why.
    let stores = AltStore::read_all(&json!({"stores": [
        {"id": "fdroid", "name": "F-Droid", "package": "org.fdroid.fdroid",
         "homepage": "https://f-droid.org/", "installed": false, "version": "", "blocked_by": null},
        {"id": "microg", "name": "microG", "package": "com.google.android.gms",
         "homepage": "https://microg.org/", "installed": false, "version": "",
         "blocked_by": "google_play"},
    ]}));
    assert!(stores[0].can_install(false));
    assert!(!stores[1].can_install(false));
    assert_eq!(
        view::alt_store_status(&stores[1], false, None),
        "Not available while Google Play is installed: microG takes the same package names. Remove Google Play and restart Android first. That deletes its accounts and data."
    );
    // microG installed: Google Play's Install is off and the item says why.
    let gapps = |blocked_by: serde_json::Value| {
        dsa_settings_linux::model::Gapps::read(&json!({
            "package": null, "installed": false, "android": null, "restart_needed": false,
            "blocked_by": blocked_by,
            "terms_url": "https://policies.google.com/terms",
            "registration_url": "https://www.google.com/android/uncertified/",
        }))
    };
    let blocked = gapps(json!("microg"));
    assert!(blocked.blocked());
    assert!(!blocked.can_install(false));
    assert_eq!(
        view::gapps_blocked_text(&blocked),
        "Not available while microG is installed: Google Play takes the same package names. Remove microG and restart Android first. That deletes its accounts and data."
    );
    let free = gapps(serde_json::Value::Null);
    assert!(!free.blocked());
    assert!(free.can_install(false));
    assert_eq!(view::gapps_blocked_text(&free), "");
}

#[test]
fn fr43_microg_says_when_it_was_last_updated() {
    let microg = |installed: bool, updated: i64| {
        AltStore::read_all(&json!({"stores": [
            {"id": "microg", "role": "foundation", "installed": installed, "version": "0.3.20",
             "updated_unix_ms": updated},
        ]}))
        .remove(0)
    };
    let says = |store: &AltStore| view::alt_store_updated(store, |ms| format!("at {ms}"));
    assert_eq!(
        says(&microg(true, 1_798_600_000_000)).as_deref(),
        Some("Last updated: at 1798600000000")
    );
    // One from before this was recorded, and one that is gone.
    assert_eq!(says(&microg(true, 0)), None);
    assert_eq!(says(&microg(false, 1_798_600_000_000)), None);
}

#[test]
fn fr43_microg_waits_for_a_restart_and_is_removed_from_its_row() {
    let microg = |installed: bool, version: &str, waits: bool, user_app: bool| {
        AltStore::read_all(&json!({"stores": [
            {"id": "microg", "role": "foundation", "name": "microG",
             "package": "com.google.android.gms",
             "homepage": "https://microg.org/", "installed": installed, "version": version,
             "restart_needed": waits, "user_app": user_app, "blocked_by": null},
        ]}))
        .remove(0)
    };
    let says = |store: &AltStore| view::alt_store_status(store, false, None);
    // An app of the user's goes on working, and Install makes it a part of the system.
    let app = microg(true, "0.3.18", false, true);
    assert!(says(&app).starts_with("Installed as an app, version 0.3.18."));
    assert!(app.can_install(false) && app.can_open(false) && app.can_remove(false));
    let waiting = microg(true, "0.3.19", true, false);
    assert_eq!(
        says(&waiting),
        "Installed, version 0.3.19. Restart Android to apply this."
    );
    assert!(!waiting.can_install(false) && !waiting.can_open(false));
    assert!(waiting.can_remove(false) && !waiting.can_remove(true));
    let leaving = microg(false, "", true, false);
    assert_eq!(says(&leaving), "Removed. Restart Android to apply this.");
    assert!(!leaving.can_remove(false));
    // A store is removed from the app list.
    assert!(!AltStore::read_all(&answer(true))[1].can_remove(false));

    let (fake, client) = client(answer(false));
    client.remove_microg().unwrap();
    assert_eq!(
        fake.calls.lock().unwrap()[0],
        ["stores", "remove", "microg", "--json"]
    );
}

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn catalogue(path: &Path) -> BTreeMap<String, String> {
    let text = std::fs::read_to_string(path).unwrap();
    let mut entries = BTreeMap::new();
    let mut id: Option<String> = None;
    for line in text.lines() {
        if let Some(rest) = line.strip_prefix("msgid ") {
            id = Some(serde_json::from_str(rest.trim()).unwrap());
        } else if let Some(rest) = line.strip_prefix("msgstr ") {
            entries.insert(
                id.take().unwrap(),
                serde_json::from_str(rest.trim()).unwrap(),
            );
        }
    }
    entries
}

#[test]
fn fr43_alternative_store_strings_exist_in_every_language() {
    let texts = [
        "Alternative stores",
        "Replacement for Google services",
        "microG is not a store. Many apps use Google services for notifications and location, and microG takes their place so that those apps work without Google Play. Some apps do not work with it. It becomes part of Android from its next start. It cannot be installed together with Google Play, because both take the same package names.",
        "Last updated: {0}",
        "Remove microG",
        "Remove microG?",
        "The accounts and data you put into microG are deleted.\n\nThis applies from the next start of Android.",
        "The accounts and data you put into microG are deleted.\n\nThis applies at once.",
        "DSA downloads a store from its official site, checks who signed it, and installs it like any other app. DSA does not ship these stores, and each name is a trademark of its owner. Installed stores appear in the app list like any other app, and you uninstall them there.",
        "Installed, version {0}",
        "Installed, version {0}. Restart Android to apply this.",
        "Removed. Restart Android to apply this.",
        "Installed as an app, version {0}. Install it again to make it part of Android. Its data stays.",
        "Downloading and installing\u{2026}",
        "Not installed: {0}",
        "Not installed",
        "Installed",
        "Install",
        "Open",
        "Not available while Google Play is installed: microG takes the same package names. Remove Google Play and restart Android first. That deletes its accounts and data.",
        "Not available while microG is installed: Google Play takes the same package names. Remove microG and restart Android first. That deletes its accounts and data.",
    ];
    let linguas = std::fs::read_to_string(crate_dir().join("po/LINGUAS")).unwrap();
    for language in linguas.split_whitespace().filter(|l| !l.starts_with('#')) {
        let catalogue = catalogue(&crate_dir().join(format!("po/{language}.po")));
        for text in texts {
            let translated = catalogue
                .get(text)
                .unwrap_or_else(|| panic!("po/{language}.po has no translation of {text:?}"));
            assert!(!translated.is_empty(), "{language}: {text:?}");
            if text.contains("{0}") {
                assert!(translated.contains("{0}"), "{language}: {translated}");
            }
        }
    }
}
