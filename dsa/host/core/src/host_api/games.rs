//! The local API of the Games page's controllers and key maps.
//!
//! The controllers are read by the window manager in the user's desktop session, which sends
//! the service every controller it sees on its connection that carries them
//! ([`HostApiClient::watch_gamepads`]); the service keeps the latest list in its
//! [`GamepadHub`] for `dsa gamepads` and the settings apps, and hands the window manager the
//! user's choices and the Games page's rumble test. The key maps are plain settings: the
//! service keeps them, and the window that shows an app reads its map.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use dsa_protocol::host_api::types::{self, envelope::Body, request, response, Envelope, Response};
use dsa_protocol::host_api::{decode, encode, send};
use dsa_transport::local::Peer;
use dsa_transport::{Closer, Connection, FrameSender, TransportError};

use super::{error, ClientError, GamepadStream, HostApiClient, HostApiService, UserAndroid};
use crate::gamepads::{FromService, GamepadReport, GamepadRumble, HubCommand, MAX_TEST_RUMBLE_MS};
use crate::games::GameSettings;
use crate::key_map::{self, KeyMap};
use crate::keys::{keycode, KeysOutcome, PressedKeys, WindowKeys, MAX_PRESSED_KEYS};
use crate::session::SessionState;
use crate::tasks::{app_task, Task, TaskEvent, TaskRequestError};
use types::ErrorCode;

/// The longest package name a request may name: Android allows no longer.
const MAX_PACKAGE_NAME: usize = 255;

/// The controllers the Games page lists, and whether a window manager of the user reads them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GamepadList {
    pub controllers: Vec<GamepadReport>,
    pub watched: bool,
}

impl HostApiService {
    /// What the caller chose on the Games page, or the answer to give when the service keeps
    /// no settings or cannot read them.
    ///
    /// A key map control with no key or mouse button, which would do nothing, is left out and
    /// the settings kept without it, so every client and window reads maps without one.
    fn games_of(&self, peer: &Peer) -> Result<GameSettings, Box<response::Body>> {
        let Some((store, _)) = &self.settings else {
            return Err(Box::new(Self::no_settings()));
        };
        let games = store
            .games(&peer.user)
            .map_err(|why| Box::new(error(ErrorCode::Unavailable, why)))?;
        let (games, left_out) = games.without_broken_controls();
        if left_out > 0 {
            eprintln!(
                "local API: left out {left_out} key map control(s) of {} with no key or mouse button, which would do nothing",
                peer.user
            );
            if let Err(why) = store.set_games(&peer.user, &games) {
                eprintln!(
                    "local API: keeping {}'s key maps without them failed: {why}",
                    peer.user
                );
            }
        }
        Ok(games)
    }

    fn save_games(&self, peer: &Peer, games: &GameSettings) -> Result<(), Box<response::Body>> {
        let Some((store, _)) = &self.settings else {
            return Err(Box::new(Self::no_settings()));
        };
        store
            .set_games(&peer.user, games)
            .map_err(|why| Box::new(error(ErrorCode::Unavailable, why)))
    }

    /// The keys of the controllers `user` keeps away from Android, for a window manager that
    /// starts carrying them.
    pub(super) fn controllers_not_in_android(&self, user: &str) -> Vec<String> {
        self.settings
            .as_ref()
            .and_then(|(store, _)| store.games(user).ok())
            .map(|games| games.controllers_not_in_android)
            .unwrap_or_default()
    }

    /// Answers ListGamepads, and SetGamepadAndroid after keeping the choice and telling the
    /// user's window manager.
    pub(super) fn gamepads(
        &self,
        peer: &Peer,
        set: Option<types::SetGamepadAndroid>,
    ) -> response::Body {
        let mut games = match self.games_of(peer) {
            Ok(games) => games,
            Err(body) => return *body,
        };
        if let Some(set) = set {
            if set.key.is_empty() || set.key.len() > crate::gamepads::MAX_NAME {
                return error(
                    ErrorCode::InvalidSetting,
                    format!("{:?} does not name a controller", set.key),
                );
            }
            games = games.with_controller(&set.key, set.android);
            if let Err(body) = self.save_games(peer, &games) {
                return *body;
            }
            eprintln!(
                "local API: {} {} the controller {} {} Android",
                peer.user,
                if set.android { "gave" } else { "took" },
                set.key,
                if set.android { "to" } else { "away from" },
            );
            self.gamepad_hub.send(
                &peer.user,
                HubCommand::Choices(games.controllers_not_in_android.clone()),
            );
            self.tell_gamepads(&peer.user);
        }
        let (controllers, watched) = self
            .gamepad_hub
            .list(&peer.user, &games.controllers_not_in_android);
        response::Body::Gamepads(types::Gamepads {
            controllers: controllers.iter().map(GamepadReport::to_wire).collect(),
            watched,
        })
    }

