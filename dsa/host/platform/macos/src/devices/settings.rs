//! The Mac's system settings that each user's Android follows: time zone, display languages,
//! regional format, 24-hour time, first day of the week, dark mode, accent color and text
//! size.
//!
//! The text size is the size of the body text style (`NSFont.preferredFontForTextStyle:`)
//! over its default of 13 points, which the accessibility text size changes; 100% when it
//! cannot be read.

use dsa_host_core::system_settings::SystemSettings;

/// What macOS says, before it is turned into the guest's terms.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MacSettings {
    /// `NSTimeZone.localTimeZone.name`.
    pub time_zone: String,
    /// `AppleLanguages`, preferred first.
    pub languages: Vec<String>,
    /// `NSLocale.currentLocale.localeIdentifier`, such as `en_US` or `en_US@rg=gbzzzz`.
    pub locale: String,
    /// The hour format `NSDateFormatter` picks for the locale's `j` template.
    pub hour_format: String,
    /// `NSCalendar.currentCalendar.firstWeekday`: 1 is Sunday.
    pub first_weekday: i64,
    /// `AppleInterfaceStyle` is `Dark`.
    pub dark: bool,
    /// `AppleAccentColor`: `None` when the user keeps the default (multicolor).
    pub accent: Option<i64>,
    /// The point size of the body text style; 0 when it cannot be read.
    pub body_points: u32,
}

/// The body text style's size at macOS's default text size, in points.
pub const DEFAULT_BODY_POINTS: u32 = 13;

/// The text size in percent for a body text style of `points`; 0 (unknown) when it is 0.
pub fn text_scale_percent(points: u32) -> u32 {
    if points == 0 {
        return 0;
    }
    (points * 100 + DEFAULT_BODY_POINTS / 2) / DEFAULT_BODY_POINTS
}

/// A macOS locale identifier as a BCP 47 tag: `en_US` becomes `en-US`, and a region
/// override (`@rg=gbzzzz`, which the regional format setting adds) becomes the region.
pub fn language_tag(identifier: &str) -> String {
    let (base, keywords) = identifier.split_once('@').unwrap_or((identifier, ""));
    let mut parts: Vec<String> = base
        .split(['_', '-'])
        .filter(|p| !p.is_empty())
        .map(str::to_string)
        .collect();
    let region = keywords
        .split(';')
        .find_map(|kw| kw.strip_prefix("rg="))
        .filter(|rg| rg.len() >= 2 && rg.is_char_boundary(2))
        .map(|rg| rg[..2].to_ascii_uppercase());
    if let Some(region) = region {
        // The region is the last part with two letters or three digits after the language.
        match parts.iter().skip(1).rposition(|p| {
            (p.len() == 2 && p.chars().all(|c| c.is_ascii_alphabetic()))
                || (p.len() == 3 && p.chars().all(|c| c.is_ascii_digit()))
        }) {
            Some(at) => parts[at + 1] = region,
            None => parts.push(region),
        }
    }
    parts.join("-")
}

/// The guest's first day of the week (1 Monday through 7 Sunday) for macOS's (1 Sunday
/// through 7 Saturday); 0 when macOS says something else.
pub fn first_day_of_week(first_weekday: i64) -> u32 {
    match first_weekday {
        1 => 7,
        2..=7 => (first_weekday - 1) as u32,
        _ => 0,
    }
}

pub use dsa_host_core::system_settings::is_24_hour_pattern as is_24_hour;

/// The accent color as 0xAARRGGBB for macOS's `AppleAccentColor`. The default (multicolor)
/// is blue, as apps show it.
pub fn accent_color(accent: Option<i64>) -> u32 {
    match accent {
        Some(-1) => 0xFF8E_8E93, // graphite
        Some(0) => 0xFFFF_3B30,  // red
        Some(1) => 0xFFFF_9500,  // orange
        Some(2) => 0xFFFF_CC00,  // yellow
        Some(3) => 0xFF28_CD41,  // green
        Some(5) => 0xFFAF_52DE,  // purple
        Some(6) => 0xFFFF_2D55,  // pink
        _ => 0xFF00_7AFF,        // blue
    }
}

