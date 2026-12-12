//! The Management item of DSA Settings for Linux and the organization's locks, without a
//! display: what the app reads of the install policy and of what the organization manages, the
//! requests it makes through `dsa settings`, what the rows say, that every managed setting is
//! locked, that the page follows changes on the service's watch, and that its texts are in
//! every installed language.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use dsa_settings_linux::api::{Dsa, Failure, Problem};
use dsa_settings_linux::model::{managed_names, Client, Settings};
use dsa_settings_linux::view;
use serde_json::json;

const CERT: &str = "4f3c2b1a00112233445566778899aabbccddeeff00112233445566778899aabb";

/// A stand-in for the service: it records each command line and gives the answer the test set
/// for it.
struct Fake {
    calls: Mutex<Vec<String>>,
    answers: Vec<(String, Result<String, String>)>,
}

impl Fake {
    fn new(answers: &[(&str, Result<serde_json::Value, &str>)]) -> Arc<Fake> {
        Arc::new(Fake {
            calls: Mutex::new(Vec::new()),
            answers: answers
                .iter()
                .map(|(line, answer)| {
                    let answer = match answer {
                        Ok(json) => Ok(json.to_string()),
                        Err(error) => Err(error.to_string()),
                    };
                    (line.to_string(), answer)
                })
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
            Some((_, Ok(out))) => Ok(out.clone()),
            Some((_, Err(error))) => Err(Failure::from_client(error)),
            None => Err(Failure::new(
                Problem::Refused,
                format!("no answer for {line}"),
            )),
        }
    }
}

fn crate_dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

fn source(file: &str) -> String {
    std::fs::read_to_string(crate_dir().join("src").join(file))
        .unwrap()
        .replace("\r\n", "\n")
}

#[test]
fn fr45_the_app_reads_the_install_policy_and_what_the_organization_manages() {
    let settings = Settings::read(&json!({
        "install_policy": "no-sideload",
        "install_allowlist": [format!("{CERT} com.example.notes")],
        "managed": ["install-policy", "developer-mode", "alternative-stores"],
        "alternative_stores_allowed": false,
        "google_play_allowed": true,
    }));
    assert_eq!(settings.install_policy, "no-sideload");
    assert_eq!(
        settings.install_allowlist,
        [format!("{CERT} com.example.notes")]
    );
    assert!(settings.is_managed(managed_names::INSTALL_POLICY));
    assert!(settings.is_managed(managed_names::DEVELOPER_MODE));
    assert!(settings.is_managed(managed_names::ALTERNATIVE_STORES));
    assert!(!settings.is_managed(managed_names::ROOT_ELEVATION));
    assert!(!settings.alternative_stores_allowed);
    assert!(settings.google_play_allowed);

    // A service from before the install policy says nothing of it: open, an empty allowlist,
    // nothing managed and every store allowed.
    let older = Settings::read(&json!({ "version": "1.0.0" }));
    assert_eq!(older.install_policy, "open");
    assert!(older.install_allowlist.is_empty());
    assert!(older.managed.is_empty());
    assert!(older.alternative_stores_allowed);
    assert!(older.google_play_allowed);
}

#[test]
fn fr45_the_install_policy_and_the_allowlist_change_through_dsa_settings() {
    let entry = format!("{CERT} com.example.notes");
    let add = format!("settings set install-allowlist-add {entry} --json");
    let remove = format!("settings set install-allowlist-remove {entry} --json");
    let user = Fake::new(&[
        (
            "settings set install-policy allowlist --json",
            Ok(json!({ "install_policy": "allowlist" })),
        ),
        (
            "settings set install-policy open --json",
            Err("dsa: the install policy was not loosened: an administrator's approval was not given"),
        ),
        (
            add.as_str(),
            Ok(json!({ "install_allowlist": [entry.clone()] })),
        ),
        (remove.as_str(), Ok(json!({ "install_allowlist": [] }))),
    ]);
    let elevated = Fake::new(&[]);
    let c = Client::new(user.clone(), elevated.clone(), true);

    assert_eq!(
        c.set_install_policy("allowlist").unwrap().install_policy,
        "allowlist"
    );
    // Loosening is asked of the service, which asks an administrator itself; its refusal comes
    // back with the reason, for the page to show.
    let refused = c.set_install_policy("open").unwrap_err();
    assert_eq!(refused.problem, Problem::Refused);
    assert!(
        view::problem_text(&refused).contains("an administrator's approval was not given"),
        "{refused}"
    );
    // An entry copied with the package first is sent as the service reads it back.
    let added = c
        .add_install_allowlist_entry(&format!("com.example.notes {CERT}"))
        .unwrap();
    assert_eq!(added.install_allowlist, std::slice::from_ref(&entry));
    assert!(c
        .remove_install_allowlist_entry(&entry)
        .unwrap()
        .install_allowlist
        .is_empty());
    // An entry that is no certificate is refused here, with why, and nothing is sent.
    let before = user.calls().len();
    let bad = c
        .add_install_allowlist_entry("not a certificate")
        .unwrap_err();
    assert_eq!(bad.problem, Problem::Refused);
    assert!(!bad.detail.is_empty());
    assert_eq!(user.calls().len(), before);
    assert_eq!(
        user.calls(),
        vec![
            "settings set install-policy allowlist --json".to_string(),
            "settings set install-policy open --json".to_string(),
            add.clone(),
            remove.clone(),
        ]
    );
    // pkexec is never asked: the service asks the administrator through polkit itself.
    assert!(elevated.calls().is_empty());
}

#[test]
fn fr45_each_install_mode_says_what_it_lets_through() {
    let modes = view::install_modes();
    assert_eq!(
        modes.iter().map(|(code, _, _)| *code).collect::<Vec<_>>(),
        ["open", "no-sideload", "allowlist"]
    );
    assert_eq!(
        modes
            .iter()
            .map(|(_, title, _)| title.as_str())
            .collect::<Vec<_>>(),
        ["Open (default)", "Block external APKs", "Allowlist only"]
    );
    for (code, _, explanation) in &modes {
        assert!(!explanation.is_empty(), "{code} has no explanation");
        assert!(
            !explanation.contains('\n'),
            "{code}: one line, {explanation}"
        );
    }
    assert_eq!(view::install_mode_index("no-sideload"), 1);
    assert_eq!(view::install_mode_index("allowlist"), 2);
    assert_eq!(view::install_mode_index("something newer"), 0);

    assert_eq!(
        view::allowlist_entry(&format!("{CERT} com.example.notes")),
        ("com.example.notes".to_string(), format!("SHA-256 {CERT}"))
    );
    assert_eq!(
        view::allowlist_entry(CERT),
        (
            "Any app this certificate signs".to_string(),
            format!("SHA-256 {CERT}")
        )
    );
}

#[test]
fn fr45_managed_settings_are_locked_and_say_managed_by_your_organization() {
    assert_eq!(view::managed_text(), "Managed by your organization");
    assert_eq!(
        view::managed_subtitle("Off by default.", true),
        "Managed by your organization\nOff by default."
    );
    assert_eq!(
        view::managed_subtitle("", true),
        "Managed by your organization"
    );
    assert_eq!(
        view::managed_subtitle("Off by default.", false),
        "Off by default."
    );
    let ko = catalogue(&crate_dir().join("po/ko.po"));
    assert_eq!(
        ko.get("Managed by your organization").map(String::as_str),
        Some("조직에서 관리함")
    );

    // Each setting the organization's policy can decide has a lock that follows it, and its
    // control is turned off while it is managed.
    let common = source("ui/common.rs");
    let lock = &common[common.find("impl Lock {").unwrap()..];
    let lock = &lock[..lock.find("\n}\n").unwrap()];
    assert!(lock.contains("view::managed_subtitle("), "{lock}");
    assert!(common.contains("\"changes-prevent-symbolic\""));
    let system = source("ui/system.rs");
    for (managed, locked) in [
        (
            "is_managed(crate::model::managed_names::ROOT_ELEVATION)",
            "s.root_elevation.row.set_sensitive(!elevation_managed)",
        ),
        (
            "is_managed(crate::model::managed_names::ROOT_APPROVAL)",
            ".set_sensitive(now.root_elevation && !approval_managed)",
        ),
        (
            "is_managed(crate::model::managed_names::DEVELOPER_MODE)",
            "developer.row.set_sensitive(!managed)",
        ),
        (
            "is_managed(crate::model::managed_names::DEVELOPER_MODE)",
            "auto_connect.row.set_sensitive(!managed)",
        ),
        (
            "is_managed(crate::model::managed_names::DEVELOPER_MODE)",
            "port.set_sensitive(!managed)",
        ),
        (
            "is_managed(managed_names::INSTALL_POLICY)",
            "row.set_sensitive(!modes_managed)",
        ),
        (
            "is_managed(managed_names::INSTALL_ALLOWLIST)",
            "add.set_sensitive(!list_managed)",
        ),
        (
            "is_managed(managed_names::INSTALL_ALLOWLIST)",
            "remove.set_sensitive(!list_managed)",
        ),
        (
            "allowed.set(settings.google_play_allowed)",
            "install_lock.set(!settings.google_play_allowed)",
        ),
        // The policy blocks a store's install through the store itself (under_policy, whose
        // lock the test below checks), so its Install button follows can_install.
        (
            "allowed.set(settings.alternative_stores_allowed)",
            "let store = &store.under_policy(allowed.get());",
        ),
        (
            "allowed.set(settings.alternative_stores_allowed)",
            "install.set_sensitive(store.can_install(busy))",
        ),
    ] {
        assert!(
            system.contains(managed),
            "system.rs does not read {managed}"
        );
        assert!(system.contains(locked), "system.rs does not lock: {locked}");
    }
    for lock in [
        "Lock::new(&root_elevation.row)",
        "Lock::new(&root_approval.row)",
        "Lock::new(&developer.row)",
        "Lock::new(&install_row)",
        "Lock::new(&row)",
    ] {
        assert!(system.contains(lock), "system.rs has no {lock}");
    }
    // The install mode and the allowlist say it once for their group, with the lock.
    assert!(system.contains("modes_lock.set_visible(modes_managed)"));
    assert!(system.contains("list_lock.set_visible(list_managed)"));
}

#[test]
fn fr45_the_pages_follow_a_change_on_the_watch_without_a_timer() {
    let common = source("ui/common.rs");
    let follow = &common[common.find("pub fn follow_settings(").unwrap()..];
    let follow = &follow[..follow.find("\n}\n").unwrap()];
    assert!(follow.contains("follow_status(widget,"), "{follow}");
    assert!(follow.contains("News::Settings"), "{follow}");
    for timer in ["timeout_add", "sleep", "interval"] {
        assert!(!follow.contains(timer), "follow_settings uses {timer}");
    }
    let system = source("ui/system.rs");
    assert!(system.contains("follow_settings(&page.root, ctx,"));
    assert!(system.contains("follow_settings(&auto_connect_state, ctx,"));
}

/// The translations of a `.po` file of single-line entries.
#[test]
fn fr45_the_organization_lock_is_shown_before_the_microg_exclusion() {
    use dsa_settings_linux::model::{AltStore, Gapps};
    let stores = AltStore::read_all(&json!({"stores": [
        {"id": "fdroid", "name": "F-Droid", "package": "org.fdroid.fdroid",
         "homepage": "https://f-droid.org/", "installed": false, "version": "",
         "blocked_by": "organization"},
        {"id": "microg", "name": "microG", "package": "com.google.android.gms",
         "homepage": "https://microg.org/", "installed": false, "version": "",
         "blocked_by": "google_play"},
    ]}));
    let gapps = Gapps::read(&json!({
        "package": null, "installed": false, "android": null, "restart_needed": false,
        "blocked_by": "microg",
        "terms_url": "https://policies.google.com/terms",
        "registration_url": "https://www.google.com/android/uncertified/",
    }));

    // Locked: no Install, and the rows name the organization (the lock), not each other.
    for store in &stores {
        let locked = store.under_policy(false);
        assert_eq!(locked.blocked_by, "organization");
        assert!(!locked.can_install(false));
        assert!(!locked.blocked_by_google_play());
        assert_eq!(
            view::alt_store_status(&locked, false, None),
            "Not installed"
        );
    }
    let locked = gapps.under_policy(false);
    assert!(!locked.can_install(false));
    assert!(!locked.blocked());
    assert_eq!(view::gapps_blocked_text(&locked), "");

    // The policy lifts: a list read while it held no longer blocks, and the exclusion shows.
    let fdroid = stores[0].under_policy(true);
    assert!(fdroid.can_install(false));
    let microg = stores[1].under_policy(true);
    assert!(!microg.can_install(false));
    assert!(microg.blocked_by_google_play());
    let free = gapps.under_policy(true);
    assert!(free.blocked());
    assert!(!free.can_install(false));
    assert_ne!(view::gapps_blocked_text(&free), "");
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
fn fr45_management_strings_exist_in_every_language() {
    let texts = [
        "Managed by your organization",
        "Management",
        "Which apps Android may install. This applies to every user of this computer.\nLoosening it asks for an administrator's permission; tightening it does not.",
        "Open (default)",
        "Every install goes through, as on any Android.",
        "Block external APKs",
        "Installs from a store app go through, and so do APKs signed by a certificate on the allowlist.",
        "Allowlist only",
        "Only APKs signed by a certificate on the allowlist install, even from a store app.",
        "Install allowlist",
        "Apps signed by a certificate on the list may install in every mode.\nEnter the certificate's SHA-256, then a package name after a space to allow only that app.",
        "Add a certificate",
        "Any app this certificate signs",
        "SHA-256 {0}",
        "The allowlist is empty.",
        "The install policy was not changed",
        "The allowlist was not changed",
        "Remove",
    ];
    let linguas = std::fs::read_to_string(crate_dir().join("po/LINGUAS")).unwrap();
    for language in linguas.split_whitespace().filter(|l| !l.starts_with('#')) {
        let catalogue = catalogue(&crate_dir().join(format!("po/{language}.po")));
        for text in texts {
            let translated = catalogue
                .get(text)
                .unwrap_or_else(|| panic!("po/{language}.po has no translation of {text:?}"));
            assert!(!translated.is_empty(), "{language}: {text:?}");
            assert!(
                !translated.contains(char::from_u32(0x2014).unwrap()),
                "{language}: {translated:?} has an em dash"
            );
            assert_eq!(
                text.matches('\n').count(),
                translated.matches('\n').count(),
                "{language}: {translated:?} breaks its lines differently from {text:?}"
            );
            if text.contains("{0}") {
                assert!(translated.contains("{0}"), "{language}: {translated}");
            }
        }
    }
}