    /// Answers TestGamepadRumble: the user's window manager runs the controller's motors.
    pub(super) fn test_gamepad_rumble(
        &self,
        peer: &Peer,
        test: types::TestGamepadRumble,
    ) -> response::Body {
        let command = HubCommand::TestRumble {
            key: test.key,
            strong: test.strong.min(u32::from(u16::MAX)) as u16,
            weak: test.weak.min(u32::from(u16::MAX)) as u16,
            duration_ms: test.duration_ms.clamp(1, MAX_TEST_RUMBLE_MS),
        };
        if self.gamepad_hub.send(&peer.user, command) {
            response::Body::Done(types::Done {})
        } else {
            error(
                ErrorCode::Unavailable,
                "no window manager of yours reads the controllers; sign in to your desktop".into(),
            )
        }
    }

    /// Answers ListKeyMaps, and SetKeyMap after checking and keeping the map.
    pub(super) fn key_maps(&self, peer: &Peer, set: Option<types::KeyMap>) -> response::Body {
        let mut games = match self.games_of(peer) {
            Ok(games) => games,
            Err(body) => return *body,
        };
        if let Some(set) = set {
            let package = set.package_name.clone();
            let replaced = KeyMap::from_wire(&set)
                .checked()
                .and_then(|map| key_map::replace(&games.key_maps, map));
            games.key_maps = match replaced {
                Ok(maps) => maps,
                Err(why) => return error(ErrorCode::InvalidSetting, why),
            };
            if let Err(body) = self.save_games(peer, &games) {
                return *body;
            }
            eprintln!("local API: {} changed the key map of {package}", peer.user);
            // The maps as they are kept by the time the watches hear them, which another
            // client may have changed since.
            self.key_map_watchers.tell(&peer.user, || {
                let kept = self.games_of(peer);
                let maps = kept.as_ref().unwrap_or(&games);
                key_maps_frame(&maps.key_maps)
            });
            // Every window of the app reads its map again when the watches of the status say
            // the settings were saved, so none of them reads it on a timer.
            self.settings_saves.saved();
        }
        response::Body::KeyMaps(types::KeyMaps {
            maps: games.key_maps.iter().map(KeyMap::to_wire).collect(),
        })
    }

    /// Serves PressKeys (`dsa key`) on the connection it came on, which carries nothing else:
    /// hands the keys to the window of the app's task that holds the focus in Android, else its
    /// newest, and waits for the window manager's answer of how the window took them. Pressed,
    /// they are held for the time asked and released, and the answer comes once they are
    /// released. The press is refused at once with the reason when the app has no task, when
    /// no window manager of the caller's watches the tasks, when the window manager shows no
    /// window for the task or goes away before it answers, and when the window refused the
    /// keys (its key map editor is open). The window runs the keys through the app's key map
    /// without taking the desktop's focus.
    ///
    /// The caller going away (its connection closing, as when `dsa key` gave up or was ended)
    /// ends the wait: whatever the window pressed for it is released at once, and the thread
    /// is free. So a window that never answers holds nothing here past its caller.
    pub(super) fn serve_press_keys(
        &self,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        press: types::PressKeys,
    ) {
        let answered = |connection: &mut dyn Connection, body: response::Body| {
            let _ = send(
                connection,
                Body::Response(Response {
                    id,
                    body: Some(body),
                }),
            );
        };
        let placed = match self.place_press(peer, press) {
            Ok(placed) => placed,
            Err(body) => return answered(&mut *connection, *body),
        };
        let (Some(mut sender), Ok(closer)) = (connection.try_clone_sender(), connection.closer())
        else {
            // The wait could not end with its caller: nothing is pressed for it.
            self.key_presses.cancel(&peer.user, placed.keys.press_id);
            placed.release();
            eprintln!(
                "local API: the connection of a client of {} cannot send while it receives, so \
                 its key press is not waited on",
                peer.user
            );
            return answered(
                &mut *connection,
                error(
                    ErrorCode::Unavailable,
                    "this connection cannot carry a key press".into(),
                ),
            );
        };
        let caller_gone = placed.signal.clone();
        std::thread::scope(|scope| {
            let waited = std::thread::Builder::new()
                .name("dsa-host-api-key-press".into())
                .spawn_scoped(scope, move || {
                    let body = self.finish_press(peer, placed);
                    let frame = encode(&Envelope {
                        body: Some(Body::Response(Response {
                            id,
                            body: Some(body),
                        })),
                    });
                    let _ = sender.send(&frame);
                    // The press is over: the caller's side of the wait below ends with it.
                    closer.close();
                });
            if let Err(why) = waited {
                eprintln!(
                    "local API: could not start the thread that waits for a key press of {} \
                     ({why}); closing its connection",
                    peer.user
                );
                return;
            }
            // The client sends nothing more: whatever comes, or its connection's end, means
            // the caller is gone, and the press stops waiting for it.
            while let Err(TransportError::Timeout) = connection.recv(None) {}
            let _ = caller_gone.send(PressAnswer::CallerGone);
        });
        connection.close();
    }