/// What the guest is given for `mac`, checked.
pub fn system_settings(mac: &MacSettings) -> SystemSettings {
    let locales: Vec<String> = mac.languages.iter().map(|l| language_tag(l)).collect();
    let format = language_tag(&mac.locale);
    let regional_format = if locales.first() == Some(&format) {
        String::new()
    } else {
        format
    };
    SystemSettings {
        time_zone: mac.time_zone.clone(),
        locales,
        regional_format,
        time_24_hour: is_24_hour(&mac.hour_format),
        first_day_of_week: first_day_of_week(mac.first_weekday),
        dark_mode: mac.dark,
        accent_color: accent_color(mac.accent),
        text_scale_percent: text_scale_percent(mac.body_points),
    }
    .checked()
}

/// The folders whose entries change when a setting Android follows changes: the user's
/// preferences in `home`, which `cfprefsd` writes anew (a new file renamed over the old) when
/// a domain changes, the per-computer ones beside them, and `/private/etc`, where the time
/// zone is the `localtime` link that is replaced when it changes. macOS posts notices of these
/// changes to the distributed notification center of a run loop the settings thread does not
/// run, so their folders are watched instead (kqueue): nothing is read on a timer.
pub fn settings_folders(home: Option<&std::path::Path>) -> Vec<std::path::PathBuf> {
    let mut folders = vec![std::path::PathBuf::from("/private/etc")];
    if let Some(home) = home {
        let preferences = home.join("Library").join("Preferences");
        folders.push(preferences.join("ByHost"));
        folders.push(preferences);
    }
    folders
}

#[cfg(target_os = "macos")]
pub use source::MacSettingsSource;

#[cfg(target_os = "macos")]
mod source {
    use std::time::{Duration, Instant};

    use dsa_host_core::system_settings::{SystemSettings, SystemSettingsSource};
    use objc2::msg_send;
    use objc2::rc::autoreleasepool;
    use objc2::runtime::AnyObject;

    use super::{system_settings, MacSettings};
    use crate::objc::{class, ns_string, string_of};

    /// A kqueue that wakes when an entry of a watched folder is added, removed or renamed.
    struct FolderWatch {
        queue: std::os::fd::OwnedFd,
        _folders: Vec<std::os::fd::OwnedFd>,
    }

    impl FolderWatch {
        /// Watches every folder of `paths` that can be opened; nothing when none can.
        fn open(paths: &[std::path::PathBuf]) -> Option<FolderWatch> {
            use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
            use std::os::unix::ffi::OsStrExt;
            // SAFETY: a new kqueue; the result is checked.
            let queue = unsafe { libc::kqueue() };
            if queue < 0 {
                return None;
            }
            // SAFETY: a fresh descriptor nothing else owns.
            let queue = unsafe { OwnedFd::from_raw_fd(queue) };
            let mut folders = Vec::new();
            for path in paths {
                let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
                    continue;
                };
                // SAFETY: a NUL-terminated path; opened for events only, never read.
                let fd = unsafe { libc::open(name.as_ptr(), libc::O_EVTONLY | libc::O_CLOEXEC) };
                if fd < 0 {
                    continue;
                }
                // SAFETY: a fresh descriptor nothing else owns.
                let fd = unsafe { OwnedFd::from_raw_fd(fd) };
                let change = libc::kevent {
                    ident: fd.as_raw_fd() as libc::uintptr_t,
                    filter: libc::EVFILT_VNODE,
                    flags: libc::EV_ADD | libc::EV_CLEAR,
                    fflags: libc::NOTE_WRITE
                        | libc::NOTE_DELETE
                        | libc::NOTE_RENAME
                        | libc::NOTE_ATTRIB
                        | libc::NOTE_EXTEND,
                    data: 0,
                    udata: std::ptr::null_mut(),
                };
                // SAFETY: one change for a live queue and folder, no events read back.
                let added = unsafe {
                    libc::kevent(
                        queue.as_raw_fd(),
                        &change,
                        1,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null(),
                    )
                };
                if added == 0 {
                    folders.push(fd);
                }
            }
            (!folders.is_empty()).then_some(FolderWatch {
                queue,
                _folders: folders,
            })
        }

