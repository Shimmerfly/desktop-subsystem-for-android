//! The Games page's list of apps that may keep their focus while another app's window has it
//! ("keep game focus"): the installed games and the apps the user added, games first; what
//! "Add app" offers; and what its "Select all" does. `dsa games` and, through it, every settings
//! app read them from here, so the rule of what the list holds is written once.
//!
//! The setting itself is an app window setting ([`AppWindowSettings::keep_focus`]), stored and
//! sent with the others, and so is the mark of an app the user added
//! ([`AppWindowSettings::in_games_list`]). The guest hears the apps switched on with the other
//! per-app lists (`TaskRequest::CaptionCompat`), and its framework then does not tell such an
//! app that it lost the focus while its task stays visible.
//!
//! The page's other two parts, the game controllers and the keyboard to touch maps, keep what
//! the user chose in [`GameSettings`], which the service stores beside the user's other
//! settings.

use serde::{Deserialize, Serialize};

use crate::app_windows::AppWindowSettings;
use crate::key_map::KeyMap;
use crate::tasks::AppInfo;

/// What a user chose on the Games page beyond the window settings: the controllers kept away
/// from Android, and the key map of each app that has one. Everything is the default until the
/// user changes it: every controller goes to Android, and no app has a map.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GameSettings {
    /// The keys of the controllers that are not given to Android, sorted, each once.
    #[serde(default)]
    pub controllers_not_in_android: Vec<String>,
    /// The key maps, by package name.
    #[serde(default)]
    pub key_maps: Vec<KeyMap>,
}

/// The most controllers a user keeps away from Android; past it the oldest choice goes.
pub const MAX_CONTROLLER_CHOICES: usize = 64;

impl GameSettings {
    /// The settings with every key map's controls that cannot work left out (a control with
    /// no key or mouse button, which a DSA before such controls were refused may have kept),
    /// and how many it left out.
    pub fn without_broken_controls(mut self) -> (GameSettings, usize) {
        let mut left_out = 0;
        for map in &mut self.key_maps {
            let (kept, dropped) = map.without_broken();
            *map = kept;
            left_out += dropped;
        }
        (self, left_out)
    }

    /// The settings with the controller of `key` given to Android (`android`) or kept away.
    pub fn with_controller(&self, key: &str, android: bool) -> GameSettings {
        let mut settings = self.clone();
        settings
            .controllers_not_in_android
            .retain(|known| known != key);
        if !android && !key.is_empty() {
            settings.controllers_not_in_android.push(key.to_string());
            let extra = settings
                .controllers_not_in_android
                .len()
                .saturating_sub(MAX_CONTROLLER_CHOICES);
            settings.controllers_not_in_android.drain(..extra);
        }
        settings
    }
}

/// One app of the Games page's list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GameApp {
    pub package_name: String,
    /// The app's own name, as a launcher shows it.
    pub label: String,
    /// Whether the app says it is a game (Android's `CATEGORY_GAME`, or the older
    /// `android:isGame`). The list always holds a game, and the user cannot remove it.
    pub game: bool,
    /// Whether the app is on the list because the user put it there: with "Add app", or by
    /// turning keep focus on for it. False for a game.
    pub added: bool,
    /// Whether the app keeps its focus while its window is not the active one.
    pub keep_focus: bool,
    /// The app's launcher icon as a PNG image; empty when the guest gave none.
    pub icon_png: Vec<u8>,
}

impl GameApp {
    /// Whether the user may take the app off the list: every app but a game.
    pub fn removable(&self) -> bool {
        !self.game
    }
}

/// The user's window settings of `package` in `windows`, if it has any.
fn settings_of<'a>(
    windows: &'a [AppWindowSettings],
    package: &str,
) -> Option<&'a AppWindowSettings> {
    windows.iter().find(|window| window.package_name == package)
}