    /// Checks a press, finds the app's task, and hands its keys down to the task's window;
    /// the answer to give at once when it cannot.
    fn place_press(
        &self,
        peer: &Peer,
        press: types::PressKeys,
    ) -> Result<Placed, Box<response::Body>> {
        let package = press.package_name;
        if package.is_empty() || package.len() > MAX_PACKAGE_NAME {
            return Err(Box::new(error(
                ErrorCode::InvalidSetting,
                format!("{package:?} does not name an app"),
            )));
        }
        let mut seen = Vec::with_capacity(press.key_codes.len());
        for code in &press.key_codes {
            if *code == 0 || *code > keycode::MAX {
                return Err(Box::new(error(
                    ErrorCode::InvalidSetting,
                    format!(
                        "key code {code} is not one Android has (1 to {})",
                        keycode::MAX
                    ),
                )));
            }
            if seen.contains(code) {
                return Err(Box::new(error(
                    ErrorCode::InvalidSetting,
                    format!("key code {code} is named twice; a key is pressed once"),
                )));
            }
            seen.push(*code);
        }
        if seen.is_empty() || seen.len() > MAX_PRESSED_KEYS {
            return Err(Box::new(error(
                ErrorCode::InvalidSetting,
                format!(
                    "{} keys are named; press 1 to {MAX_PRESSED_KEYS} keys together",
                    seen.len()
                ),
            )));
        }
        let android = self
            .androids
            .android(&peer.user)
            .map_err(|why| Box::new(error(ErrorCode::Unavailable, why)))?;
        let tasks: Vec<Task> = android
            .watch_tasks()
            .map(|watch| watch.current)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|event| match event {
                TaskEvent::Updated(task) if !task.is_overlay() => Some(task),
                _ => None,
            })
            .collect();
        let Some(task_id) = app_task(&tasks, &package).map(|task| task.task_id) else {
            return Err(Box::new(match android.state() {
                SessionState::Stopped | SessionState::Stopping => error(
                    ErrorCode::NotRunning,
                    format!(
                        "Android is not running, so {package} has no open window; \
                         dsa launch {package} opens one"
                    ),
                ),
                _ => error(
                    ErrorCode::NoWindow,
                    format!("{package} has no open window; dsa launch {package} opens one"),
                ),
            }));
        };
        let Some((press_id, signal, answer)) = self.key_presses.begin(&peer.user) else {
            return Err(Box::new(no_window(
                &package,
                "no window manager of yours shows windows; sign in to your desktop",
            )));
        };
        let keys = WindowKeys {
            task_id,
            key_codes: seen,
            down: true,
            press_id,
        };
        match android.window_keys(&keys) {
            Ok(true) => Ok(Placed {
                package,
                hold_ms: press.hold_ms,
                keys,
                android,
                signal,
                answer,
            }),
            Ok(false) => {
                self.key_presses.cancel(&peer.user, press_id);
                Err(Box::new(no_window(&package, "its task has just ended")))
            }
            Err(why) => {
                self.key_presses.cancel(&peer.user, press_id);
                Err(Box::new(match why {
                    TaskRequestError::NotRunning(why) => error(ErrorCode::NotRunning, why),
                    TaskRequestError::Failed(why) => error(ErrorCode::Unavailable, why),
                }))
            }
        }
    }

    /// Waits for the window manager's answer to a placed press, holds the keys it took for the
    /// time asked, and releases them; the caller going away ends either wait, and the keys are
    /// released then. The answer to give the caller.
    fn finish_press(&self, peer: &Peer, placed: Placed) -> response::Body {
        let package = placed.package.clone();
        let task_id = placed.keys.task_id;
        // The window manager answers once its window placed the keys, or goes away; a window
        // manager that leaves answers every press it was given, and so does the caller.
        let pressed = match placed.answer.recv() {
            Ok(PressAnswer::Window(KeysOutcome::Pressed(pressed))) => pressed,
            Ok(PressAnswer::Window(KeysOutcome::EditorOpen)) => {
                return error(
                    ErrorCode::KeysRefused,
                    format!(
                        "the key map editor is open over {package}'s window, and the keys are \
                         its own; close the editor (Esc) and press them again"
                    ),
                );
            }
            Ok(PressAnswer::Window(KeysOutcome::NoWindow)) => {
                return no_window(
                    &package,
                    &format!(
                        "the window manager shows none for task {task_id}; dsa launch \
                         {package} opens one"
                    ),
                );
            }
            Ok(PressAnswer::ManagerGone) => {
                return no_window(
                    &package,
                    "the window manager went away before its window took the keys",
                );
            }
            Ok(PressAnswer::CallerGone) | Err(_) => {
                // The window may still take the keys: their release follows them to it, so
                // nothing stays held for a caller that is gone.
                self.key_presses.cancel(&peer.user, placed.keys.press_id);
                placed.release();
                eprintln!(
                    "local API: {} went away before the window of task {task_id} of {package} \
                     took its keys; released them",
                    peer.user
                );
                return no_window(&package, "the caller went away");
            }
        };
        // The hold is the time the caller asked the keys to stay down. It ends early when the
        // caller goes away; the release follows either way, so no key stays held.
        let hold = Duration::from_millis(u64::from(placed.hold_ms));
        let early = matches!(
            placed.answer.recv_timeout(hold),
            Ok(PressAnswer::CallerGone)
        );
        placed.release();
        eprintln!(
            "local API: {} pressed {} key(s) in task {task_id} of {package}{}: {} through the \
             key map, {} as key events",
            peer.user,
            placed.keys.key_codes.len(),
            if early {
                ", and went away before the hold ended".to_string()
            } else {
                format!(" for {} ms", placed.hold_ms)
            },
            pressed.mapped,
            pressed.key_events
        );
        response::Body::KeysPressed(types::KeysPressed {
            mapped: pressed.mapped,
            key_events: pressed.key_events,
        })
    }

    /// Answers AnswerWindowKeys: the window manager says how its window took a press of
    /// `dsa key`, which goes to the PressKeys that waits for it.
    pub(super) fn answer_window_keys(
        &self,
        peer: &Peer,
        answer: types::AnswerWindowKeys,
    ) -> response::Body {
        let pressed = PressedKeys {
            mapped: answer.mapped,
            key_events: answer.key_events,
        };
        let Some(outcome) = KeysOutcome::from_wire(answer.outcome, pressed) else {
            return error(
                ErrorCode::UnknownRequest,
                format!("{} is not an outcome of a key press", answer.outcome),
            );
        };
        // A press that no longer waits (its caller was answered already) takes nothing.
        self.key_presses
            .answer(&peer.user, answer.press_id, outcome);
        response::Body::Done(types::Done {})
    }

    /// Answers WatchKeyMaps with the caller's maps, then hands the connection every change to
    /// them until the client goes away. The changes are sent by whoever makes them
    /// ([`Watchers::tell`]); this thread only waits for the client to leave.
    pub(super) fn watch_key_maps(&self, connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        self.serve_watch(
            connection,
            peer,
            id,
            || self.key_maps(peer, None),
            &self.key_map_watchers,
            "key maps",
        );
    }

    /// Answers WatchGamepadList with the caller's controllers, then hands the connection the
    /// list each time it changes until the client goes away: when the user's window manager
    /// tells the service of them, one starts or stops reading them, or the user's choice
    /// changes. The window manager tells of a change of state alone at most a few dozen times
    /// a second ([`crate::gamepads::inventory_due`]).
    pub(super) fn watch_gamepad_list(&self, connection: Box<dyn Connection>, peer: &Peer, id: u64) {
        // The page opens: the user's window manager hears the choices again, and reads its
        // controllers' batteries again, since a battery the host says nothing of is read only
        // when someone looks.
        if let Ok(games) = self.games_of(peer) {
            self.gamepad_hub.send(
                &peer.user,
                HubCommand::Choices(games.controllers_not_in_android),
            );
        }
        self.serve_watch(
            connection,
            peer,
            id,
            || self.gamepads(peer, None),
            &self.gamepad_watchers,
            "controllers",
        );
    }

    /// The caller's controllers changed: every connection that watches them hears the list.
    pub(super) fn tell_gamepads(&self, user: &str) {
        self.gamepad_watchers.tell(user, || {
            let not_in_android = self.controllers_not_in_android(user);
            let (controllers, watched) = self.gamepad_hub.list(user, &not_in_android);
            encode(&Envelope {
                body: Some(Body::Response(Response {
                    id: 0,
                    body: Some(response::Body::Gamepads(types::Gamepads {
                        controllers: controllers.iter().map(GamepadReport::to_wire).collect(),
                        watched,
                    })),
                })),
            })
        });
    }

    /// Answers a watch with what `now` gives, then, unless that is an error, keeps the
    /// connection in `watchers` until the client goes away. The changes are sent by whoever
    /// makes them; this thread only waits for the client to leave. `now` is asked and answered
    /// as the connection joins `watchers` ([`Watchers::join`]), so no change falls between.
    fn serve_watch(
        &self,
        mut connection: Box<dyn Connection>,
        peer: &Peer,
        id: u64,
        now: impl FnOnce() -> response::Body,
        watchers: &Watchers,
        what: &str,
    ) {
        let Some(sender) = connection.try_clone_sender() else {
            eprintln!(
                "local API: the connection of a client of {} cannot be written from another \
                 thread, so its {what} are not watched",
                peer.user
            );
            connection.close();
            return;
        };
        let joined = watchers.join(&peer.user, sender, |sender| {
            let body = now();
            let watching = !matches!(body, response::Body::Error(_));
            let answer = encode(&Envelope {
                body: Some(Body::Response(Response {
                    id,
                    body: Some(body),
                })),
            });
            sender.send(&answer).is_ok() && watching
        });
        let Some(watch) = joined else {
            return;
        };
        // The client sends nothing more: whatever comes, or the connection's end, ends it.
        let _ = connection.recv(None);
        watchers.leave(&peer.user, watch);
    }
}