        /// Waits at most `timeout` for a watched folder to change. True when one did.
        fn wait(&self, timeout: Duration) -> bool {
            use std::os::fd::AsRawFd;
            let limit = libc::timespec {
                tv_sec: timeout.as_secs().min(i64::MAX as u64) as libc::time_t,
                tv_nsec: timeout.subsec_nanos() as libc::c_long,
            };
            // SAFETY: a zeroed event of the right type for the kernel to fill.
            let mut events: [libc::kevent; 8] = unsafe { std::mem::zeroed() };
            // SAFETY: the queue is live and the buffer holds the count given.
            let got = unsafe {
                libc::kevent(
                    self.queue.as_raw_fd(),
                    std::ptr::null(),
                    0,
                    events.as_mut_ptr(),
                    events.len() as libc::c_int,
                    &limit,
                )
            };
            got > 0
        }
    }

    unsafe fn read_mac() -> MacSettings {
        let mut mac = MacSettings::default();
        let Ok(defaults_class) = class(c"NSUserDefaults") else {
            return mac;
        };
        // A fresh read of the global domain, not the values cached at the process start.
        let defaults: *mut AnyObject = msg_send![defaults_class, standardUserDefaults];
        let _: bool = msg_send![defaults, synchronize];
        if let Ok(tz) = class(c"NSTimeZone") {
            let _: () = msg_send![tz, resetSystemTimeZone];
            let zone: *mut AnyObject = msg_send![tz, localTimeZone];
            mac.time_zone = string_of(msg_send![zone, name]);
        }
        let languages: *mut AnyObject =
            msg_send![defaults, stringArrayForKey: &*ns_string("AppleLanguages")];
        if !languages.is_null() {
            let count: usize = msg_send![languages, count];
            for i in 0..count {
                mac.languages
                    .push(string_of(msg_send![languages, objectAtIndex: i]));
            }
        }
        if let Ok(locale_class) = class(c"NSLocale") {
            let locale: *mut AnyObject = msg_send![locale_class, autoupdatingCurrentLocale];
            mac.locale = string_of(msg_send![locale, localeIdentifier]);
            if let Ok(formatter) = class(c"NSDateFormatter") {
                let format: *mut AnyObject = msg_send![
                    formatter,
                    dateFormatFromTemplate: &*ns_string("j"),
                    options: 0usize,
                    locale: locale
                ];
                mac.hour_format = string_of(format);
            }
        }
        if let Ok(calendar_class) = class(c"NSCalendar") {
            let calendar: *mut AnyObject = msg_send![calendar_class, autoupdatingCurrentCalendar];
            let first: usize = msg_send![calendar, firstWeekday];
            mac.first_weekday = first as i64;
        }
        let style: *mut AnyObject =
            msg_send![defaults, stringForKey: &*ns_string("AppleInterfaceStyle")];
        mac.dark = string_of(style).eq_ignore_ascii_case("dark");
        let accent_key = ns_string("AppleAccentColor");
        let accent: *mut AnyObject = msg_send![defaults, objectForKey: &*accent_key];
        if !accent.is_null() {
            let value: isize = msg_send![defaults, integerForKey: &*accent_key];
            mac.accent = Some(value as i64);
        }
        // NSFontTextStyleBody; the font is AppKit's, so without AppKit the size stays unknown.
        if let (Ok(font_class), Ok(dictionary_class)) = (class(c"NSFont"), class(c"NSDictionary")) {
            let options: *mut AnyObject = msg_send![dictionary_class, dictionary];
            let font: *mut AnyObject = msg_send![
                font_class,
                preferredFontForTextStyle: &*ns_string("UICTFontTextStyleBody"),
                options: options
            ];
            if !font.is_null() {
                let points: f64 = msg_send![font, pointSize];
                if points.is_finite() && points > 0.0 {
                    mac.body_points = points.round() as u32;
                }
            }
        }
        mac
    }

    /// Reads the Mac's settings for the platform-neutral settings bridge, and waits for their
    /// folders to change.
    pub struct MacSettingsSource {
        last: Option<SystemSettings>,
        watch: Option<FolderWatch>,
    }

    impl Default for MacSettingsSource {
        fn default() -> MacSettingsSource {
            MacSettingsSource::new()
        }
    }

    impl MacSettingsSource {
        pub fn new() -> MacSettingsSource {
            let watch = FolderWatch::open(&super::settings_folders(
                std::env::var_os("HOME")
                    .map(std::path::PathBuf::from)
                    .as_deref(),
            ));
            if watch.is_none() {
                eprintln!(
                    "settings: the preference folders cannot be watched; Android hears of a \
                     change to the Mac's settings when they are next sent"
                );
            }
            MacSettingsSource { last: None, watch }
        }
    }

    impl SystemSettingsSource for MacSettingsSource {
        fn read(&mut self) -> SystemSettings {
            let settings = autoreleasepool(|_| system_settings(&unsafe { read_mac() }));
            self.last = Some(settings.clone());
            settings
        }

        fn wait_for_change(&mut self, timeout: Duration) -> bool {
            let until = Instant::now() + timeout;
            loop {
                let left = until.saturating_duration_since(Instant::now());
                let changed = match &self.watch {
                    Some(watch) => watch.wait(left),
                    None => {
                        std::thread::sleep(left);
                        false
                    }
                };
                if !changed {
                    return false;
                }
                // Another domain's file may have changed: only a change to what Android
                // follows counts.
                let now = autoreleasepool(|_| system_settings(&unsafe { read_mac() }));
                if self.last.as_ref() != Some(&now) {
                    return true;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr26_the_settings_wake_on_their_folders_changing_not_a_timer() {
        let home = std::path::Path::new("/Users/ann");
        let folders = settings_folders(Some(home));
        // The time zone's link, and every preference domain, the global one with them.
        assert!(folders.contains(&std::path::PathBuf::from("/private/etc")));
        assert!(folders.contains(&home.join("Library/Preferences")));
        assert!(folders.contains(&home.join("Library/Preferences/ByHost")));
        assert_eq!(
            settings_folders(None),
            vec![std::path::PathBuf::from("/private/etc")]
        );
    }

    #[test]
    fn fr30_locale_identifiers_read_as_language_tags() {
        assert_eq!(language_tag("en_US"), "en-US");
        assert_eq!(language_tag("ko-KR"), "ko-KR");
        assert_eq!(language_tag("zh-Hans-CN"), "zh-Hans-CN");
        assert_eq!(language_tag("en_US@rg=gbzzzz"), "en-GB");
        assert_eq!(language_tag("en@rg=dezzzz"), "en-DE");
        assert_eq!(language_tag("es_419"), "es-419");
    }

    #[test]
    fn fr30_the_week_starts_on_the_same_day_as_on_the_mac() {
        assert_eq!(first_day_of_week(1), 7);
        assert_eq!(first_day_of_week(2), 1);
        assert_eq!(first_day_of_week(7), 6);
        assert_eq!(first_day_of_week(0), 0);
    }

    #[test]
    fn fr30_the_clock_follows_the_locales_hour_format() {
        assert!(is_24_hour("HH"));
        assert!(!is_24_hour("h a"));
        assert!(!is_24_hour("'H' h a"));
        assert!(is_24_hour("k"));
    }

    #[test]
    fn fr30_the_accent_color_follows_the_macs() {
        assert_eq!(accent_color(None), 0xFF00_7AFF);
        assert_eq!(accent_color(Some(0)), 0xFFFF_3B30);
        assert_eq!(accent_color(Some(-1)), 0xFF8E_8E93);
        assert_eq!(accent_color(Some(42)), 0xFF00_7AFF);
    }

    #[test]
    fn fr4_the_text_size_follows_the_macs_body_text() {
        assert_eq!(text_scale_percent(13), 100);
        assert_eq!(text_scale_percent(20), 154);
        assert_eq!(text_scale_percent(0), 0, "unknown, which counts as 100");
        let settings = system_settings(&MacSettings {
            body_points: 26,
            ..MacSettings::default()
        });
        assert_eq!(settings.text_scale_percent, 200);
    }

    #[test]
    fn fr30_mac_settings_reach_the_guest_in_its_terms() {
        let settings = system_settings(&MacSettings {
            time_zone: "Asia/Seoul".into(),
            languages: vec!["ko-KR".into(), "en-US".into()],
            locale: "ko_KR".into(),
            hour_format: "a h시".into(),
            first_weekday: 1,
            dark: true,
            accent: Some(5),
            body_points: 13,
        });
        assert_eq!(settings.time_zone, "Asia/Seoul");
        assert_eq!(settings.locales, vec!["ko-KR", "en-US"]);
        // The format is the first language's, so it is not repeated.
        assert_eq!(settings.regional_format, "");
        assert!(!settings.time_24_hour);
        assert_eq!(settings.first_day_of_week, 7);
        assert!(settings.dark_mode);
        assert_eq!(settings.accent_color, 0xFFAF_52DE);

        let british = system_settings(&MacSettings {
            languages: vec!["en-US".into()],
            locale: "en_US@rg=gbzzzz".into(),
            ..MacSettings::default()
        });
        assert_eq!(british.regional_format, "en-GB");
    }
}
