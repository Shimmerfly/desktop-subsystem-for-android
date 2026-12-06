//! The notifications of the user's Android, as Windows toast notifications.
//!
//! The window manager watches the notifications of the user's Android over the local API
//! and shows each one as a toast. A toast carries the AppUserModelID of the app that posted
//! it ([`app_user_model_id`]), the one its Start menu shortcut and its windows carry, so
//! Windows shows it under the app's own name and icon, and groups it with the app's taskbar
//! button. Each toast's tag comes from the notification's key ([`tag_of`]), so a new version
//! of a notification replaces its toast, and a notification removed in Android removes its
//! toast.
//!
//! A click on a toast opens the notification in Android. DSA is an unpackaged desktop
//! program, and Windows tells such a program of a click on its toast in one of two ways: a COM
//! server it registers and names in the shortcut (`ToastActivatorCLSID`), or a protocol the
//! toast launches. The protocol is used ([`PROTOCOL`]): Windows starts `dsa-wm.exe
//! --notification <uri>` ([`activate`]), which passes the click to the service and ends. It
//! needs no COM server running, so a click reaches Android even when the window manager has
//! restarted since the toast was shown, and it works for an app with no Start menu shortcut.
//! The click goes to the service, which wakes Android if it dozes before the app opens.
//!
//! A toast the user dismisses (`UserCanceled`) is dismissed in Android too; the service
//! leaves a notification its app made one the user cannot dismiss.
//!
//! The notification's action buttons ("Reply", "Mark as read") are the toast's buttons, so a
//! person who uses the keyboard or a screen reader acts on it from the notification centre
//! (Windows+N, then Tab), as Windows' own apps' toasts are acted on. Choosing one runs that
//! action in Android. The two kinds of button reach this program in different ways, because
//! a protocol launch carries no text:
//!
//! - A button that takes no reply launches the protocol, as a click does ([`button_uri`]):
//!   Windows starts `dsa-wm.exe --notification <uri>`, which asks the service to run the
//!   action. It works for as long as the toast is in the notification centre, whatever
//!   happened to the window manager since.
//! - A button that takes a reply sits beside a text field (`<input type="text">`), or beside
//!   the app's choices (`<input type="selection">`) when the app takes nothing else. Windows
//!   hands the text only to a program it activates: either a COM server named in the
//!   AppUserModelID's registration (`CustomActivator`), which Windows starts with the text,
//!   or the program that showed the toast, through the toast's `Activated` event, whose
//!   `ToastActivatedEventArgs.UserInput` holds each field's value. The second is used: the
//!   button is `activationType="foreground"`, its `arguments` name the notification and the
//!   button ([`reply_uri`]), and the window manager, which keeps every toast it shows,
//!   reads the reply from the event ([`reply_activation`]) and passes it to the service as
//!   it passes a dismissal. An unpackaged program gets that event for its own toasts with no
//!   registration beyond the AppUserModelID it already writes, so nothing more is
//!   installed. The cost is that a reply needs the window manager that showed the toast:
//!   one written into a toast left over from a window manager that has since ended does not
//!   reach Android. The window manager runs for as long as the user is signed in, and the
//!   service sends a notification again whenever the app changes it, which replaces the
//!   toast with one the running window manager keeps, so that is the rare case.
//!
//! The same watch carries DSA's own news about updates: that an update of Android or of DSA
//! is ready, was applied, or failed. Those toasts are DSA's ([`DSA_APP_ID`], under the
//! settings app's logo), one per kind of update, so the news that an update was applied
//! replaces the news that it was ready. A click on one opens the settings app's Updates page
//! ([`open_update_settings`]); nothing about it goes to Android. The question whether Android
//! restarts into a downloaded image has two buttons: [Restart now] launches this program with
//! [`restart_uri`], which asks the service to restart, and [Later] only closes the toast.

use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Duration;

use dsa_host_core::compositor::frame_stall::is_recovery_key;
use dsa_host_core::follower::{Reconnect, ServiceStarts};
use dsa_host_core::host_api::{HostApiClient, UNTIL_CLOSED};
use dsa_host_core::native_abi::in_user_language;
use dsa_host_core::notifications::{Notification, NotificationAction, NotificationEvent};
use dsa_host_core::queue::{self, Bell, Bells, Receiver, Sender};
use dsa_host_core::ui_language::UiLanguage;
use dsa_host_core::update::alerts::{buttons_of, is_update_key, thread_of, RESTART_NOW};
use dsa_transport::{Connector, Stop};
use sha2::{Digest, Sha256};

use crate::compositor::log::{note, CompositorLogger};
pub use crate::start_menu::{app_user_model_id, DSA_APP_ID};

/// The settings app's logo, which DSA's own toasts show.
const DSA_LOGO_PNG: &[u8] = include_bytes!("../../settings/DsaSettings/Assets/logo.png");

/// The arguments that open DSA's settings on the Updates page.
pub const UPDATE_PAGE_ARGUMENTS: [&str; 2] = ["--page", "updates"];

/// What the window manager calls itself to the service.
const BUILD: &str = "dsa-wm notifications";

/// How long a request to the service is waited for.
const ANSWER: Duration = Duration::from_secs(5);

/// The protocol a toast launches when it is clicked. A scheme only this program registers
/// starts with a reversed domain its maker owns (`thisisthepy.github.io`), so no other
/// program's scheme takes the same name; it is lowercase and at most 39 characters, the
/// limits a packaged app's protocol has too.
pub const PROTOCOL: &str = "io.github.thisisthepy.dsa-notification";

/// The protocol earlier versions registered. Its key is removed on upgrade and uninstall.
pub const OLD_PROTOCOL: &str = "dsa-notification";

/// The argument that hands `dsa-wm` the URI of a clicked toast.
pub const ARGUMENT: &str = "--notification";

/// The group every toast of Android is in; its tag tells it apart.
pub const GROUP: &str = "android";

/// The tag of the toast of the notification with `key`. Windows takes tags of at most 64
/// characters, and Android's keys are longer, so the tag is a hash of the key.
pub fn tag_of(key: &str) -> String {
    let digest = Sha256::digest(key.as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// Escapes text for an XML attribute or element.
fn xml(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // XML 1.0 has no other control characters.
            c if c.is_control() && !matches!(c, '\n' | '\t') => {}
            c => out.push(c),
        }
    }
    out
}

/// Percent-encodes `text` for a URI, keeping only unreserved characters.
fn percent_encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// The URI a click on the toast of the notification with `key` launches.
pub fn activation_uri(key: &str) -> String {
    format!("{PROTOCOL}:open?key={}", percent_encode(key))
}

/// The URI the [Restart now] button on DSA's question about a downloaded Android image
/// launches.
pub fn restart_uri(key: &str) -> String {
    format!("{PROTOCOL}:restart?key={}", percent_encode(key))
}