/// The frame that tells a watch of the key maps that they are `maps` now.
fn key_maps_frame(maps: &[KeyMap]) -> Vec<u8> {
    encode(&Envelope {
        body: Some(Body::Response(Response {
            id: 0,
            body: Some(response::Body::KeyMaps(types::KeyMaps {
                maps: maps.iter().map(KeyMap::to_wire).collect(),
            })),
        })),
    })
}

/// What a press of `dsa key` waiting for its window gets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum PressAnswer {
    /// A window manager's answer: how its window took the keys.
    Window(KeysOutcome),
    /// Every window manager that was given the press went away without taking it.
    ManagerGone,
    /// The caller went away: its connection closed.
    CallerGone,
}

/// A press handed down to its task's window, waiting for the window manager's answer.
struct Placed {
    package: String,
    hold_ms: u32,
    /// The keys as they went down.
    keys: WindowKeys,
    android: Arc<dyn UserAndroid>,
    /// Where the press hears that its caller went away.
    signal: std::sync::mpsc::Sender<PressAnswer>,
    answer: std::sync::mpsc::Receiver<PressAnswer>,
}

impl Placed {
    /// Hands the keys up to the window. A window that did not take them has nothing to lift.
    fn release(&self) {
        let released = WindowKeys {
            down: false,
            ..self.keys.clone()
        };
        if let Err(why) = self.android.window_keys(&released) {
            eprintln!(
                "local API: the keys pressed in task {} of {} could not be released: {why}",
                self.keys.task_id, self.package
            );
        }
    }
}

