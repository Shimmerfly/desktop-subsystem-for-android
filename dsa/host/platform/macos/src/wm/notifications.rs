//! The notifications of the user's Android, and DSA's own news about updates, in macOS's
//! Notification Center.
//!
//! The window manager watches the user's notifications over the service's local API and posts
//! each one ([`crate::shell::notifications`]), watching again whenever the service starts
//! listening again. What
//! the user does with a banner comes back from the Notification Center: a click or a clearing
//! of an Android notification goes to the service, which passes it to Android; a click on DSA's
//! news about an update opens the settings app's Updates page instead, and [Restart now] on
//! its question whether Android restarts into a downloaded image asks the service to restart.
//! An app's request to pin a shortcut is asked the same way, with [Add to desktop] and
//! [Cancel]; the answer goes to Android, and on yes the shortcut goes on the Desktop.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError, Sender};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use dsa_host_core::follower::ServiceStarts;
use dsa_host_core::host_api::UNTIL_CLOSED;
use dsa_host_unix::socket_starts::SocketStarts;
use dsa_transport::Stop;

use dsa_host_core::compositor::frame_stall::is_recovery_key;
use dsa_host_core::native_abi::in_user_language;
use dsa_host_core::notifications::{Notification, NotificationAction, NotificationEvent};
use dsa_host_core::tasks::PinShortcutRequest;
use dsa_host_core::update::alerts::is_update_key;

use super::hosts::connect;
use super::launch::AppLauncher;
use super::log;
use crate::shell::notifications::{NotificationCenter, Response, UPDATES_URL};
use crate::shell::pin_shortcuts::Pending;

/// The pin questions on screen, which the banner thread asks and the actions thread answers.
type PendingPins = Arc<Mutex<Pending>>;

/// Gives Android the user's answer to `request`, and on yes puts the shortcut on the Desktop.
fn answer_pin(
    host_api: &Path,
    launcher: &AppLauncher,
    request: &PinShortcutRequest,
    accepted: bool,
) {
    let answered = connect(host_api).and_then(|mut client| {
        client
            .answer_pin_shortcut(request.request_id, accepted)
            .map_err(|e| e.to_string())
    });
    if let Err(why) = answered {
        log(&format!(
            "{} did not hear the answer about its shortcut: {why}",
            request.package_name
        ));
    }
    if accepted {
        match launcher.pin(request) {
            Ok(link) => log(&format!(
                "put a shortcut on the Desktop: {}",
                link.display()
            )),
            Err(why) => log(&format!("the shortcut is not on the Desktop: {why}")),
        }
    }
}

/// Opens the settings app on its Updates page, through its URL scheme, which reaches it whether
/// it runs already (in the menu bar) or has to start.
fn open_updates() {
    match std::process::Command::new("/usr/bin/open")
        .arg(UPDATES_URL)
        .spawn()
    {
        Ok(mut child) => {
            let _ = thread::Builder::new()
                .name("dsa-wm-open-updates".into())
                .spawn(move || {
                    let _ = child.wait();
                });
        }
        Err(why) => log(&format!("could not open {UPDATES_URL}: {why}")),
    }
}

/// Passes what the user did with each banner on: to the service for Android's notifications,
/// to the settings app for DSA's news about updates.
fn act(
    host_api: PathBuf,
    responses: Receiver<Response>,
    pins: PendingPins,
    launcher: Arc<AppLauncher>,
) {
    for response in responses {
        let action = match response {
            Response::Notification(action) => action,
            Response::Pin {
                request_id,
                accepted,
            } => {
                let request = pins
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take(request_id);
                if let Some(request) = request {
                    answer_pin(&host_api, &launcher, &request, accepted);
                }
                continue;
            }
            // [Restart now] on DSA's question: the service restarts Android into the new image.
            Response::RestartForUpdate => {
                let asked = connect(&host_api)
                    .and_then(|mut client| client.restart_for_update().map_err(|e| e.to_string()));
                if let Err(why) = asked {
                    log(&format!("Android was not restarted: {why}"));
                }
                continue;
            }
        };
        if is_update_key(action.key()) {
            if matches!(action, NotificationAction::Open { .. }) {
                open_updates();
            }
            continue;
        }
        // A notice about a recovery says what DSA did; Android has nothing to open.
        if is_recovery_key(action.key()) {
            continue;
        }
        let result = connect(&host_api).and_then(|mut client| {
            client
                .act_on_notification(&action)
                .map_err(|e| e.to_string())
        });
        if let Err(why) = result {
            log(&format!(
                "what was done with a notification did not reach Android: {why}"
            ));
        }
    }
}