/// The URI the action button at place `button`, titled `title`, of the notification with
/// `key` launches: a button that takes no reply.
pub fn button_uri(key: &str, button: usize, title: &str) -> String {
    format!(
        "{PROTOCOL}:button?key={}&button={button}&title={}",
        percent_encode(key),
        percent_encode(title)
    )
}

/// The arguments of the action button at place `button`, titled `title`, of the notification
/// with `key`, for a button that takes a reply. Windows hands them, with the reply, to the
/// toast's `Activated` event ([`reply_activation`]).
pub fn reply_uri(key: &str, button: usize, title: &str) -> String {
    format!(
        "{PROTOCOL}:reply?key={}&button={button}&title={}",
        percent_encode(key),
        percent_encode(title)
    )
}

/// The id of the reply field beside the button at place `button`, which names its value in
/// the toast's user input.
pub fn reply_input_id(button: usize) -> String {
    format!("reply{button}")
}

/// One of our URIs, taken apart.
struct Launched {
    verb: String,
    key: String,
    /// The button's place and title, for a button's URI.
    button: Option<(u32, String)>,
}

/// The parts a launched URI names, or `None` for a URI that is not one of ours or is damaged.
fn launched(uri: &str) -> Option<Launched> {
    let rest = uri.trim().trim_matches('"').strip_prefix(PROTOCOL)?;
    let rest = rest.strip_prefix(':')?;
    let rest = rest.trim_start_matches('/');
    let (verb, query) = rest.split_once('?')?;
    let value = |name: &str| {
        query
            .split('&')
            .find_map(|pair| pair.strip_prefix(name)?.strip_prefix('='))
            .map(dsa_host_core::percent::decode_text)
    };
    let key = value("key")??;
    if !dsa_host_core::notifications::valid_key(&key) {
        return None;
    }
    let button = match (value("button"), value("title")) {
        (Some(button), Some(title)) => {
            let button: u32 = button?.parse().ok()?;
            if button as usize >= dsa_host_core::notifications::MAX_BUTTONS {
                return None;
            }
            Some((button, title?))
        }
        _ => None,
    };
    Some(Launched {
        verb: verb.trim_end_matches('/').to_string(),
        key,
        button,
    })
}

/// The verb and the key a launched URI names, or `None` for a URI that is not one of ours or
/// is damaged.
fn verb_and_key(uri: &str) -> Option<(String, String)> {
    launched(uri).map(|launched| (launched.verb, launched.key))
}

/// What a launched URI asks for, or `None` for a URI that is not one of ours or is damaged. A
/// reply button's URI asks for its action with no reply; the reply comes only through
/// [`reply_activation`].
pub fn parse_activation(uri: &str) -> Option<NotificationAction> {
    let launched = launched(uri)?;
    match (launched.verb.as_str(), launched.button) {
        ("open", _) => Some(NotificationAction::Open { key: launched.key }),
        ("button" | "reply", Some((button, title))) => Some(NotificationAction::Button {
            key: launched.key,
            button,
            title,
            reply: String::new(),
        }),
        _ => None,
    }
}

/// What a reply button asks for, from the toast's `Activated` event: its `arguments`, and the
/// value of each field the user filled in (`user_input`, by the field's id). `None` when the
/// arguments are not a reply button's, or when the user sent nothing; an empty reply does
/// nothing, as Android's own reply field does not send one.
pub fn reply_activation(
    arguments: &str,
    user_input: impl Fn(&str) -> Option<String>,
) -> Option<NotificationAction> {
    let launched = launched(arguments)?;
    if launched.verb != "reply" {
        return None;
    }
    let (button, title) = launched.button?;
    let reply = user_input(&reply_input_id(button as usize))?;
    if reply.trim().is_empty() {
        return None;
    }
    Some(NotificationAction::Button {
        key: launched.key,
        button,
        title,
        reply: dsa_host_core::notifications::cut_reply(reply),
    })
}

/// Whether a launched URI is the [Restart now] button of DSA's question about a downloaded
/// Android image.
pub fn is_restart(uri: &str) -> bool {
    verb_and_key(uri).is_some_and(|(verb, key)| verb == "restart" && is_update_key(&key))
}

/// The interface language the user reads Windows in, as DSA shows its own words.
pub fn user_language() -> UiLanguage {
    crate::ui_language::user_language()
}

/// The toast's XML for `notification`, with its icon at `icon` when it has one. A
/// notification of low importance or below makes no sound, as in Android.
pub fn toast_xml(notification: &Notification, icon: Option<&Path>) -> String {
    let mut lines = String::new();
    let title = if notification.title.trim().is_empty() {
        &notification.app_label
    } else {
        &notification.title
    };
    lines.push_str(&format!("<text>{}</text>", xml(title)));
    if !notification.text.trim().is_empty() {
        lines.push_str(&format!("<text>{}</text>", xml(&notification.text)));
    }
    if let Some(icon) = icon {
        lines.push_str(&format!(
            "<image placement=\"appLogoOverride\" src=\"{}\"/>",
            xml(&file_uri(icon))
        ));
    }
    let audio = if quiet(notification) {
        "<audio silent=\"true\"/>"
    } else {
        ""
    };
    // DSA's question whether Android restarts into a downloaded image: [Restart now] launches
    // this program to ask the service, and [Later] only closes the toast.
    let mut actions = String::new();
    for button in buttons_of(&notification.key, user_language()) {
        let action = if button.action == RESTART_NOW {
            format!(
                "<action content=\"{}\" arguments=\"{}\" activationType=\"protocol\"/>",
                xml(&button.label),
                xml(&restart_uri(&notification.key))
            )
        } else {
            format!(
                "<action content=\"{}\" arguments=\"dismiss\" activationType=\"system\"/>",
                xml(&button.label)
            )
        };
        actions.push_str(&action);
    }
    let (inputs, buttons) = button_xml(notification);
    actions.push_str(&buttons);
    if !actions.is_empty() {
        actions = format!("<actions>{inputs}{actions}</actions>");
    }
    format!(
        "<toast launch=\"{}\" activationType=\"protocol\"><visual><binding template=\"ToastGeneric\">{lines}</binding></visual>{actions}{audio}</toast>",
        xml(&activation_uri(&notification.key))
    )
}

