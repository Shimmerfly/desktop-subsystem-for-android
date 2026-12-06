//! The host's system settings, which each user's Android follows: the time zone, the display
//! languages, the regional format, the app theme (light or dark), the accent color and the
//! text size.
//!
//! The platform reads them in the user's own session, where they belong to the user (on
//! Windows, the window manager reads them and watches for `WM_SETTINGCHANGE`), and hands them
//! to the service over the local API. The service keeps the latest for the user's Android and
//! gives them to its agent each time the agent connects and whenever they change; the agent
//! makes them the guest's. The user does not change them in the guest.
//!
//! What arrives from a client is checked here, so a value the guest could not take never
//! reaches it.
//!
//! Nothing here names a host operating system API.

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::thread;
use std::time::Duration;

use dsa_protocol::control;
use dsa_protocol::host_api::types;
use dsa_transport::{Closer, Connector, Stop};

use crate::follower::ServiceStarts;
use crate::guest_display;
use crate::host_api::{HostApiClient, StatusNews};

/// How long [`follow`] waits for the service to answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// The most display languages passed on.
pub const MAX_LOCALES: usize = 16;

/// The longest BCP 47 tag or time zone name passed on, in bytes.
pub const MAX_NAME: usize = 64;

/// A user's host system settings.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemSettings {
    /// An IANA time zone name, such as `Asia/Seoul`; empty when the host cannot name it.
    pub time_zone: String,
    /// The display languages as BCP 47 tags, preferred first.
    pub locales: Vec<String>,
    /// The locale dates, times and numbers are formatted by; empty when it is the first
    /// language.
    pub regional_format: String,
    /// Whether times are shown on a 24-hour clock.
    pub time_24_hour: bool,
    /// The first day of the week: 1 is Monday through 7, Sunday; 0 when unknown.
    pub first_day_of_week: u32,
    /// Whether apps use the dark theme.
    pub dark_mode: bool,
    /// The accent color as 0xAARRGGBB; 0 when there is none.
    pub accent_color: u32,
    /// The size of text the user asked for, in percent of the default (Windows' text size,
    /// a desktop's text scaling factor); 0 when unknown, which counts as 100. The guest's
    /// font scale follows it ([`guest_display::font_scale`]).
    pub text_scale_percent: u32,
}

/// Whether `tag` reads as a BCP 47 language tag: ASCII letters and digits in parts of one to
/// eight, joined by hyphens, starting with a language of two or three letters.
pub fn is_language_tag(tag: &str) -> bool {
    let parts: Vec<&str> = tag.split('-').collect();
    let first = parts[0];
    tag.len() <= MAX_NAME
        && (2..=3).contains(&first.len())
        && first.bytes().all(|b| b.is_ascii_alphabetic())
        && parts.iter().all(|part| {
            (1..=8).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_alphanumeric())
        })
}

/// Whether a time format pattern (an `NSDateFormatter` hour format, or Windows'
/// `LOCALE_SSHORTTIME` such as "HH:mm" or "h:mm tt") shows a 24-hour clock. The letters outside
/// quotes decide, the first hour letter first: `H` and `k` are a 24-hour clock, `h` and `K` a
/// 12-hour one. Quoted text is literal, not a pattern.
pub fn is_24_hour_pattern(pattern: &str) -> bool {
    let mut quoted = false;
    for c in pattern.chars() {
        match c {
            '\'' => quoted = !quoted,
            'H' | 'k' if !quoted => return true,
            'h' | 'K' if !quoted => return false,
            _ => {}
        }
    }
    false
}

/// Whether `name` reads as an IANA time zone name: letters, digits and `/_+-`, such as
/// `America/Argentina/Buenos_Aires` or `Etc/GMT+9`.
pub fn is_time_zone(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_NAME
        && !name.starts_with('/')
        && !name.contains("..")
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'+' | b'-'))
}

impl SystemSettings {
    /// These settings with every value the guest could not take left out: a time zone or a
    /// language that does not read as one, languages past [`MAX_LOCALES`] or named twice, and
    /// a day of the week past Sunday.
    pub fn checked(&self) -> SystemSettings {
        let mut locales: Vec<String> = Vec::new();
        for tag in &self.locales {
            let tag = tag.trim().replace('_', "-");
            if is_language_tag(&tag)
                && !locales.iter().any(|known| known.eq_ignore_ascii_case(&tag))
                && locales.len() < MAX_LOCALES
            {
                locales.push(tag);
            }
        }
        let regional_format = self.regional_format.trim().replace('_', "-");
        SystemSettings {
            time_zone: if is_time_zone(self.time_zone.trim()) {
                self.time_zone.trim().to_string()
            } else {
                String::new()
            },
            locales,
            regional_format: if is_language_tag(&regional_format) {
                regional_format
            } else {
                String::new()
            },
            time_24_hour: self.time_24_hour,
            first_day_of_week: if self.first_day_of_week <= 7 {
                self.first_day_of_week
            } else {
                0
            },
            dark_mode: self.dark_mode,
            accent_color: self.accent_color,
            text_scale_percent: match self.text_scale_percent {
                0 => 0,
                percent => percent.clamp(
                    guest_display::MIN_TEXT_SCALE_PERCENT,
                    guest_display::MAX_TEXT_SCALE_PERCENT,
                ),
            },
        }
    }