/// The refusal of a press for `package`, which has no open window, saying why.
fn no_window(package: &str, why: &str) -> response::Body {
    error(
        ErrorCode::NoWindow,
        format!("{package} has no open window: {why}"),
    )
}

/// One press that waits: where its answer goes, and how many window managers given it may
/// still take it.
struct Waiting {
    answer: std::sync::mpsc::Sender<PressAnswer>,
    managers: usize,
}

/// A user's window managers and presses.
#[derive(Default)]
struct UserPresses {
    /// How many window managers of the user watch the tasks.
    managers: usize,
    waiting: HashMap<u64, Waiting>,
}

/// The presses of `dsa key` that wait for a window manager's answer, and how many window
/// managers of each user watch the tasks, so a press finds out at once when none would answer.
/// Each press is given to every window manager of its user; the first that took the keys, or
/// refused them, answers it, and it learns that no window shows its task only once every one of
/// them said so or went away.
#[derive(Default)]
pub(super) struct KeyPresses {
    users: Mutex<HashMap<String, UserPresses>>,
    next_id: AtomicU64,
}

impl KeyPresses {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, UserPresses>> {
        self.users.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A window manager of `user` watches the tasks from now on.
    pub(super) fn join(&self, user: &str) {
        self.lock().entry(user.to_string()).or_default().managers += 1;
    }

    /// A window manager of `user` went away: the presses it was given count it as having said
    /// it has no window, and those no other window manager can answer learn so now.
    pub(super) fn leave(&self, user: &str) {
        let mut users = self.lock();
        let Some(presses) = users.get_mut(user) else {
            return;
        };
        presses.managers = presses.managers.saturating_sub(1);
        presses.waiting.retain(|_, waiting| {
            waiting.managers = waiting.managers.saturating_sub(1);
            if waiting.managers > 0 {
                return true;
            }
            let _ = waiting.answer.send(PressAnswer::ManagerGone);
            false
        });
        if presses.managers == 0 && presses.waiting.is_empty() {
            users.remove(user);
        }
    }

    /// A new press of `user`, a second way into its answer (for its caller going away), and
    /// where its answer comes; `None` while no window manager of the user watches the tasks.
    #[allow(clippy::type_complexity)]
    pub(super) fn begin(
        &self,
        user: &str,
    ) -> Option<(
        u64,
        std::sync::mpsc::Sender<PressAnswer>,
        std::sync::mpsc::Receiver<PressAnswer>,
    )> {
        let mut users = self.lock();
        let presses = users.get_mut(user).filter(|presses| presses.managers > 0)?;
        let press_id = self.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let (answer, answered) = std::sync::mpsc::channel();
        let signal = answer.clone();
        presses.waiting.insert(
            press_id,
            Waiting {
                answer,
                managers: presses.managers,
            },
        );
        Some((press_id, signal, answered))
    }

    /// The press `press_id` of `user` went nowhere, and waits for nothing.
    pub(super) fn cancel(&self, user: &str, press_id: u64) {
        if let Some(presses) = self.lock().get_mut(user) {
            presses.waiting.remove(&press_id);
        }
    }