/// The fields and the buttons of the notification's action buttons, as a toast's `<input>`
/// and `<action>` elements. A button with no title is left out, since Windows shows a button
/// only by its words; the others keep their places in the notification, which their URIs
/// name. A button that takes a reply gets its field beside it (`hint-inputId`): a text field
/// that shows the app's label while empty, or, when the app takes only its own choices, a
/// list of them with the first chosen.
fn button_xml(notification: &Notification) -> (String, String) {
    let mut inputs = String::new();
    let mut buttons = String::new();
    for (place, button) in notification
        .buttons
        .iter()
        .enumerate()
        .take(dsa_host_core::notifications::MAX_BUTTONS)
    {
        if button.title.trim().is_empty() {
            continue;
        }
        if !button.reply {
            buttons.push_str(&format!(
                "<action content=\"{}\" arguments=\"{}\" activationType=\"protocol\"/>",
                xml(&button.title),
                xml(&button_uri(&notification.key, place, &button.title))
            ));
            continue;
        }
        let id = reply_input_id(place);
        if button.reply_choices_only && !button.reply_choices.is_empty() {
            let choices: String = button
                .reply_choices
                .iter()
                .map(|choice| {
                    format!(
                        "<selection id=\"{}\" content=\"{}\"/>",
                        xml(choice),
                        xml(choice)
                    )
                })
                .collect();
            inputs.push_str(&format!(
                "<input id=\"{id}\" type=\"selection\" title=\"{}\" defaultInput=\"{}\">{choices}</input>",
                xml(&button.reply_label),
                xml(&button.reply_choices[0])
            ));
        } else {
            let label = if button.reply_label.trim().is_empty() {
                &button.title
            } else {
                &button.reply_label
            };
            inputs.push_str(&format!(
                "<input id=\"{id}\" type=\"text\" placeHolderContent=\"{}\"/>",
                xml(label)
            ));
        }
        buttons.push_str(&format!(
            "<action content=\"{}\" arguments=\"{}\" activationType=\"foreground\" hint-inputId=\"{id}\"/>",
            xml(&button.title),
            xml(&reply_uri(&notification.key, place, &button.title))
        ));
    }
    (inputs, buttons)
}

/// Whether the notification goes to the notification centre without popping up or making a
/// sound: one of low importance or below, as Android shows it.
pub fn quiet(notification: &Notification) -> bool {
    (0..=2).contains(&notification.importance) && !notification.high_priority
}

/// A `file:///` URI for a local path.
fn file_uri(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let encoded: String = text
        .split('/')
        .map(|part| {
            if part.ends_with(':') {
                part.to_string()
            } else {
                percent_encode(part)
            }
        })
        .collect::<Vec<_>>()
        .join("/");
    format!("file:///{}", encoded.trim_start_matches('/'))
}

/// Where the toasts' icons go: `%LOCALAPPDATA%\DSA\notifications`.
pub fn default_icon_dir() -> Option<PathBuf> {
    crate::paths::UserRoot::current().map(|root| root.notifications())
}

/// DSA's own news that the window manager raises itself, such as the notice that Android is
/// restarted because its graphics did not recover from a GPU reset. The notifications' thread
/// shows each as it shows the news about updates: under DSA's own name and logo. Each piece
/// rings the notifications' thread as it is pushed, so nothing looks for news on a timer.
#[derive(Clone, Default)]
pub struct DsaNews {
    waiting: Arc<Mutex<VecDeque<Notification>>>,
    bells: Arc<Bells>,
}

impl DsaNews {
    /// Adds a piece of news, and wakes whoever shows it.
    pub fn push(&self, notification: Notification) {
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push_back(notification);
        self.bells.ring();
    }

    /// Rings `bell` for each piece pushed from now on, and at once when some waits already.
    pub fn ring(&self, bell: &Bell) {
        self.bells.add(bell.clone());
        if !self
            .waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_empty()
        {
            bell.ring();
        }
    }

    /// Takes every piece waiting.
    pub fn take(&self) -> Vec<Notification> {
        self.waiting
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .drain(..)
            .collect()
    }
}

/// The place DSA's own news with `key` is shown in, or `None` for an app's notification: one
/// per kind of update, so the newer replaces the older, and one per notice about a recovery.
pub fn dsa_thread(key: &str) -> Option<String> {
    thread_of(key).or_else(|| is_recovery_key(key).then(|| key.to_string()))
}

/// One toast to show.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toast {
    /// The AppUserModelID it is shown under, and the app's name for it.
    pub app_id: String,
    pub app_label: String,
    /// Its tag, which a new toast with the same tag replaces.
    pub tag: String,
    pub xml: String,
    /// Whether it goes to the notification centre without popping up.
    pub quiet: bool,
    /// The key of its notification.
    pub key: String,
}

/// Shows and removes toasts. The window manager's is Windows' notification platform
/// ([`WindowsToasts`]); a test's records what it is asked.
pub trait Toasts {
    /// Shows the toast, replacing the one with its tag. What the user does with it that
    /// reaches this program rather than a launched one is reported on `acted`: a dismissal
    /// ([`NotificationAction::Dismiss`]), and a reply sent with one of its buttons
    /// ([`NotificationAction::Button`]).
    fn show(&mut self, toast: &Toast, acted: Sender<NotificationAction>) -> Result<(), String>;
    /// Removes the toast `tag` of `app_id`.
    fn remove(&mut self, app_id: &str, tag: &str) -> Result<(), String>;
}

/// The toasts shown, by notification key.
struct Shown {
    app_id: String,
    tag: String,
    icon: Option<PathBuf>,
}

/// Shows the notifications of the user's Android until `stop`, reconnecting to the service
/// whenever the connection ends. Dismissals and replies are passed back through new
/// connections made with `connector`.
///
/// A thread of its own waits on the watch with no time limit, and between watches as
/// [`Reconnect`] says, so a service that is away wakes nothing until `starts` says it
/// listens. This thread, which holds the toasts, sleeps until a change of
/// the notifications, an action of the user's on a toast, or DSA's own news rings it. Nothing
/// wakes on a timer.
pub fn sync(
    connector: Box<dyn Connector>,
    starts: &mut dyn ServiceStarts,
    toasts: &mut dyn Toasts,
    icon_dir: Option<PathBuf>,
    news: DsaNews,
    stop: Stop,
    logger: Option<Arc<CompositorLogger>>,
) {
    let (acted_tx, acted) = queue::channel();
    let (changes, changed) = queue::channel::<NotificationEvent>();
    let mut shown: HashMap<String, Shown> = HashMap::new();
    if let Some(dir) = &icon_dir {
        // Icons of an earlier run's toasts; those toasts no longer act on anything.
        let _ = std::fs::remove_dir_all(dir);
    }
    let bell = Bell::new();
    news.ring(&bell);
    acted.ring(&bell);
    changed.ring(&bell);
    let _ringing = stop.close_on_stop(bell.closer());
    let connector = Mutex::new(connector);
    thread::scope(|scope| {
        let watching = thread::Builder::new()
            .name("dsa-wm-notifications-in".into())
            .spawn_scoped(scope, || {
                watch(&connector, starts, &changes, &stop, logger.as_deref());
                drop(changes);
            });
        if let Err(why) = watching {
            note(
                logger.as_deref(),
                &format!("the notifications of Android are not watched: {why}"),
            );
        }
        let mut seen = 0;
        loop {
            // DSA's own news needs no connection to the service, so it shows while there is
            // none.
            for notification in news.take() {
                apply(
                    NotificationEvent::Posted(notification),
                    toasts,
                    &mut shown,
                    icon_dir.as_deref(),
                    &acted_tx,
                    logger.as_deref(),
                );
            }
            user_actions(&connector, &acted, logger.as_deref());
            for event in changed.try_iter() {
                apply(
                    event,
                    toasts,
                    &mut shown,
                    icon_dir.as_deref(),
                    &acted_tx,
                    logger.as_deref(),
                );
            }
            if !bell.wait(&mut seen) {
                break;
            }
        }
    });
}