    /// The control message that carries these settings to the guest. The font scale is
    /// always set, even when the text size is unknown (it is then 1), so the guest never keeps
    /// a scale the host no longer asks for.
    pub fn to_control(&self) -> control::SystemSettings {
        control::SystemSettings {
            time_zone: self.time_zone.clone(),
            locales: self.locales.clone(),
            regional_format: self.regional_format.clone(),
            time_24_hour: self.time_24_hour,
            first_day_of_week: self.first_day_of_week,
            dark_mode: self.dark_mode,
            accent_color: self.accent_color,
            font_scale: guest_display::font_scale(self.text_scale_percent),
        }
    }

    /// The settings a local API message carries, checked.
    pub fn from_wire(settings: &types::SystemSettings) -> SystemSettings {
        SystemSettings {
            time_zone: settings.time_zone.clone(),
            locales: settings.locales.clone(),
            regional_format: settings.regional_format.clone(),
            time_24_hour: settings.time_24_hour,
            first_day_of_week: settings.first_day_of_week,
            dark_mode: settings.dark_mode,
            accent_color: settings.accent_color,
            text_scale_percent: settings.text_scale_percent,
        }
        .checked()
    }

    /// The local API message that carries these settings.
    pub fn to_wire(&self) -> types::SystemSettings {
        types::SystemSettings {
            time_zone: self.time_zone.clone(),
            locales: self.locales.clone(),
            regional_format: self.regional_format.clone(),
            time_24_hour: self.time_24_hour,
            first_day_of_week: self.first_day_of_week,
            dark_mode: self.dark_mode,
            accent_color: self.accent_color,
            text_scale_percent: self.text_scale_percent,
        }
    }
}

/// Reads the host's system settings for [`follow`], and says when they may have changed.
pub trait SystemSettingsSource {
    /// The settings now.
    fn read(&mut self) -> SystemSettings;
    /// Waits, with no time limit, for word that the settings may have changed (on Windows,
    /// `WM_SETTINGCHANGE` or `WM_TIMECHANGE`), or until the [`waker`](Self::waker) is used.
    /// Returns whether word of a change came. A source that hears of changes on a window
    /// answers that window's messages while it waits.
    fn wait_for_change(&mut self) -> bool;
    /// A closer that ends the wait in progress, or the next one, at once, from any thread:
    /// [`follow`] uses it when the service begins listening again and when it stops.
    fn waker(&self) -> Closer;
}

/// Where the watch of the service stands, for the thread that sends the settings: a number
/// that grows each time a watch begins (a service that started again has none of the
/// settings), zero until the first.
#[derive(Default)]
struct Reach(AtomicU64);

/// Gives the user's Android the host's system settings until `stop` comes: once each time the
/// service is reached (when it starts again it has none of them), and each time `source`
/// says they may have changed and they did.
///
/// It waits on nothing but those: the calling thread waits on the source's own word of a
/// change ([`SystemSettingsSource::wait_for_change`]), and a thread of its own follows the
/// service through a watch of the status ([`crate::follower::follow_status`]), which wakes
/// the source through its waker when a watch begins; between watches it waits for `starts`
/// to say the service listens again. The settings go to `log` only when they differ from those
/// last sent.
pub fn follow(
    connector: Box<dyn Connector>,
    build: &str,
    source: &mut dyn SystemSettingsSource,
    mut starts: Box<dyn ServiceStarts>,
    stop: &Stop,
    log: &(dyn Fn(&str) + Sync),
) {
    let connector = Mutex::new(connector);
    let connect = || {
        let mut connector = connector.lock().unwrap_or_else(|e| e.into_inner());
        HostApiClient::connect(&mut **connector, build, CONNECT_TIMEOUT)
            .map_err(|why| why.to_string())
    };
    let reach = Reach::default();
    let waker = source.waker();
    let _waking = stop.close_on_stop(waker.clone());
    thread::scope(|scope| {
        let watching = thread::Builder::new()
            .name("dsa-settings-service".into())
            .spawn_scoped(scope, || {
                let said = std::cell::Cell::new(false);
                let fresh = std::cell::Cell::new(true);
                crate::follower::follow_status(
                    stop,
                    &mut *starts,
                    &connect,
                    |news| {
                        if matches!(news, StatusNews::Status(_)) && fresh.replace(false) {
                            said.set(false);
                            reach.0.fetch_add(1, Ordering::SeqCst);
                            waker.close();
                        }
                    },
                    |why| {
                        fresh.set(true);
                        if !said.replace(true) {
                            log(&format!(
                                "system settings: cannot give Android the settings yet: {why}"
                            ));
                        }
                    },
                );
            });
        if let Err(why) = watching {
            log(&format!(
                "system settings: the service cannot be followed, so Android does not get the \
                 settings: {why}"
            ));
            return;
        }
        send_on_change(&connect, source, &reach, stop, log);
    });
}