    /// A window manager of `user` answered the press `press_id`. That it shows no window
    /// counts only once every window manager given the press said so.
    pub(super) fn answer(&self, user: &str, press_id: u64, outcome: KeysOutcome) {
        let mut users = self.lock();
        let Some(presses) = users.get_mut(user) else {
            return;
        };
        let Some(waiting) = presses.waiting.get_mut(&press_id) else {
            return;
        };
        if outcome == KeysOutcome::NoWindow && waiting.managers > 1 {
            waiting.managers -= 1;
            return;
        }
        if let Some(waiting) = presses.waiting.remove(&press_id) {
            let _ = waiting.answer.send(PressAnswer::Window(outcome));
        }
    }
}

/// The sending half of each connection that watches something of a user's, by user.
type ByUser = HashMap<String, Vec<(u64, Box<dyn FrameSender>)>>;

/// The connections that watch something of each user's (the key maps, the controllers), each
/// by the sending half of its connection, so a change goes out from where it is made at once.
///
/// What is watched is read and sent under one lock, both as a connection joins and as a change
/// goes out: a change made after a connection read it finds the connection here, and two changes
/// made at once reach a connection in the order they were read, so the last it hears is the
/// latest. Whoever makes a change makes it before [`Watchers::tell`], and holds no lock that
/// reading what is watched takes.
#[derive(Default)]
pub(super) struct Watchers {
    users: Mutex<ByUser>,
    next_id: AtomicU64,
}

impl Watchers {
    fn lock(&self) -> std::sync::MutexGuard<'_, ByUser> {
        self.users.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// A connection of `user` watches from now on: its ID. `answer` first reads what is
    /// watched as it is now and sends it; when it returns false the connection does not join.
    pub(super) fn join(
        &self,
        user: &str,
        mut sender: Box<dyn FrameSender>,
        answer: impl FnOnce(&mut dyn FrameSender) -> bool,
    ) -> Option<u64> {
        let mut users = self.lock();
        if !answer(&mut *sender) {
            return None;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        users
            .entry(user.to_string())
            .or_default()
            .push((id, sender));
        Some(id)
    }

    /// The connection `id` of `user` went away.
    pub(super) fn leave(&self, user: &str, id: u64) {
        let mut users = self.lock();
        if let Some(watchers) = users.get_mut(user) {
            watchers.retain(|(known, _)| *known != id);
            if watchers.is_empty() {
                users.remove(user);
            }
        }
    }

    /// Something `user`'s connections watch changed: each hears what `frame` reads now, which is
    /// asked only when one watches. One that cannot be written to is dropped.
    pub(super) fn tell(&self, user: &str, frame: impl FnOnce() -> Vec<u8>) {
        let mut users = self.lock();
        let Some(watchers) = users.get_mut(user) else {
            return;
        };
        let frame = frame();
        watchers.retain_mut(|(_, sender)| sender.send(&frame).is_ok());
        if watchers.is_empty() {
            users.remove(user);
        }
    }
}

/// A connection that carries the caller's key maps as they change, from
/// [`HostApiClient::watch_key_maps`].
pub struct KeyMapStream {
    connection: Box<dyn Connection>,
}

impl KeyMapStream {
    /// Every key map of the caller's once one of them changes, waiting as long as it takes.
    /// An error means the connection has ended, and a new watch is needed.
    pub fn changed(&mut self) -> Result<Vec<KeyMap>, ClientError> {
        let frame = self.connection.recv(None).map_err(ClientError::Transport)?;
        match decode(&frame) {
            Ok(Envelope {
                body:
                    Some(Body::Response(Response {
                        body: Some(body), ..
                    })),
            }) => key_maps_of(body),
            Ok(_) => Err(ClientError::Malformed("expected the key maps".into())),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }
}

/// A connection that carries the caller's controllers as they change, from
/// [`HostApiClient::watch_gamepad_list`].
pub struct GamepadListStream {
    connection: Box<dyn Connection>,
}

impl GamepadListStream {
    /// The controllers once they changed, waiting as long as it takes. An error means the
    /// connection has ended, and a new watch is needed.
    pub fn changed(&mut self) -> Result<GamepadList, ClientError> {
        let frame = self.connection.recv(None).map_err(ClientError::Transport)?;
        match decode(&frame) {
            Ok(Envelope {
                body:
                    Some(Body::Response(Response {
                        body: Some(body), ..
                    })),
            }) => gamepad_list(body),
            Ok(_) => Err(ClientError::Malformed("expected the controllers".into())),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }
}

impl HostApiClient {
    /// The controllers the caller's window manager sees, whether Android has them or not.
    pub fn gamepads(&mut self) -> Result<GamepadList, ClientError> {
        let body = request::Body::ListGamepads(types::ListGamepads {});
        gamepad_list(self.exchange(body, self.timeout)?)
    }

    /// Gives Android the controller of `key`, or keeps it away, and returns the controllers
    /// as they are then.
    pub fn set_gamepad_android(
        &mut self,
        key: &str,
        android: bool,
    ) -> Result<GamepadList, ClientError> {
        let body = request::Body::SetGamepadAndroid(types::SetGamepadAndroid {
            key: key.to_string(),
            android,
        });
        gamepad_list(self.exchange(body, self.timeout)?)
    }