/// Whether the user put `package` on the list: added with "Add app", or with keep focus on.
/// An app the user turned keep focus on for before the list held only games counts as added,
/// so nothing the user switched on disappears from the list.
fn added_by_user(windows: &[AppWindowSettings], package: &str) -> bool {
    settings_of(windows, package).is_some_and(|window| window.in_games_list || window.keep_focus)
}

/// `apps` as a list of the page, each part by name as a person reads it, then by package, and
/// each package once.
fn listed<'a>(
    apps: impl Iterator<Item = &'a AppInfo>,
    windows: &[AppWindowSettings],
) -> Vec<GameApp> {
    let mut list: Vec<GameApp> = apps
        .map(|app| GameApp {
            package_name: app.package_name.clone(),
            label: app.label.clone(),
            game: app.game,
            added: !app.game && added_by_user(windows, &app.package_name),
            keep_focus: settings_of(windows, &app.package_name)
                .is_some_and(|window| window.keep_focus),
            icon_png: app.icon_png.clone(),
        })
        .collect();
    list.sort_by(|a, b| {
        b.game
            .cmp(&a.game)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
            .then_with(|| a.package_name.cmp(&b.package_name))
    });
    list.dedup_by(|a, b| a.package_name == b.package_name);
    list
}

/// The Games page's list, from the installed apps (`apps`) and the user's window settings
/// (`windows`): every installed game and every installed app the user added, games first, each
/// part by name as a person reads it, then by package. Only installed apps are listed, so an
/// app leaves the list when it is uninstalled. An app the user set nothing for keeps no focus.
pub fn game_apps(apps: &[AppInfo], windows: &[AppWindowSettings]) -> Vec<GameApp> {
    listed(
        apps.iter()
            .filter(|app| app.game || added_by_user(windows, &app.package_name)),
        windows,
    )
}

/// What "Add app" offers: the installed apps that are not on the list ([`game_apps`]), by
/// name as a person reads it, then by package.
pub fn addable_apps(apps: &[AppInfo], windows: &[AppWindowSettings]) -> Vec<GameApp> {
    listed(
        apps.iter()
            .filter(|app| !app.game && !added_by_user(windows, &app.package_name)),
        windows,
    )
}

/// The window settings of `package` once it is added to the list, every other setting as it
/// was. A package that is not installed (`apps`) cannot be added; a game is on the list
/// already and stays as it is.
pub fn with_added(
    apps: &[AppInfo],
    windows: &[AppWindowSettings],
    package: &str,
) -> Result<AppWindowSettings, String> {
    let Some(app) = apps.iter().find(|app| app.package_name == package) else {
        return Err(format!(
            "{package} is not installed in Android; dsa games addable lists the apps that can be added"
        ));
    };
    let current = current_settings(windows, package);
    Ok(AppWindowSettings {
        in_games_list: current.in_games_list || !app.game,
        ..current
    })
}

/// The window settings of `package` once it is taken off the list, every other setting as it
/// was: it is no longer added, and it no longer keeps its focus, which would put it back. A
/// game cannot be taken off; it can only have its switch turned off.
pub fn without(
    apps: &[AppInfo],
    windows: &[AppWindowSettings],
    package: &str,
) -> Result<AppWindowSettings, String> {
    if let Some(game) = apps
        .iter()
        .find(|app| app.package_name == package && app.game)
    {
        return Err(format!(
            "{} is a game, which the list always holds; turn its keep focus off instead",
            crate::tasks::app_name(&game.label, &game.package_name)
        ));
    }
    Ok(AppWindowSettings {
        in_games_list: false,
        keep_focus: false,
        ..current_settings(windows, package)
    })
}

/// What "Select all" turns every app of `list` to: on, unless every app is on already, in
/// which case off. So the first press turns all on and the next turns all off. An empty list
/// has nothing to turn, and reads as on.
pub fn select_all_turns_on(list: &[GameApp]) -> bool {
    list.is_empty() || !list.iter().all(|app| app.keep_focus)
}