/// What the thread that holds the Notification Center works on, in the order it comes: an
/// app's request to pin a shortcut, DSA's own news, and what the watch of the user's
/// notifications says.
pub enum Work {
    Pin(PinShortcutRequest),
    News(Notification),
    Watched(NotificationEvent),
    /// The watch ended: Android's notifications shown are news no longer.
    WatchEnded,
}

/// Where the manager sends the apps' requests to pin a shortcut.
#[derive(Clone)]
pub struct Pins(Sender<Work>);

impl Pins {
    /// Gives the request back when nobody reads them any more.
    pub fn send(&self, request: PinShortcutRequest) -> Result<(), Box<Work>> {
        self.0.send(Work::Pin(request)).map_err(|e| Box::new(e.0))
    }
}

/// Where DSA's own news for the Notification Center goes.
#[derive(Clone)]
pub struct News(Sender<Work>);

impl News {
    /// Gives the notice back when nobody reads them any more.
    pub fn send(&self, notice: Notification) -> Result<(), Box<Work>> {
        self.0.send(Work::News(notice)).map_err(|e| Box::new(e.0))
    }
}

/// The senders for [`show`] and what it reads them from.
pub fn channels() -> (Pins, News, Receiver<Work>) {
    let (sender, work) = channel();
    (Pins(sender.clone()), News(sender), work)
}

/// Follows the service's watch of the user's notifications until `stop`, handing what it says
/// to `work`. The watch is waited on with no time limit and the stop closes it; between
/// watches it waits until the service starts listening (its socket appears), so a service that
/// is away wakes nothing.
fn watch(host_api: PathBuf, work: Sender<Work>, stop: Stop) {
    let mut starts = SocketStarts::new(host_api.clone());
    let mut warned = false;
    // A watch that just ended is tried again at once: the service may still be there.
    let mut try_now = true;
    while !stop.is_stopped() {
        if !try_now {
            starts.wait(&stop);
            if stop.is_stopped() {
                break;
            }
        }
        starts.arm();
        let watched = connect(&host_api)
            .and_then(|client| client.watch_notifications().map_err(|e| e.to_string()));
        let mut stream = match watched {
            Ok(stream) => stream,
            Err(why) => {
                if !warned {
                    log(&format!("notifications wait for the DSA service: {why}"));
                    warned = true;
                }
                try_now = false;
                continue;
            }
        };
        warned = false;
        try_now = true;
        let _closing = match stream.closer() {
            Ok(closer) => Some(stop.close_on_stop(closer)),
            Err(why) => {
                log(&format!(
                    "the notifications' watch cannot be ended on a stop: {why}"
                ));
                None
            }
        };
        loop {
            match stream.next(UNTIL_CLOSED) {
                Ok(Some(event)) => {
                    if work.send(Work::Watched(event)).is_err() {
                        return;
                    }
                }
                Ok(None) => {}
                Err(why) => {
                    if !stop.is_stopped() {
                        log(&format!("the notifications' watch ended: {why}"));
                    }
                    break;
                }
            }
        }
        if work.send(Work::WatchEnded).is_err() {
            return;
        }
    }
    // Wakes the thread that holds the Notification Center, which ends on the stop.
    let _ = work.send(Work::WatchEnded);
}