/// Watches the notifications of the user's Android until `stop`, handing each change to
/// `changes`.
fn watch(
    connector: &Mutex<Box<dyn Connector>>,
    starts: &mut dyn ServiceStarts,
    changes: &queue::Sender<NotificationEvent>,
    stop: &Stop,
    logger: Option<&CompositorLogger>,
) {
    let mut last_error = String::new();
    let mut reach = Reconnect::new(starts);
    while reach.next(stop) {
        let client = {
            let mut connector = connector.lock().unwrap_or_else(|e| e.into_inner());
            HostApiClient::connect(&mut **connector, BUILD, ANSWER)
        };
        let watched = client
            .and_then(|client| client.watch_notifications())
            .and_then(|stream| stream.closer().map(|closer| (stream, closer)));
        let (mut stream, closer) = match watched {
            Ok(watched) => watched,
            Err(error) => {
                let error = error.to_string();
                if error != last_error {
                    note(
                        logger,
                        &format!("notifications cannot reach the service: {error}"),
                    );
                    last_error = error;
                }
                continue;
            }
        };
        last_error.clear();
        let _closing = stop.close_on_stop(closer);
        loop {
            match stream.next(UNTIL_CLOSED) {
                Ok(Some(event)) => {
                    if changes.send(event).is_err() {
                        return;
                    }
                }
                Ok(None) => {}
                Err(error) => {
                    if !stop.is_stopped() {
                        note(
                            logger,
                            &format!("the notifications' connection to the service ended: {error}"),
                        );
                    }
                    break;
                }
            }
        }
        reach.ended();
    }
}

/// Passes the dismissals and the replies the user made to the service.
fn user_actions(
    connector: &Mutex<Box<dyn Connector>>,
    acted: &Receiver<NotificationAction>,
    logger: Option<&CompositorLogger>,
) {
    while let Ok(action) = acted.try_recv() {
        // DSA's own news is not Android's to act on.
        if is_update_key(action.key()) || is_recovery_key(action.key()) {
            continue;
        }
        let client = {
            let mut connector = connector.lock().unwrap_or_else(|e| e.into_inner());
            HostApiClient::connect(&mut **connector, BUILD, ANSWER)
        };
        let result = client.and_then(|mut client| client.act_on_notification(&action));
        if let Err(error) = result {
            let what = match action {
                NotificationAction::Button { .. } => "a reply to a notification",
                _ => "a dismissed notification",
            };
            note(logger, &format!("{what} did not reach Android: {error}"));
        }
    }
}

/// Shows or removes a toast for one change to the notifications.
fn apply(
    event: NotificationEvent,
    toasts: &mut dyn Toasts,
    shown: &mut HashMap<String, Shown>,
    icon_dir: Option<&Path>,
    acted: &Sender<NotificationAction>,
    logger: Option<&CompositorLogger>,
) {
    match event {
        NotificationEvent::Posted(notification) => {
            let notification = in_user_language(notification, user_language());
            let ours = dsa_thread(&notification.key);
            let (app_id, tag, icon_png) = match &ours {
                Some(thread) => (DSA_APP_ID.to_string(), tag_of(thread), DSA_LOGO_PNG),
                None => (
                    app_user_model_id(&notification.package_name),
                    tag_of(&notification.key),
                    notification.icon_png.as_slice(),
                ),
            };
            let icon = icon_dir.and_then(|dir| write_icon(dir, &tag, icon_png));
            let xml = toast_xml(&notification, icon.as_deref());
            let label = if notification.app_label.trim().is_empty() {
                notification.package_name.clone()
            } else {
                notification.app_label.clone()
            };
            let toast = Toast {
                app_id: app_id.clone(),
                app_label: label,
                tag: tag.clone(),
                xml,
                quiet: quiet(&notification),
                key: notification.key.clone(),
            };
            // DSA's notice about an app (one that cannot run here): Windows updates a toast
            // of a tag it still holds in the notification centre without popping it up, so a
            // notice left there by an earlier run is removed first and shows as new.
            let is_notice = dsa_host_core::native_abi::Notice::parse(&notification.key).is_some();
            if is_notice {
                if let Err(why) = toasts.remove(&app_id, &tag) {
                    note(
                        logger,
                        &format!("an older notice's toast stayed before the new one: {why}"),
                    );
                }
            }
            match toasts.show(&toast, acted.clone()) {
                Ok(()) if is_notice => note(
                    logger,
                    &format!(
                        "the notice {} about {} is shown",
                        notification.key, notification.package_name
                    ),
                ),
                Ok(()) => {}
                Err(why) => note(
                    logger,
                    &format!(
                        "a notification of {} was not shown: {why}",
                        notification.package_name
                    ),
                ),
            }
            if let Some(old) = shown.insert(notification.key, Shown { app_id, tag, icon }) {
                if let Some(old_icon) = old.icon {
                    if !shown.values().any(|s| s.icon.as_ref() == Some(&old_icon)) {
                        let _ = std::fs::remove_file(old_icon);
                    }
                }
            }
        }
        NotificationEvent::Removed { key } => {
            let Some(gone) = shown.remove(&key) else {
                return;
            };
            if let Err(why) = toasts.remove(&gone.app_id, &gone.tag) {
                note(
                    logger,
                    &format!("a removed notification's toast stayed: {why}"),
                );
            }
            if let Some(icon) = gone.icon {
                let _ = std::fs::remove_file(icon);
            }
        }
    }
}

/// Writes a toast's icon, which Windows reads from a file. `None` without one or when it
/// cannot be written; the toast then shows the app's icon.
fn write_icon(dir: &Path, tag: &str, png: &[u8]) -> Option<PathBuf> {
    if png.is_empty() || !png.starts_with(b"\x89PNG") {
        return None;
    }
    std::fs::create_dir_all(dir).ok()?;
    let path = dir.join(format!("{tag}.png"));
    std::fs::write(&path, png).ok()?;
    Some(path)
}