/// The calling thread's part of [`follow`]: reads the settings when the source says they may
/// have changed, and sends them when they did or when a new watch of the service began.
fn send_on_change(
    connect: &dyn Fn() -> Result<HostApiClient, String>,
    source: &mut dyn SystemSettingsSource,
    reach: &Reach,
    stop: &Stop,
    log: &dyn Fn(&str),
) {
    let mut client: Option<HostApiClient> = None;
    let mut told: Option<SystemSettings> = None;
    let mut sent_to = 0;
    let mut settings: Option<SystemSettings> = None;
    let mut changed = true;
    while !stop.is_stopped() {
        if changed || settings.is_none() {
            settings = Some(source.read().checked());
        }
        let reached = reach.0.load(Ordering::SeqCst);
        if let Some(now) = settings.as_ref().filter(|_| reached != 0) {
            let new = told.as_ref() != Some(now);
            if new || reached != sent_to {
                if client.is_none() {
                    client = connect().ok();
                }
                let sent = client
                    .as_mut()
                    .map(|client| client.set_system_settings(now).map_err(|e| e.to_string()));
                match sent {
                    Some(Ok(())) => {
                        sent_to = reached;
                        if new {
                            log(&follows_line(now));
                            told = Some(now.clone());
                        }
                    }
                    // The watch says when the service is back, and they go again then.
                    Some(Err(why)) => {
                        client = None;
                        log(&format!(
                            "system settings: the service connection ended: {why}"
                        ));
                    }
                    None => {}
                }
            }
        }
        changed = source.wait_for_change();
    }
}

fn follows_line(settings: &SystemSettings) -> String {
    format!(
        "system settings: Android follows time zone {:?}, languages {:?}, {} theme, text size \
         {}%",
        settings.time_zone,
        settings.locales,
        if settings.dark_mode { "dark" } else { "light" },
        if settings.text_scale_percent == 0 {
            100
        } else {
            settings.text_scale_percent
        }
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr30_the_clock_follows_the_hour_letter_of_the_time_pattern() {
        assert!(is_24_hour_pattern("HH"));
        assert!(is_24_hour_pattern("HH:mm"));
        assert!(!is_24_hour_pattern("h a"));
        assert!(!is_24_hour_pattern("h:mm tt"));
        assert!(!is_24_hour_pattern("'H' h a"));
        assert!(!is_24_hour_pattern("h 'H' mm"));
        assert!(is_24_hour_pattern("k"));
        assert!(!is_24_hour_pattern("K"));
        assert!(!is_24_hour_pattern(""));
    }

    fn seoul() -> SystemSettings {
        SystemSettings {
            time_zone: "Asia/Seoul".into(),
            locales: vec!["ko-KR".into(), "en-US".into()],
            regional_format: "ko-KR".into(),
            time_24_hour: false,
            first_day_of_week: 7,
            dark_mode: true,
            accent_color: 0xFF00_78D4,
            text_scale_percent: 100,
        }
    }

    #[test]
    fn fr30_settings_the_guest_can_take_pass_unchanged() {
        assert_eq!(seoul().checked(), seoul());
        let control = seoul().to_control();
        assert_eq!(control.time_zone, "Asia/Seoul");
        assert_eq!(control.locales, vec!["ko-KR", "en-US"]);
        assert!(control.dark_mode);
        assert_eq!(control.accent_color, 0xFF00_78D4);
    }

    #[test]
    fn fr30_values_the_guest_could_not_take_are_left_out() {
        let odd = SystemSettings {
            time_zone: "../../etc/passwd".into(),
            locales: vec![
                "en_GB".into(),
                "en-gb".into(),
                "not a tag".into(),
                "x".into(),
            ],
            regional_format: "!!".into(),
            first_day_of_week: 9,
            ..seoul()
        }
        .checked();
        assert_eq!(odd.time_zone, "");
        assert_eq!(odd.locales, vec!["en-GB"]);
        assert_eq!(odd.regional_format, "");
        assert_eq!(odd.first_day_of_week, 0);
        let many = SystemSettings {
            locales: (0..40).map(|i| format!("en-x{i:02}")).collect(),
            ..seoul()
        }
        .checked();
        assert_eq!(many.locales.len(), MAX_LOCALES);
    }

    #[test]
    fn fr30_time_zone_names_read_as_iana_names() {
        assert!(is_time_zone("America/Argentina/Buenos_Aires"));
        assert!(is_time_zone("Etc/GMT+9"));
        assert!(is_time_zone("UTC"));
        assert!(!is_time_zone(""));
        assert!(!is_time_zone("/etc/localtime"));
        assert!(!is_time_zone("Asia/Seoul; rm"));
    }
}