/// The window settings of `package` with keep focus `on`, from its current ones in `windows`
/// (or the defaults when it has none), every other setting as it was. An app that is not a game
/// (`apps`) is on the list from then on: turning keep focus on adds it, and turning it off does
/// not take it away.
pub fn with_keep_focus(
    apps: &[AppInfo],
    windows: &[AppWindowSettings],
    package: &str,
    on: bool,
) -> AppWindowSettings {
    let game = apps
        .iter()
        .any(|app| app.package_name == package && app.game);
    let current = current_settings(windows, package);
    AppWindowSettings {
        keep_focus: on,
        in_games_list: current.in_games_list || (!game && (on || current.keep_focus)),
        ..current
    }
}

/// The current window settings of `package` in `windows`, or the defaults when it has none.
fn current_settings(windows: &[AppWindowSettings], package: &str) -> AppWindowSettings {
    settings_of(windows, package)
        .cloned()
        .unwrap_or_else(|| AppWindowSettings {
            package_name: package.to_string(),
            ..AppWindowSettings::default()
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn app(package: &str, label: &str, game: bool) -> AppInfo {
        AppInfo {
            package_name: package.into(),
            label: label.into(),
            game,
            ..AppInfo::default()
        }
    }

    fn installed() -> Vec<AppInfo> {
        vec![
            app("com.example.notes", "Notes", false),
            app("com.ustwo.monumentvalley", "Monument Valley", true),
            app("com.android.settings", "Settings", false),
            app("com.example.chess", "chess", true),
        ]
    }

    fn packages(list: &[GameApp]) -> Vec<&str> {
        list.iter().map(|app| app.package_name.as_str()).collect()
    }

    /// Applies the settings `make` gives from the current ones to `windows`, as the service
    /// does with what a client sends.
    fn apply(
        windows: &mut Vec<AppWindowSettings>,
        make: impl FnOnce(&[AppWindowSettings]) -> AppWindowSettings,
    ) {
        let wanted = make(windows);
        *windows = crate::app_windows::replace(windows, wanted).unwrap();
    }

    #[test]
    fn fr44_the_list_shows_only_the_games_at_first() {
        let list = game_apps(&installed(), &[]);
        assert_eq!(
            packages(&list),
            vec!["com.example.chess", "com.ustwo.monumentvalley"]
        );
        assert!(list.iter().all(|app| app.game && !app.added));
        assert!(list.iter().all(|app| !app.removable()));
        // Add app offers every other installed app, by name.
        assert_eq!(
            packages(&addable_apps(&installed(), &[])),
            vec!["com.example.notes", "com.android.settings"]
        );
    }

    #[test]
    fn fr44_keep_game_focus_is_off_for_every_app_by_default() {
        let list = game_apps(&installed(), &[]);
        assert!(list.iter().all(|app| !app.keep_focus));
        // Other window settings neither turn it on nor put an app on the list.
        let resized = AppWindowSettings {
            package_name: "com.example.notes".into(),
            fixed_size: true,
            ..AppWindowSettings::default()
        };
        let list = game_apps(&installed(), &[resized]);
        assert_eq!(list.len(), 2);
        assert!(list.iter().all(|app| !app.keep_focus));
    }

    #[test]
    fn fr44_an_added_app_is_kept_with_the_window_settings_until_removed() {
        let mut windows: Vec<AppWindowSettings> = Vec::new();
        apply(&mut windows, |current| {
            with_added(&installed(), current, "com.example.notes").unwrap()
        });
        let list = game_apps(&installed(), &windows);
        assert_eq!(
            packages(&list),
            vec![
                "com.example.chess",
                "com.ustwo.monumentvalley",
                "com.example.notes"
            ]
        );
        let notes = &list[2];
        assert!(notes.added && notes.removable() && !notes.keep_focus);
        assert_eq!(
            packages(&addable_apps(&installed(), &windows)),
            vec!["com.android.settings"]
        );
        // Kept as the service keeps it: on the wire and in the stored file, so it holds across a
        // restart of DSA.
        let entry = windows[0].clone();
        assert!(entry.in_games_list && !entry.is_default());
        assert_eq!(AppWindowSettings::from_wire(&entry.to_wire()), entry);
        let stored = serde_json::to_string(&windows).unwrap();
        let restarted: Vec<AppWindowSettings> = serde_json::from_str(&stored).unwrap();
        assert_eq!(game_apps(&installed(), &restarted), list);
        // Turning its switch on and off leaves it on the list.
        apply(&mut windows, |current| {
            with_keep_focus(&installed(), current, "com.example.notes", true)
        });
        apply(&mut windows, |current| {
            with_keep_focus(&installed(), current, "com.example.notes", false)
        });
        assert!(packages(&game_apps(&installed(), &windows)).contains(&"com.example.notes"));
        // Removed, it leaves the list and keeps no entry behind.
        apply(&mut windows, |current| {
            without(&installed(), current, "com.example.notes").unwrap()
        });
        assert_eq!(
            packages(&game_apps(&installed(), &windows)),
            vec!["com.example.chess", "com.ustwo.monumentvalley"]
        );
        assert!(windows.is_empty());
        // An app that is not installed cannot be added.
        assert!(with_added(&installed(), &windows, "com.example.gone").is_err());
    }

    #[test]
    fn fr44_an_app_switched_on_before_counts_as_added() {
        // Settings kept before the list held only games: keep focus on for an app that is not
        // a game, and no mark of being added.
        let stored = r#"[{"package_name":"com.example.notes","keep_focus":true}]"#;
        let mut windows: Vec<AppWindowSettings> = serde_json::from_str(stored).unwrap();
        assert!(!windows[0].in_games_list);
        let list = game_apps(&installed(), &windows);
        let notes = list
            .iter()
            .find(|app| app.package_name == "com.example.notes")
            .expect("the app the user switched on is still listed");
        assert!(notes.added && notes.keep_focus);
        assert!(!packages(&addable_apps(&installed(), &windows)).contains(&"com.example.notes"));
        // Turned off, it stays, now as an app the user added.
        apply(&mut windows, |current| {
            with_keep_focus(&installed(), current, "com.example.notes", false)
        });
        assert!(windows[0].in_games_list && !windows[0].keep_focus);
        assert!(packages(&game_apps(&installed(), &windows)).contains(&"com.example.notes"));
        // Removing it takes its switch with it, so it does not come back.
        apply(&mut windows, |current| {
            with_keep_focus(&installed(), current, "com.example.notes", true)
        });
        apply(&mut windows, |current| {
            without(&installed(), current, "com.example.notes").unwrap()
        });
        assert!(!packages(&game_apps(&installed(), &windows)).contains(&"com.example.notes"));
    }

    #[test]
    fn fr44_an_uninstalled_app_leaves_the_list() {
        let mut windows: Vec<AppWindowSettings> = Vec::new();
        apply(&mut windows, |current| {
            with_added(&installed(), current, "com.example.notes").unwrap()
        });
        let after: Vec<AppInfo> = installed()
            .into_iter()
            .filter(|app| {
                app.package_name != "com.example.notes" && app.package_name != "com.example.chess"
            })
            .collect();
        assert_eq!(
            packages(&game_apps(&after, &windows)),
            vec!["com.ustwo.monumentvalley"]
        );
        assert!(!packages(&addable_apps(&after, &windows)).contains(&"com.example.notes"));
    }

    #[test]
    fn fr44_a_game_cannot_be_removed() {
        let mut windows: Vec<AppWindowSettings> = Vec::new();
        apply(&mut windows, |current| {
            with_keep_focus(&installed(), current, "com.ustwo.monumentvalley", true)
        });
        let refused = without(&installed(), &windows, "com.ustwo.monumentvalley").unwrap_err();
        assert!(refused.contains("Monument Valley is a game"), "{refused}");
        assert!(game_apps(&installed(), &windows)
            .iter()
            .any(|app| app.package_name == "com.ustwo.monumentvalley" && app.keep_focus));
        // Adding a game changes nothing, and turning its switch off leaves no entry behind.
        let same = with_added(&installed(), &windows, "com.ustwo.monumentvalley").unwrap();
        assert_eq!(same, windows[0]);
        apply(&mut windows, |current| {
            with_keep_focus(&installed(), current, "com.ustwo.monumentvalley", false)
        });
        assert!(windows.is_empty());
    }

    #[test]
    fn fr44_select_all_turns_every_app_of_the_list_on_and_pressed_again_off() {
        let mut windows: Vec<AppWindowSettings> = Vec::new();
        apply(&mut windows, |current| {
            with_added(&installed(), current, "com.example.notes").unwrap()
        });
        let press = |windows: &mut Vec<AppWindowSettings>| {
            let list = game_apps(&installed(), windows);
            let on = select_all_turns_on(&list);
            for app in &list {
                apply(windows, |current| {
                    with_keep_focus(&installed(), current, &app.package_name, on)
                });
            }
            game_apps(&installed(), windows)
        };
        // The press turns on every app of the list, and only those.
        let all_on = press(&mut windows);
        assert_eq!(all_on.len(), 3);
        assert!(all_on.iter().all(|app| app.keep_focus));
        assert!(!windows
            .iter()
            .any(|window| window.package_name == "com.android.settings"));
        // Every app on: the next press turns every app off, and the added app stays listed.
        let all_off = press(&mut windows);
        assert_eq!(all_off.len(), 3);
        assert!(all_off.iter().all(|app| !app.keep_focus));
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].package_name, "com.example.notes");
        // Some on: the press turns every app on.
        apply(&mut windows, |current| {
            with_keep_focus(&installed(), current, "com.example.chess", true)
        });
        assert!(press(&mut windows).iter().all(|app| app.keep_focus));
    }

    #[test]
    fn fr44_turning_keep_focus_keeps_the_other_window_settings() {
        let resized = AppWindowSettings {
            package_name: "com.example.chess".into(),
            fixed_size: true,
            start_size_dp: Some((800, 600)),
            ..AppWindowSettings::default()
        };
        let on = with_keep_focus(
            &installed(),
            std::slice::from_ref(&resized),
            "com.example.chess",
            true,
        );
        assert_eq!(
            on,
            AppWindowSettings {
                keep_focus: true,
                ..resized.clone()
            }
        );
        let off = with_keep_focus(&installed(), &[on], "com.example.chess", false);
        assert_eq!(off, resized);
        let fresh = with_keep_focus(&installed(), &[], "com.example.notes", true);
        assert!(fresh.keep_focus && fresh.in_games_list && !fresh.fixed_size);
    }

    #[test]
    fn fr44_every_controller_goes_to_android_until_the_user_keeps_one_away() {
        let settings = GameSettings::default();
        assert!(settings.controllers_not_in_android.is_empty());
        assert!(settings.key_maps.is_empty());
        let away = settings.with_controller("xinput:0", false);
        assert_eq!(
            away.controllers_not_in_android,
            vec!["xinput:0".to_string()]
        );
        // Twice is still once, and giving it back removes the choice.
        let twice = away.with_controller("xinput:0", false);
        assert_eq!(twice.controllers_not_in_android.len(), 1);
        assert_eq!(
            twice.with_controller("xinput:0", true),
            GameSettings::default()
        );
        // Settings saved before the Games page had controllers read as the defaults.
        let old: GameSettings = serde_json::from_str("{}").unwrap();
        assert_eq!(old, GameSettings::default());
    }
}