/// Handles `dsa-wm --notification <uri>`, which Windows runs when a toast, or one of its
/// buttons that takes no reply, is clicked: passes the click to the service through
/// `connector`. Returns what went wrong, if anything.
pub fn activate(uri: &str, connector: &mut dyn Connector) -> Result<(), String> {
    // [Restart now] on DSA's question: the service restarts Android into the new image.
    if is_restart(uri) {
        let mut client = HostApiClient::connect(connector, "dsa-wm restart for update", ANSWER)
            .map_err(|e| e.to_string())?;
        return client
            .restart_for_update()
            .map(drop)
            .map_err(|e| e.to_string());
    }
    let action =
        parse_activation(uri).ok_or_else(|| format!("{uri:?} is not a DSA notification"))?;
    // The app's window comes from the window manager, which may bring it to the front: the
    // click gave this process that right, which it passes on.
    #[cfg(windows)]
    // SAFETY: a plain call with no pointers.
    unsafe {
        windows_sys::Win32::UI::WindowsAndMessaging::AllowSetForegroundWindow(
            windows_sys::Win32::UI::WindowsAndMessaging::ASFW_ANY,
        );
    }
    // DSA's own news about an update opens the settings where the updates are.
    if is_update_key(action.key()) {
        return match action {
            NotificationAction::Open { .. } => open_update_settings(),
            NotificationAction::Dismiss { .. } | NotificationAction::Button { .. } => Ok(()),
        };
    }
    // A notice about a recovery says what DSA did; a click only closes it.
    if is_recovery_key(action.key()) {
        return Ok(());
    }
    let mut client = HostApiClient::connect(connector, "dsa-wm notification click", ANSWER)
        .map_err(|e| e.to_string())?;
    client
        .act_on_notification(&action)
        .map_err(|e| e.to_string())
}

/// Opens DSA's settings (the settings app installed beside this program) on the Updates page.
/// The settings app runs on its own; nothing waits for it.
pub fn open_update_settings() -> Result<(), String> {
    let program =
        crate::start_menu::default_uninstaller().ok_or("the settings app's place is not known")?;
    std::process::Command::new(&program)
        .args(UPDATE_PAGE_ARGUMENTS)
        .spawn()
        .map(drop)
        .map_err(|e| format!("could not start {}: {e}", program.display()))
}

/// Registers the protocol a click on a toast launches, for the current user, to run
/// `program` (this `dsa-wm.exe`). Done each time the window manager starts, so it follows the
/// program when DSA moves.
pub fn register_protocol(program: &Path) -> Result<(), String> {
    let base = format!("Software\\Classes\\{PROTOCOL}");
    registry::set(&base, "", "URL:Desktop Subsystem for Android notification")?;
    registry::set(&base, "URL Protocol", "")?;
    registry::set(
        &format!("{base}\\shell\\open\\command"),
        "",
        &format!("\"{}\" {ARGUMENT} \"%1\"", program.display()),
    )
}

/// The current user's registry, as far as the toasts need it.
mod registry {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{
        RegCloseKey, RegCreateKeyExW, RegSetValueExW, HKEY, HKEY_CURRENT_USER, KEY_SET_VALUE,
        REG_OPTION_NON_VOLATILE, REG_SZ,
    };

    fn wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain(std::iter::once(0)).collect()
    }

    /// Sets the string `name` (empty for the key's default) of `HKCU\<path>` to `value`.
    pub fn set(path: &str, name: &str, value: &str) -> Result<(), String> {
        let path_w = wide(path);
        let name_w = wide(name);
        let value_w = wide(value);
        let mut key: HKEY = std::ptr::null_mut();
        // SAFETY: NUL-terminated strings that outlive the calls, and a key closed once.
        unsafe {
            let status = RegCreateKeyExW(
                HKEY_CURRENT_USER,
                path_w.as_ptr(),
                0,
                std::ptr::null(),
                REG_OPTION_NON_VOLATILE,
                KEY_SET_VALUE,
                std::ptr::null(),
                &mut key,
                std::ptr::null_mut(),
            );
            if status != ERROR_SUCCESS {
                return Err(format!("could not open HKCU\\{path} (error {status})"));
            }
            let status = RegSetValueExW(
                key,
                name_w.as_ptr(),
                0,
                REG_SZ,
                value_w.as_ptr() as *const u8,
                (value_w.len() * 2) as u32,
            );
            RegCloseKey(key);
            if status != ERROR_SUCCESS {
                return Err(format!("could not set HKCU\\{path} (error {status})"));
            }
        }
        Ok(())
    }
}

/// Toasts through Windows' notification platform.
///
/// An unpackaged program's toast shows only for an AppUserModelID Windows knows: one a Start
/// menu shortcut carries, which every app a launcher lists has, or one registered under
/// `HKCU\Software\Classes\AppUserModelId`. The second is written for each app that posts a
/// notification, with the app's name, so an app with no shortcut still gets its toasts.
pub struct WindowsToasts {
    /// The toasts shown, kept so Windows can call their dismissal handlers.
    live: HashMap<(String, String), windows::UI::Notifications::ToastNotification>,
    registered: std::collections::HashSet<String>,
}

impl WindowsToasts {
    pub fn new() -> WindowsToasts {
        WindowsToasts {
            live: HashMap::new(),
            registered: std::collections::HashSet::new(),
        }
    }
}

impl Default for WindowsToasts {
    fn default() -> Self {
        WindowsToasts::new()
    }
}