    /// Runs the motors of the controller of `key` for `duration_ms`, for the Games page's test.
    pub fn test_gamepad_rumble(
        &mut self,
        key: &str,
        strong: u16,
        weak: u16,
        duration_ms: u32,
    ) -> Result<(), ClientError> {
        self.done(request::Body::TestGamepadRumble(types::TestGamepadRumble {
            key: key.to_string(),
            strong: u32::from(strong),
            weak: u32::from(weak),
            duration_ms,
        }))
    }

    /// Watches the caller's controllers for the Games page: the list as it is now, and a
    /// stream that gives it again each time it changes. The connection carries nothing else
    /// from here on, so the client is used up.
    pub fn watch_gamepad_list(mut self) -> Result<(GamepadList, GamepadListStream), ClientError> {
        let body = request::Body::WatchGamepadList(types::WatchGamepadList {});
        let list = gamepad_list(self.exchange(body, self.timeout)?)?;
        Ok((
            list,
            GamepadListStream {
                connection: self.connection,
            },
        ))
    }

    /// The caller's key maps, one for each app that has one.
    pub fn key_maps(&mut self) -> Result<Vec<KeyMap>, ClientError> {
        let body = request::Body::ListKeyMaps(types::ListKeyMaps {});
        key_maps_of(self.exchange(body, self.timeout)?)
    }

    /// Watches the caller's key maps: every map as it is now, and a stream that gives them
    /// all again each time one changes. The connection carries nothing else from here on, so
    /// the client is used up.
    pub fn watch_key_maps(mut self) -> Result<(Vec<KeyMap>, KeyMapStream), ClientError> {
        let body = request::Body::WatchKeyMaps(types::WatchKeyMaps {});
        let maps = key_maps_of(self.exchange(body, self.timeout)?)?;
        Ok((
            maps,
            KeyMapStream {
                connection: self.connection,
            },
        ))
    }

    /// Presses `key_codes` (the guest's key codes) together in a window of `package`, as the
    /// keyboard would there, holds them for `hold_ms` and releases them (`dsa key`). Returns
    /// once they are released, with how many went through the app's key map and how many as
    /// key events; an app with no open window, or a window that refused them, is refused with
    /// the reason. The connection carries nothing else, so the client is used up; dropping it
    /// before the answer ends the press, and what it pressed is released.
    pub fn press_keys(
        mut self,
        package: &str,
        key_codes: &[u32],
        hold_ms: u32,
    ) -> Result<PressedKeys, ClientError> {
        let body = request::Body::PressKeys(types::PressKeys {
            package_name: package.to_string(),
            key_codes: key_codes.to_vec(),
            hold_ms,
        });
        // The answer comes once the keys are released, after the hold.
        let wait = self.timeout + Duration::from_millis(u64::from(hold_ms));
        match self.exchange(body, wait)? {
            response::Body::KeysPressed(pressed) => Ok(PressedKeys {
                mapped: pressed.mapped,
                key_events: pressed.key_events,
            }),
            _ => Err(ClientError::Malformed(
                "expected the answer that the keys were pressed".into(),
            )),
        }
    }

    /// Tells the service how the window manager's window took the press `press_id` of
    /// `dsa key` ([`TaskRequest::AnswerKeys`](crate::tasks::TaskRequest::AnswerKeys)).
    pub fn answer_window_keys(
        &mut self,
        press_id: u64,
        outcome: KeysOutcome,
    ) -> Result<(), ClientError> {
        let (kind, pressed) = outcome.to_wire();
        self.done(request::Body::AnswerWindowKeys(types::AnswerWindowKeys {
            press_id,
            outcome: kind as i32,
            mapped: pressed.mapped,
            key_events: pressed.key_events,
        }))
    }

    /// Replaces the caller's key map for one app, and returns every map as it is then.
    pub fn set_key_map(&mut self, map: &KeyMap) -> Result<Vec<KeyMap>, ClientError> {
        let body = request::Body::SetKeyMap(types::SetKeyMap {
            map: Some(map.to_wire()),
        });
        key_maps_of(self.exchange(body, self.timeout)?)
    }
}

fn gamepad_list(body: response::Body) -> Result<GamepadList, ClientError> {
    match body {
        response::Body::Gamepads(list) => Ok(GamepadList {
            controllers: list
                .controllers
                .iter()
                .map(GamepadReport::from_wire)
                .collect(),
            watched: list.watched,
        }),
        _ => Err(ClientError::Malformed("expected the controllers".into())),
    }
}

fn key_maps_of(body: response::Body) -> Result<Vec<KeyMap>, ClientError> {
    match body {
        response::Body::KeyMaps(list) => Ok(list.maps.iter().map(KeyMap::from_wire).collect()),
        _ => Err(ClientError::Malformed("expected the key maps".into())),
    }
}

impl GamepadStream {
    /// Tells the service every controller the window manager sees now. Nothing is awaited.
    pub fn report(&mut self, inventory: &[GamepadReport]) -> Result<(), ClientError> {
        send(
            &mut *self.connection,
            Body::GamepadEvent(types::GamepadEvent {
                event: Some(types::gamepad_event::Event::Inventory(
                    types::GamepadInventory {
                        controllers: inventory.iter().map(GamepadReport::to_wire).collect(),
                    },
                )),
            }),
        )
        .map_err(ClientError::Transport)
    }

