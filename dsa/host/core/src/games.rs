//! The Games page's list: the installed apps with whether each keeps its focus while another
//! app's window has it ("keep game focus"), games first, and what its "Select all" does.
//! `dsa games` and, through it, every settings app read them from here.
//!
//! The setting itself is an app window setting ([`AppWindowSettings::keep_focus`]), stored and
//! sent with the others. The guest hears the apps switched on with the other per-app lists
//! (`TaskRequest::CaptionCompat`), and its framework then does not tell such an app that it
//! lost the focus while its task stays visible.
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
    /// Whether the app says it is a game (Android's `CATEGORY_GAME`).
    pub game: bool,
    /// Whether the app keeps its focus while its window is not the active one.
    pub keep_focus: bool,
    /// The app's launcher icon as a PNG image; empty when the guest gave none.
    pub icon_png: Vec<u8>,
}

/// The installed apps (`apps`) with the user's window settings (`windows`): games first, then
/// every other app, each part by name as a person reads it, then by package. An app the user
/// set nothing for keeps no focus.
pub fn game_apps(apps: &[AppInfo], windows: &[AppWindowSettings]) -> Vec<GameApp> {
    let mut list: Vec<GameApp> = apps
        .iter()
        .map(|app| GameApp {
            package_name: app.package_name.clone(),
            label: app.label.clone(),
            game: app.game,
            keep_focus: windows
                .iter()
                .any(|window| window.package_name == app.package_name && window.keep_focus),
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

/// What "Select all" turns every app of `list` to: on, unless every app is on already, in
/// which case off. So the first press turns all on and the next turns all off. An empty list
/// has nothing to turn, and reads as on.
pub fn select_all_turns_on(list: &[GameApp]) -> bool {
    list.is_empty() || !list.iter().all(|app| app.keep_focus)
}

/// The window settings of `package` with keep focus `on`, from its current ones in `windows`
/// (or the defaults when it has none), every other setting as it was.
pub fn with_keep_focus(
    windows: &[AppWindowSettings],
    package: &str,
    on: bool,
) -> AppWindowSettings {
    let current = windows
        .iter()
        .find(|window| window.package_name == package)
        .cloned()
        .unwrap_or_else(|| AppWindowSettings {
            package_name: package.to_string(),
            ..AppWindowSettings::default()
        });
    AppWindowSettings {
        keep_focus: on,
        ..current
    }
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

    #[test]
    fn fr44_games_come_first_in_the_list() {
        let list = game_apps(&installed(), &[]);
        let packages: Vec<&str> = list.iter().map(|app| app.package_name.as_str()).collect();
        assert_eq!(
            packages,
            vec![
                "com.example.chess",
                "com.ustwo.monumentvalley",
                "com.example.notes",
                "com.android.settings",
            ]
        );
    }

    #[test]
    fn fr44_keep_game_focus_is_off_for_every_installed_app_by_default() {
        let list = game_apps(&installed(), &[]);
        assert_eq!(list.len(), 4);
        assert!(list.iter().all(|app| !app.keep_focus));
        // Other window settings do not turn it on.
        let resized = AppWindowSettings {
            package_name: "com.example.chess".into(),
            fixed_size: true,
            ..AppWindowSettings::default()
        };
        assert!(game_apps(&installed(), &[resized])
            .iter()
            .all(|app| !app.keep_focus));
    }

    #[test]
    fn fr44_select_all_turns_every_app_on_and_pressed_again_off() {
        let mut windows: Vec<AppWindowSettings> = Vec::new();
        let press = |windows: &mut Vec<AppWindowSettings>| {
            let list = game_apps(&installed(), windows);
            let on = select_all_turns_on(&list);
            for app in &list {
                let wanted = with_keep_focus(windows, &app.package_name, on);
                *windows = crate::app_windows::replace(windows, wanted).unwrap();
            }
            game_apps(&installed(), windows)
        };
        // Nothing on, then a few on: the press turns every app on.
        assert!(press(&mut windows).iter().all(|app| app.keep_focus));
        // Every app on: the next press turns every app off, and leaves no entry behind.
        assert!(press(&mut windows).iter().all(|app| !app.keep_focus));
        assert!(windows.is_empty());
        windows = vec![with_keep_focus(&[], "com.example.notes", true)];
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
        let on = with_keep_focus(std::slice::from_ref(&resized), "com.example.chess", true);
        assert_eq!(
            on,
            AppWindowSettings {
                keep_focus: true,
                ..resized.clone()
            }
        );
        let off = with_keep_focus(&[on], "com.example.chess", false);
        assert_eq!(off, resized);
        let fresh = with_keep_focus(&[], "com.example.notes", true);
        assert!(fresh.keep_focus && !fresh.fixed_size);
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