impl Toasts for WindowsToasts {
    fn show(&mut self, wanted: &Toast, acted: Sender<NotificationAction>) -> Result<(), String> {
        use windows::core::{IInspectable, Interface, HSTRING};
        use windows::Data::Xml::Dom::XmlDocument;
        use windows::Foundation::{IPropertyValue, TypedEventHandler};
        use windows::UI::Notifications::{
            ToastActivatedEventArgs, ToastDismissalReason, ToastDismissedEventArgs,
            ToastNotification, ToastNotificationManager,
        };

        let Toast {
            app_id,
            app_label,
            tag,
            xml,
            quiet,
            key,
        } = wanted;
        if self.registered.insert(app_id.to_string()) {
            let path = format!("Software\\Classes\\AppUserModelId\\{app_id}");
            if let Err(why) = registry::set(&path, "DisplayName", app_label) {
                self.registered.remove(app_id.as_str());
                return Err(why);
            }
        }
        let fail = |what: &str, e: windows::core::Error| format!("{what}: {e}");
        let document = XmlDocument::new().map_err(|e| fail("making the toast", e))?;
        document
            .LoadXml(&HSTRING::from(xml.as_str()))
            .map_err(|e| fail("reading the toast", e))?;
        let toast = ToastNotification::CreateToastNotification(&document)
            .map_err(|e| fail("making the toast", e))?;
        toast
            .SetTag(&HSTRING::from(tag.as_str()))
            .map_err(|e| fail("tagging the toast", e))?;
        toast
            .SetGroup(&HSTRING::from(GROUP))
            .map_err(|e| fail("tagging the toast", e))?;
        if *quiet {
            toast
                .SetSuppressPopup(true)
                .map_err(|e| fail("quieting the toast", e))?;
        }
        let key = key.clone();
        let dismissed = acted.clone();
        toast
            .Dismissed(&TypedEventHandler::<
                ToastNotification,
                ToastDismissedEventArgs,
            >::new(move |_, args| {
                if let Some(args) = args.as_ref() {
                    if args.Reason()? == ToastDismissalReason::UserCanceled {
                        let _ = dismissed.send(NotificationAction::Dismiss { key: key.clone() });
                    }
                }
                Ok(())
            }))
            .map_err(|e| fail("following the toast", e))?;
        // A reply button is activated in this process (`activationType="foreground"`), with
        // what the user wrote in the toast's user input. A click on the toast, or on a button
        // that takes no reply, launches the protocol instead and is not handled here.
        toast
            .Activated(&TypedEventHandler::<ToastNotification, IInspectable>::new(
                move |_, args| {
                    let Some(args) = args.as_ref() else {
                        return Ok(());
                    };
                    let args: ToastActivatedEventArgs = args.cast()?;
                    let arguments = args.Arguments()?.to_string();
                    let input = args.UserInput()?;
                    let value = |id: &str| -> Option<String> {
                        let value = input.Lookup(&HSTRING::from(id)).ok()?;
                        let text = value.cast::<IPropertyValue>().ok()?.GetString().ok()?;
                        Some(text.to_string())
                    };
                    if let Some(action) = reply_activation(&arguments, value) {
                        let _ = acted.send(action);
                    }
                    Ok(())
                },
            ))
            .map_err(|e| fail("following the toast", e))?;
        let notifier =
            ToastNotificationManager::CreateToastNotifierWithId(&HSTRING::from(app_id.as_str()))
                .map_err(|e| fail("reaching the notification centre", e))?;
        notifier
            .Show(&toast)
            .map_err(|e| fail("showing the toast", e))?;
        self.live.insert((app_id.clone(), tag.clone()), toast);
        Ok(())
    }