/// Shows the user's notifications until `stop`, and asks about each app's request to pin a
/// shortcut and shows DSA's own news as they arrive on `work` (from [`channels`]). One thread
/// holds the Notification Center and sleeps until there is work, or until the oldest pin
/// question is due to be declined; another follows the service's watch. Without the
/// Notification Center (a program not run from DSA.app) it says why and shows none, and each
/// pin request is declined.
pub fn show(
    host_api: PathBuf,
    icons: PathBuf,
    stop: Stop,
    pins_sender: &Pins,
    work: Receiver<Work>,
    launcher: Arc<AppLauncher>,
) {
    let watch_sender = pins_sender.0.clone();
    let _ = thread::Builder::new()
        .name("dsa-wm-notifications".into())
        .spawn(move || {
            let (actions, acted) = channel();
            // The buttons of DSA's questions are named once, in the language the user reads
            // as the window manager starts; each question's words follow the language as it is
            // when it is asked.
            let lang = crate::ui_language::current();
            let center = match NotificationCenter::new(actions, icons, lang) {
                Ok(center) => center,
                Err(why) => {
                    log(&format!("notifications are not shown: {why}"));
                    // With nobody to ask, the apps hear no at once.
                    for item in work {
                        if let Work::Pin(request) = item {
                            answer_pin(&host_api, &launcher, &request, false);
                        }
                    }
                    return;
                }
            };
            let pins: PendingPins = Arc::default();
            {
                let (host_api, pins, launcher) =
                    (host_api.clone(), Arc::clone(&pins), Arc::clone(&launcher));
                let _ = thread::Builder::new()
                    .name("dsa-wm-notification-actions".into())
                    .spawn(move || act(host_api, acted, pins, launcher));
            }
            {
                let (host_api, stop) = (host_api.clone(), stop.clone());
                let started = thread::Builder::new()
                    .name("dsa-wm-notification-watch".into())
                    .spawn(move || watch(host_api, watch_sender, stop));
                if let Err(why) = started {
                    log(&format!("could not start the notifications' watch: {why}"));
                }
            }
            // Android's notifications shown, to take out when the watch ends.
            let mut posted: HashSet<String> = HashSet::new();
            while !stop.is_stopped() {
                let due = pins.lock().unwrap_or_else(|e| e.into_inner()).next_expiry();
                let next = match due {
                    Some(at) => work.recv_timeout(at.saturating_duration_since(Instant::now())),
                    None => work.recv().map_err(|_| RecvTimeoutError::Disconnected),
                };
                match next {
                    Ok(Work::News(notice)) => {
                        if let Err(why) = center.post(&notice) {
                            log(&format!("DSA's notice was not shown: {why}"));
                        }
                    }
                    Ok(Work::Pin(request)) => {
                        match center.ask_pin(&request, crate::ui_language::current()) {
                            Ok(()) => pins
                                .lock()
                                .unwrap_or_else(|e| e.into_inner())
                                .asked(request, Instant::now()),
                            Err(why) => {
                                log(&format!("could not ask about a shortcut to pin: {why}"));
                                answer_pin(&host_api, &launcher, &request, false);
                            }
                        }
                    }
                    Ok(Work::Watched(NotificationEvent::Posted(notification))) => {
                        let notification =
                            in_user_language(notification, crate::ui_language::current());
                        if let Err(why) = center.post(&notification) {
                            log(&format!("a notification was not shown: {why}"));
                        } else if !is_update_key(&notification.key) {
                            posted.insert(notification.key);
                        }
                    }
                    Ok(Work::Watched(NotificationEvent::Removed { key })) => {
                        posted.remove(&key);
                        center.remove(&key);
                    }
                    // Android's notifications are news no longer once the service is gone;
                    // DSA's news about updates stays.
                    Ok(Work::WatchEnded) => {
                        for key in posted.drain() {
                            center.remove(&key);
                        }
                    }
                    Err(RecvTimeoutError::Timeout) => {}
                    Err(RecvTimeoutError::Disconnected) => return,
                }
                let expired = pins
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .expired(Instant::now());
                for request in expired {
                    center.remove(&crate::shell::pin_shortcuts::identifier(request.request_id));
                    answer_pin(&host_api, &launcher, &request, false);
                }
            }
        });
}