    /// A second handle that sends on this connection, so one thread can wait for what the
    /// service sends ([`GamepadStream::wait`]) while another sends the controllers. `None` when
    /// the transport cannot send from a second handle.
    pub fn sender(&self) -> Option<GamepadSender> {
        self.connection
            .try_clone_sender()
            .map(|sender| GamepadSender { sender })
    }

    /// Ends this connection from another thread: a [`GamepadStream::wait`] waiting now returns
    /// an error at once, and the service hears the connection end.
    pub fn closer(&self) -> Result<Closer, ClientError> {
        self.connection.closer().map_err(ClientError::Transport)
    }

    /// The next thing the service sends, waiting as long as it takes. An error means the
    /// connection has ended.
    pub fn wait(&mut self) -> Result<FromService, ClientError> {
        loop {
            if let Some(message) = self.receive_within(None)? {
                return Ok(message);
            }
        }
    }

    /// The next thing the service sends (a rumble effect, the user's choices, the Games page's
    /// test), waiting at most `timeout`. `Ok(None)` means none came in time; an error means the
    /// connection has ended.
    pub fn receive(&mut self, timeout: Duration) -> Result<Option<FromService>, ClientError> {
        self.receive_within(Some(timeout))
    }

    fn receive_within(
        &mut self,
        timeout: Option<Duration>,
    ) -> Result<Option<FromService>, ClientError> {
        let frame = match self.connection.recv(timeout) {
            Ok(frame) => frame,
            Err(TransportError::Timeout) => return Ok(None),
            Err(error) => return Err(ClientError::Transport(error)),
        };
        match decode(&frame) {
            Ok(Envelope {
                body: Some(Body::GamepadRumble(rumble)),
            }) => {
                let strong = rumble.strong.min(u32::from(u16::MAX)) as u16;
                let weak = rumble.weak.min(u32::from(u16::MAX)) as u16;
                if rumble.key.is_empty() {
                    Ok(Some(FromService::Rumble(GamepadRumble {
                        pad_id: rumble.pad_id,
                        strong,
                        weak,
                        duration_ms: rumble.duration_ms,
                    })))
                } else {
                    Ok(Some(FromService::TestRumble {
                        key: rumble.key,
                        strong,
                        weak,
                        duration_ms: rumble.duration_ms,
                    }))
                }
            }
            Ok(Envelope {
                body: Some(Body::GamepadChoices(choices)),
            }) => Ok(Some(FromService::Choices(choices.not_in_android))),
            Ok(_) => Err(ClientError::Malformed(
                "expected a rumble effect or the controller choices".into(),
            )),
            Err(error) => Err(ClientError::Malformed(error.to_string())),
        }
    }
}

/// The sending half of a [`GamepadStream`], from [`GamepadStream::sender`].
pub struct GamepadSender {
    sender: Box<dyn FrameSender>,
}

impl GamepadSender {
    fn send_body(&mut self, body: Body) -> Result<(), ClientError> {
        let frame = encode(&Envelope { body: Some(body) });
        self.sender.send(&frame).map_err(ClientError::Transport)
    }

    /// Passes a change to a controller on, as [`GamepadStream::send`] does.
    pub fn send(&mut self, event: &crate::gamepads::GamepadEvent) -> Result<(), ClientError> {
        self.send_body(Body::GamepadEvent(super::gamepad_to_wire(event)))
    }

    /// Tells the service every controller the window manager sees now, as
    /// [`GamepadStream::report`] does.
    pub fn report(&mut self, inventory: &[GamepadReport]) -> Result<(), ClientError> {
        self.send_body(Body::GamepadEvent(types::GamepadEvent {
            event: Some(types::gamepad_event::Event::Inventory(
                types::GamepadInventory {
                    controllers: inventory.iter().map(GamepadReport::to_wire).collect(),
                },
            )),
        }))
    }
}

/// The frame that hands a window manager's connection a command of the hub.
pub(super) fn hub_frame(command: HubCommand) -> Body {
    match command {
        HubCommand::Choices(keys) => Body::GamepadChoices(types::GamepadChoices {
            not_in_android: keys,
        }),
        HubCommand::TestRumble {
            key,
            strong,
            weak,
            duration_ms,
        } => Body::GamepadRumble(types::GamepadRumble {
            pad_id: 0,
            strong: u32::from(strong),
            weak: u32::from(weak),
            duration_ms,
            key,
        }),
    }
}