    fn remove(&mut self, app_id: &str, tag: &str) -> Result<(), String> {
        use windows::core::HSTRING;
        use windows::UI::Notifications::ToastNotificationManager;
        self.live.remove(&(app_id.to_string(), tag.to_string()));
        ToastNotificationManager::History()
            .and_then(|history| {
                history.RemoveGroupedTagWithId(
                    &HSTRING::from(tag),
                    &HSTRING::from(GROUP),
                    &HSTRING::from(app_id),
                )
            })
            .map_err(|e| format!("removing the toast: {e}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dsa_host_core::native_abi::Notice;

    fn chat(key: &str) -> Notification {
        Notification {
            key: key.into(),
            package_name: "com.example.chat".into(),
            app_label: "Chat".into(),
            title: "Ann & <Bob>".into(),
            text: "see you \"at\" noon".into(),
            icon_png: b"\x89PNG....".to_vec(),
            importance: 4,
            high_priority: true,
            clearable: true,
            when_millis: 0,
            buttons: Vec::new(),
        }
    }

    const KEY: &str = "0|com.example.chat|1|null|10100";

    fn chat_with_buttons() -> Notification {
        use dsa_host_core::notifications::NotificationButton;
        Notification {
            buttons: vec![
                NotificationButton {
                    title: "Reply".into(),
                    reply: true,
                    reply_label: "Reply to \"Ann\" & co".into(),
                    semantic_action: 1,
                    ..Default::default()
                },
                NotificationButton {
                    title: "Mark <read>".into(),
                    semantic_action: 2,
                    ..Default::default()
                },
                // Icon only: Windows shows a button by its words, so it is left out.
                NotificationButton::default(),
                NotificationButton {
                    title: "Answer".into(),
                    reply: true,
                    reply_choices: vec!["Yes".into(), "No & never".into()],
                    reply_choices_only: true,
                    ..Default::default()
                },
            ],
            ..chat(KEY)
        }
    }

    #[test]
    fn fr18_toast_has_a_button_per_action_and_a_reply_input() {
        let xml = toast_xml(&chat_with_buttons(), None);
        assert!(xml.contains("<actions>"), "{xml}");
        // The fields come before the buttons, as Windows reads them.
        let actions = &xml[xml.find("<actions>").unwrap()..];
        assert!(actions.find("<input").unwrap() < actions.find("<action ").unwrap());
        // A reply: a text field with the app's label, and its button beside it, activated in
        // this process.
        assert!(
            xml.contains(
                "<input id=\"reply0\" type=\"text\" placeHolderContent=\"Reply to &quot;Ann&quot; &amp; co\"/>"
            ),
            "{xml}"
        );
        assert!(
            xml.contains(&format!(
                "<action content=\"Reply\" arguments=\"{}\" activationType=\"foreground\" hint-inputId=\"reply0\"/>",
                super::xml(&reply_uri(KEY, 0, "Reply"))
            )),
            "{xml}"
        );
        // A button that takes no reply launches the protocol.
        assert!(
            xml.contains(&format!(
                "<action content=\"Mark &lt;read&gt;\" arguments=\"{}\" activationType=\"protocol\"/>",
                super::xml(&button_uri(KEY, 1, "Mark <read>"))
            )),
            "{xml}"
        );
        // The button with no words is left out; the one after it keeps its place.
        assert_eq!(xml.matches("<action ").count(), 3, "{xml}");
        assert!(xml.contains("hint-inputId=\"reply3\""), "{xml}");
        // Choices only: a list of them, the first chosen.
        assert!(
            xml.contains(
                "<input id=\"reply3\" type=\"selection\" title=\"\" defaultInput=\"Yes\"><selection id=\"Yes\" content=\"Yes\"/><selection id=\"No &amp; never\" content=\"No &amp; never\"/></input>"
            ),
            "{xml}"
        );
        // A notification with no buttons has no actions.
        assert!(!toast_xml(&chat(KEY), None).contains("<actions>"));
    }

    #[test]
    fn fr18_action_activation_uri_round_trips() {
        let korean = "0|com.example|1|\u{c548}\u{b155}|10100";
        for (key, place, title) in [
            (KEY, 0usize, "Mark as read"),
            (korean, 4, "\u{c77d}\u{c74c} & <done>"),
        ] {
            let expected = Some(NotificationAction::Button {
                key: key.into(),
                button: place as u32,
                title: title.into(),
                reply: String::new(),
            });
            let uri = button_uri(key, place, title);
            assert!(!uri.contains('|') && !uri.contains(' '), "{uri}");
            assert_eq!(parse_activation(&uri), expected);
            assert_eq!(parse_activation(&format!("\"{uri}\"")), expected);
            // A reply button launched as a protocol still runs, with no reply.
            assert_eq!(parse_activation(&reply_uri(key, place, title)), expected);
        }
        // A reply comes from the toast's user input, by the field beside the button.
        let arguments = reply_uri(KEY, 0, "Reply");
        let input = |id: &str| (id == "reply0").then(|| "see you \u{c548}\u{b155}".to_string());
        assert_eq!(
            reply_activation(&arguments, input),
            Some(NotificationAction::Button {
                key: KEY.into(),
                button: 0,
                title: "Reply".into(),
                reply: "see you \u{c548}\u{b155}".into(),
            })
        );
        // Nothing for an empty reply, a field that is not there, or a button that takes none.
        assert_eq!(reply_activation(&arguments, |_| Some("  ".into())), None);
        assert_eq!(reply_activation(&arguments, |_| None), None);
        assert_eq!(
            reply_activation(&button_uri(KEY, 0, "Reply"), |_| Some("hi".into())),
            None
        );
    }

    #[test]
    fn nfr5_a_button_uri_that_is_damaged_is_refused() {
        for uri in [
            "io.github.thisisthepy.dsa-notification:button?key=a",
            "io.github.thisisthepy.dsa-notification:button?key=a&button=1",
            "io.github.thisisthepy.dsa-notification:button?key=a&button=x&title=t",
            "io.github.thisisthepy.dsa-notification:button?key=a&button=-1&title=t",
            "io.github.thisisthepy.dsa-notification:button?key=a&button=5&title=t",
            "io.github.thisisthepy.dsa-notification:button?key=a&button=1&title=%zz",
            "io.github.thisisthepy.dsa-notification:button?button=1&title=t",
        ] {
            assert_eq!(parse_activation(uri), None, "{uri}");
        }
    }

    #[test]
    fn fr25_the_offer_to_run_an_app_as_arm_is_shown_in_the_users_language() {
        let offer = Notification {
            key: Notice::Offer.key("com.example.game"),
            app_label: "Game".into(),
            title: "Game could not start".into(),
            ..chat(KEY)
        };
        let korean = in_user_language(offer.clone(), UiLanguage::Korean);
        assert_eq!(korean.title, "Game을(를) 시작하지 못했습니다");
        assert!(korean.text.contains("ARM"), "{}", korean.text);
        let english = in_user_language(offer, UiLanguage::English);
        assert_eq!(english.title, "Game could not start");
        // A notification of an app is shown as the app wrote it.
        assert_eq!(in_user_language(chat(KEY), UiLanguage::Korean), chat(KEY));
        // A click on the offer reaches the service, which installs the app again.
        let key = Notice::Offer.key("com.example.game");
        assert_eq!(
            parse_activation(&activation_uri(&key)),
            Some(NotificationAction::Open { key })
        );
    }

    #[test]
    fn fr8_a_toast_carries_the_title_body_icon_and_click() {
        let xml = toast_xml(&chat(KEY), Some(Path::new("C:\\Users\\Ann Lee\\a.png")));
        assert!(xml.contains("<text>Ann &amp; &lt;Bob&gt;</text>"), "{xml}");
        assert!(
            xml.contains("<text>see you &quot;at&quot; noon</text>"),
            "{xml}"
        );
        assert!(
            xml.contains("src=\"file:///C:/Users/Ann%20Lee/a.png\""),
            "{xml}"
        );
        assert!(xml.contains("activationType=\"protocol\""));
        assert!(xml.contains(&format!("launch=\"{}\"", xml_escape_uri(KEY))));
        assert!(!xml.contains("silent"));
    }

    fn xml_escape_uri(key: &str) -> String {
        xml(&activation_uri(key))
    }

    #[test]
    fn fr8_a_low_importance_notification_is_quiet_and_a_titleless_one_shows_the_app() {
        let low = Notification {
            importance: 2,
            high_priority: false,
            title: String::new(),
            ..chat(KEY)
        };
        assert!(quiet(&low));
        let xml = toast_xml(&low, None);
        assert!(xml.contains("<audio silent=\"true\"/>"));
        assert!(xml.contains("<text>Chat</text>"));
        assert!(!xml.contains("<image"));
        assert!(!quiet(&chat(KEY)));
    }

    #[test]
    fn fr8_a_click_uri_names_the_notification_it_opens() {
        let uri = activation_uri(KEY);
        assert!(uri.starts_with("io.github.thisisthepy.dsa-notification:open?key="));
        assert!(!uri.contains('|'));
        assert_eq!(
            parse_activation(&uri),
            Some(NotificationAction::Open { key: KEY.into() })
        );
        // As Windows passes it on the command line, quoted.
        assert_eq!(
            parse_activation(&format!("\"{uri}\"")),
            Some(NotificationAction::Open { key: KEY.into() })
        );
        let korean = "0|com.example|1|\u{c548}\u{b155}|10100";
        assert_eq!(
            parse_activation(&activation_uri(korean)),
            Some(NotificationAction::Open { key: korean.into() })
        );
    }

    #[test]
    fn nfr5_a_click_uri_that_is_not_ours_or_damaged_is_refused() {
        for uri in [
            "",
            "https://example.com/?key=a",
            "io.github.thisisthepy.dsa-notification:open",
            "io.github.thisisthepy.dsa-notification:open?key=",
            "io.github.thisisthepy.dsa-notification:open?key=%zz",
            "io.github.thisisthepy.dsa-notification:open?key=%e",
            "io.github.thisisthepy.dsa-notification:delete?key=a",
            "io.github.thisisthepy.dsa-notification:open?key=%FF%FE",
        ] {
            assert_eq!(parse_activation(uri), None, "{uri}");
        }
    }

    #[test]
    fn fr8_a_tag_is_short_and_follows_the_key() {
        let tag = tag_of(KEY);
        assert_eq!(tag.len(), 32);
        assert_eq!(tag, tag_of(KEY));
        assert_ne!(tag, tag_of("0|com.example.chat|2|null|10100"));
    }

    #[derive(Default)]
    struct Recorded {
        shown: Vec<(String, String, bool)>,
        removed: Vec<(String, String)>,
        acted: Vec<(String, Sender<NotificationAction>)>,
    }

    impl Toasts for Recorded {
        fn show(&mut self, toast: &Toast, acted: Sender<NotificationAction>) -> Result<(), String> {
            self.shown
                .push((toast.app_id.clone(), toast.tag.clone(), toast.quiet));
            self.acted.push((toast.key.clone(), acted));
            Ok(())
        }
        fn remove(&mut self, app_id: &str, tag: &str) -> Result<(), String> {
            self.removed.push((app_id.into(), tag.into()));
            Ok(())
        }
    }

    #[test]
    fn fr25_a_notice_about_an_app_replaces_the_toast_left_in_the_notification_centre() {
        let mut toasts = Recorded::default();
        let mut shown = HashMap::new();
        let (tx, _rx) = queue::channel();
        let mut notice = chat(&Notice::Needs64Bit.key("com.example.chat"));
        notice.title = "Chat cannot run in DSA".into();
        apply(
            NotificationEvent::Posted(notice),
            &mut toasts,
            &mut shown,
            None,
            &tx,
            None,
        );
        // The older toast goes first, then the new one is shown, so Windows pops it up.
        assert_eq!(toasts.removed.len(), 1);
        assert_eq!(toasts.shown.len(), 1);
        // An app's own notification is only replaced.
        apply(
            NotificationEvent::Posted(chat(KEY)),
            &mut toasts,
            &mut shown,
            None,
            &tx,
            None,
        );
        assert_eq!(toasts.removed.len(), 1);
        assert_eq!(toasts.shown.len(), 2);
    }

    #[test]
    fn fr8_posting_updating_and_removing_show_replace_and_remove_the_toast() {
        let dir = std::env::temp_dir().join(format!("dsa-toasts-{}", std::process::id()));
        let mut toasts = Recorded::default();
        let mut shown = HashMap::new();
        let (tx, _rx) = queue::channel();
        apply(
            NotificationEvent::Posted(chat(KEY)),
            &mut toasts,
            &mut shown,
            Some(&dir),
            &tx,
            None,
        );
        apply(
            NotificationEvent::Posted(chat(KEY)),
            &mut toasts,
            &mut shown,
            Some(&dir),
            &tx,
            None,
        );
        let id = app_user_model_id("com.example.chat");
        assert_eq!(toasts.shown, vec![(id.clone(), tag_of(KEY), false); 2]);
        assert!(dir.join(format!("{}.png", tag_of(KEY))).exists());
        apply(
            NotificationEvent::Removed { key: KEY.into() },
            &mut toasts,
            &mut shown,
            Some(&dir),
            &tx,
            None,
        );
        assert_eq!(toasts.removed, vec![(id, tag_of(KEY))]);
        assert!(!dir.join(format!("{}.png", tag_of(KEY))).exists());
        // A removal of one never shown does nothing.
        apply(
            NotificationEvent::Removed {
                key: "other".into(),
            },
            &mut toasts,
            &mut shown,
            Some(&dir),
            &tx,
            None,
        );
        assert_eq!(toasts.removed.len(), 1);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fr15_update_news_is_dsas_own_toast_and_the_newer_replaces_the_older() {
        use dsa_host_core::update::alerts::{AlertKind, Subject, UpdateAlert};
        let dir = std::env::temp_dir().join(format!("dsa-update-toasts-{}", std::process::id()));
        let mut toasts = Recorded::default();
        let mut shown = HashMap::new();
        let (tx, _rx) = queue::channel();
        let ready = UpdateAlert::new(Subject::Program, AlertKind::Ready, "0.1.10");
        let applied = UpdateAlert::new(Subject::Program, AlertKind::Applied, "0.1.10");
        for alert in [&ready, &applied] {
            apply(
                NotificationEvent::Posted(alert.notification()),
                &mut toasts,
                &mut shown,
                Some(&dir),
                &tx,
                None,
            );
        }
        let tag = tag_of("dsa:update:program");
        assert_eq!(
            toasts.shown,
            vec![(DSA_APP_ID.to_string(), tag.clone(), false); 2],
            "both under DSA's own ID, the second in place of the first"
        );
        assert!(dir.join(format!("{tag}.png")).exists(), "the logo is shown");
        // A click opens the settings, so the click URI names the alert.
        let uri = activation_uri(&applied.key());
        let action = parse_activation(&uri).unwrap();
        assert!(dsa_host_core::update::alerts::is_update_key(action.key()));
        assert_eq!(UPDATE_PAGE_ARGUMENTS, ["--page", "updates"]);
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn nfr5_the_notice_that_android_restarts_for_its_graphics_is_dsas_own_toast() {
        use dsa_host_core::compositor::frame_stall::Notice;
        let dir = std::env::temp_dir().join(format!("dsa-recovery-toasts-{}", std::process::id()));
        let mut toasts = Recorded::default();
        let mut shown = HashMap::new();
        let (tx, _rx) = queue::channel();
        let notice = Notice::Restarting.notification(UiLanguage::English);
        apply(
            NotificationEvent::Posted(notice.clone()),
            &mut toasts,
            &mut shown,
            Some(&dir),
            &tx,
            None,
        );
        assert_eq!(
            toasts.shown,
            vec![(DSA_APP_ID.to_string(), tag_of(&notice.key), false)],
            "under DSA's own ID, never an app's"
        );
        assert!(dir.join(format!("{}.png", tag_of(&notice.key))).exists());
        // A click goes nowhere: Android has nothing to open.
        let action = parse_activation(&activation_uri(&notice.key)).unwrap();
        assert!(is_recovery_key(action.key()));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn fr14_the_question_to_restart_has_restart_now_and_later_buttons() {
        use dsa_host_core::update::alerts::{AlertKind, Subject, UpdateAlert};
        let asked = in_user_language(
            UpdateAlert::new(Subject::Android, AlertKind::Restart, "16.0.3").notification(),
            UiLanguage::English,
        );
        let xml = toast_xml(&asked, None);
        assert!(xml.contains("<actions>"), "{xml}");
        assert!(xml.contains("content=\"Restart now\""), "{xml}");
        assert!(xml.contains(&super::xml(&restart_uri(&asked.key))), "{xml}");
        assert!(
            xml.contains("content=\"Later\" arguments=\"dismiss\" activationType=\"system\""),
            "{xml}"
        );
        // [Restart now] asks the service; a click on the toast still opens the settings.
        assert!(is_restart(&restart_uri(&asked.key)));
        assert!(!is_restart(&activation_uri(&asked.key)));
        assert!(!is_restart(&restart_uri("0|com.example.chat|1|null|10100")));
        assert!(parse_activation(&restart_uri(&asked.key)).is_none());
        // Other news has no buttons.
        let ready = UpdateAlert::new(Subject::Android, AlertKind::Ready, "16.0.3").notification();
        assert!(!toast_xml(&ready, None).contains("<actions>"));
    }

    #[test]
    fn nfr5_an_icon_that_is_not_a_png_is_not_written() {
        let dir = std::env::temp_dir().join(format!("dsa-toast-icons-{}", std::process::id()));
        assert_eq!(write_icon(&dir, "t", b"GIF89a"), None);
        assert_eq!(write_icon(&dir, "t", b""), None);
        let _ = std::fs::remove_dir_all(dir);
    }
}
