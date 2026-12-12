//! The Mac's system settings that each user's Android follows: time zone, display languages,
//! regional format, 24-hour time, first day of the week, dark mode, accent color and text
//! size.
//!
//! The text size is the size of the body text style (`NSFont.preferredFontForTextStyle:`)
//! over its default of 13 points, which the accessibility text size changes; 100% when it
//! cannot be read. macOS posts no notice when that setting changes, so its preference files
//! are watched instead (`prefs_watch`).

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

#[cfg(target_os = "macos")]
pub use source::MacSettingsSource;

#[cfg(target_os = "macos")]
mod source {
    use std::ffi::c_void;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Arc;

    use dsa_host_core::system_settings::{SystemSettings, SystemSettingsSource};
    use dsa_transport::Closer;
    use objc2::msg_send;
    use objc2::rc::{autoreleasepool, Retained};
    use objc2::runtime::AnyObject;

    use super::{system_settings, MacSettings};
    use crate::devices::prefs_watch::{text_size_preference_files, PrefsWatch};
    use crate::objc::{class, ns_string, string_of};

    type CFTypeRef = *const c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    extern "C" {
        static kCFRunLoopDefaultMode: CFTypeRef;
        static kCFLocaleCurrentLocaleDidChangeNotification: CFTypeRef;
        static kCFTimeZoneSystemTimeZoneDidChangeNotification: CFTypeRef;
        fn CFRunLoopGetCurrent() -> CFTypeRef;
        fn CFRunLoopRunInMode(mode: CFTypeRef, seconds: f64, after_source: u8) -> i32;
        fn CFRunLoopWakeUp(run_loop: CFTypeRef);
        fn CFRunLoopSourceCreate(
            allocator: CFTypeRef,
            order: isize,
            context: *mut SourceContext,
        ) -> CFTypeRef;
        fn CFRunLoopAddSource(run_loop: CFTypeRef, source: CFTypeRef, mode: CFTypeRef);
        fn CFRunLoopSourceSignal(source: CFTypeRef);
        fn CFRunLoopSourceInvalidate(source: CFTypeRef);
        fn CFRetain(object: CFTypeRef) -> CFTypeRef;
        fn CFRelease(object: CFTypeRef);
        fn CFNotificationCenterGetLocalCenter() -> CFTypeRef;
        fn CFNotificationCenterGetDistributedCenter() -> CFTypeRef;
        fn CFNotificationCenterAddObserver(
            center: CFTypeRef,
            observer: *const c_void,
            callback: extern "C" fn(CFTypeRef, *mut c_void, CFTypeRef, CFTypeRef, CFTypeRef),
            name: CFTypeRef,
            object: CFTypeRef,
            suspension: isize,
        );
        fn CFNotificationCenterRemoveEveryObserver(center: CFTypeRef, observer: *const c_void);
        fn CFFileDescriptorCreate(
            allocator: CFTypeRef,
            fd: i32,
            close_on_invalidate: u8,
            callout: extern "C" fn(CFTypeRef, usize, *mut c_void),
            context: *const FileDescriptorContext,
        ) -> CFTypeRef;
        fn CFFileDescriptorEnableCallBacks(descriptor: CFTypeRef, types: usize);
        fn CFFileDescriptorCreateRunLoopSource(
            allocator: CFTypeRef,
            descriptor: CFTypeRef,
            order: isize,
        ) -> CFTypeRef;
        fn CFFileDescriptorInvalidate(descriptor: CFTypeRef);
    }

    /// `CFFileDescriptorContext`, version 0: only `info` is used.
    #[repr(C)]
    struct FileDescriptorContext {
        version: isize,
        info: *mut c_void,
        retain: *const c_void,
        release: *const c_void,
        copy_description: *const c_void,
    }

    /// `kCFFileDescriptorReadCallBack`.
    const READ_CALLBACK: usize = 1;

    /// The text size's preference files, watched on the settings thread's run loop.
    struct PrefsWatched {
        watch: PrefsWatch,
        changed: Arc<AtomicBool>,
    }

    extern "C" fn prefs_readable(descriptor: CFTypeRef, _types: usize, info: *mut c_void) {
        // SAFETY: the info is the boxed watch the source keeps until it invalidates the
        // descriptor, and the callback runs on the thread that owns both.
        let watched = unsafe { &mut *(info as *mut PrefsWatched) };
        if watched.watch.take() {
            watched.changed.store(true, Ordering::SeqCst);
        }
        // Read callbacks are one-shot (CFFileDescriptor reference): enabled again for the next.
        // SAFETY: the descriptor this callback was made for, still valid while it runs.
        unsafe { CFFileDescriptorEnableCallBacks(descriptor, READ_CALLBACK) };
    }

    /// The watch's descriptor and run loop source, and the watch itself, which they point at.
    struct PrefsOnRunLoop {
        descriptor: CFTypeRef,
        source: CFTypeRef,
        _watched: Box<PrefsWatched>,
    }

    impl PrefsOnRunLoop {
        /// Puts `watch` on this thread's run loop; `None` if Core Foundation refuses it.
        fn new(watch: PrefsWatch, changed: Arc<AtomicBool>) -> Option<PrefsOnRunLoop> {
            let mut watched = Box::new(PrefsWatched { watch, changed });
            let context = FileDescriptorContext {
                version: 0,
                info: &mut *watched as *mut PrefsWatched as *mut c_void,
                retain: std::ptr::null(),
                release: std::ptr::null(),
                copy_description: std::ptr::null(),
            };
            // SAFETY: the queue's descriptor, which the watch keeps open and closes itself
            // (so not closed on invalidation); the context is copied by the call and its info
            // lives in the box kept beside the descriptor.
            unsafe {
                let descriptor = CFFileDescriptorCreate(
                    std::ptr::null(),
                    watched.watch.fd(),
                    0,
                    prefs_readable,
                    &context,
                );
                if descriptor.is_null() {
                    return None;
                }
                let source = CFFileDescriptorCreateRunLoopSource(std::ptr::null(), descriptor, 0);
                if source.is_null() {
                    CFFileDescriptorInvalidate(descriptor);
                    CFRelease(descriptor);
                    return None;
                }
                CFRunLoopAddSource(CFRunLoopGetCurrent(), source, kCFRunLoopDefaultMode);
                CFFileDescriptorEnableCallBacks(descriptor, READ_CALLBACK);
                Some(PrefsOnRunLoop {
                    descriptor,
                    source,
                    _watched: watched,
                })
            }
        }
    }

    impl Drop for PrefsOnRunLoop {
        fn drop(&mut self) {
            // SAFETY: made by `new`; invalidated before the box its info points at goes.
            unsafe {
                CFRunLoopSourceInvalidate(self.source);
                CFRelease(self.source);
                CFFileDescriptorInvalidate(self.descriptor);
                CFRelease(self.descriptor);
            }
        }
    }

    /// `CFRunLoopSourceContext`, version 0: only `perform` is used.
    #[repr(C)]
    struct SourceContext {
        version: isize,
        info: *mut c_void,
        retain: *const c_void,
        release: *const c_void,
        copy_description: *const c_void,
        equal: *const c_void,
        hash: *const c_void,
        schedule: *const c_void,
        cancel: *const c_void,
        perform: extern "C" fn(*mut c_void),
    }

    extern "C" fn woken(_info: *mut c_void) {
        // The run loop returns after this source; the wait sees why from the flags.
    }

    /// `CFNotificationSuspensionBehaviorDeliverImmediately`.
    const DELIVER_IMMEDIATELY: isize = 4;

    /// The distributed notices macOS posts when the user changes a setting the guest follows:
    /// the appearance (light or dark), the accent and highlight colors, the preferred
    /// languages, and the date and time formats (the 24-hour clock, the first day of the
    /// week). The current locale's and the time zone's changes come as Core Foundation's own
    /// notices on the local center.
    const DISTRIBUTED: [&str; 5] = [
        "AppleInterfaceThemeChangedNotification",
        "AppleColorPreferencesChangedNotification",
        "AppleLanguagePreferencesChangedNotification",
        "AppleDatePreferencesChangedNotification",
        "AppleTimePreferencesChangedNotification",
    ];

    extern "C" fn heard(
        _center: CFTypeRef,
        observer: *mut c_void,
        _name: CFTypeRef,
        _object: CFTypeRef,
        _info: CFTypeRef,
    ) {
        // SAFETY: the observer is the flag the source keeps alive while it is registered.
        let changed = unsafe { &*(observer as *const AtomicBool) };
        changed.store(true, Ordering::SeqCst);
    }

    /// The settings thread's run loop and the source a waker on another thread signals. The
    /// source also keeps the run loop from having nothing to run, so a wait never returns at
    /// once for want of sources.
    struct RunLoop {
        run_loop: CFTypeRef,
        source: CFTypeRef,
    }

    // SAFETY: a run loop source may be signalled, and a run loop woken, from any thread; both
    // references are retained for as long as this value lives.
    unsafe impl Send for RunLoop {}
    unsafe impl Sync for RunLoop {}

    impl RunLoop {
        fn wake(&self) {
            // SAFETY: the retained source and run loop.
            unsafe {
                CFRunLoopSourceSignal(self.source);
                CFRunLoopWakeUp(self.run_loop);
            }
        }
    }

    impl Drop for RunLoop {
        fn drop(&mut self) {
            // SAFETY: made and retained when this value was made.
            unsafe {
                CFRunLoopSourceInvalidate(self.source);
                CFRelease(self.source);
                CFRelease(self.run_loop);
            }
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

    /// Reads the Mac's settings for the platform-neutral settings bridge, and hears macOS
    /// announce their changes on the run loop of the thread that made it, which must also
    /// wait on it.
    pub struct MacSettingsSource {
        changed: Arc<AtomicBool>,
        /// Set by the waker before it signals the run loop.
        woken: Arc<AtomicBool>,
        run_loop: Arc<RunLoop>,
        /// The notice names, kept while they are registered.
        _names: Vec<Retained<AnyObject>>,
        /// The text size's preference files: macOS posts no notice for that setting.
        _prefs: Option<PrefsOnRunLoop>,
    }

    impl MacSettingsSource {
        pub fn new() -> MacSettingsSource {
            let changed = Arc::new(AtomicBool::new(false));
            let observer = Arc::as_ptr(&changed) as *const c_void;
            let names: Vec<Retained<AnyObject>> =
                DISTRIBUTED.iter().map(|name| ns_string(name)).collect();
            // SAFETY: the centers are Core Foundation's own; the observer is the flag this
            // source keeps until it removes the observer on drop, and the names (NSString is a
            // CFString) live as long. The run loop is this thread's, retained here.
            let run_loop = unsafe {
                let local = CFNotificationCenterGetLocalCenter();
                for name in [
                    kCFLocaleCurrentLocaleDidChangeNotification,
                    kCFTimeZoneSystemTimeZoneDidChangeNotification,
                ] {
                    CFNotificationCenterAddObserver(
                        local,
                        observer,
                        heard,
                        name,
                        std::ptr::null(),
                        DELIVER_IMMEDIATELY,
                    );
                }
                let distributed = CFNotificationCenterGetDistributedCenter();
                for name in &names {
                    CFNotificationCenterAddObserver(
                        distributed,
                        observer,
                        heard,
                        Retained::as_ptr(name) as CFTypeRef,
                        std::ptr::null(),
                        DELIVER_IMMEDIATELY,
                    );
                }
                let run_loop = CFRetain(CFRunLoopGetCurrent());
                let mut context = SourceContext {
                    version: 0,
                    info: std::ptr::null_mut(),
                    retain: std::ptr::null(),
                    release: std::ptr::null(),
                    copy_description: std::ptr::null(),
                    equal: std::ptr::null(),
                    hash: std::ptr::null(),
                    schedule: std::ptr::null(),
                    cancel: std::ptr::null(),
                    perform: woken,
                };
                // The context is copied by the call.
                let source = CFRunLoopSourceCreate(std::ptr::null(), 0, &mut context);
                CFRunLoopAddSource(run_loop, source, kCFRunLoopDefaultMode);
                RunLoop { run_loop, source }
            };
            let prefs = std::env::var_os("HOME")
                .map(|home| text_size_preference_files(std::path::Path::new(&home)))
                .and_then(|files| PrefsWatch::new(files).ok())
                .and_then(|watch| PrefsOnRunLoop::new(watch, Arc::clone(&changed)));
            MacSettingsSource {
                changed,
                woken: Arc::new(AtomicBool::new(false)),
                run_loop: Arc::new(run_loop),
                _names: names,
                _prefs: prefs,
            }
        }
    }

    impl Default for MacSettingsSource {
        /// The source of the thread that makes it, as [`MacSettingsSource::new`].
        fn default() -> MacSettingsSource {
            MacSettingsSource::new()
        }
    }

    impl Drop for MacSettingsSource {
        fn drop(&mut self) {
            let observer = Arc::as_ptr(&self.changed) as *const c_void;
            // SAFETY: the observer this source registered on both centers.
            unsafe {
                CFNotificationCenterRemoveEveryObserver(
                    CFNotificationCenterGetLocalCenter(),
                    observer,
                );
                CFNotificationCenterRemoveEveryObserver(
                    CFNotificationCenterGetDistributedCenter(),
                    observer,
                );
            }
        }
    }

    impl SystemSettingsSource for MacSettingsSource {
        fn read(&mut self) -> SystemSettings {
            autoreleasepool(|_| system_settings(&unsafe { read_mac() }))
        }

        /// Runs this thread's run loop, with no time limit, until macOS posts one of the
        /// notices or the waker stops it.
        fn wait_for_change(&mut self) -> bool {
            loop {
                // SAFETY: this thread's run loop, in the default mode, returning after each
                // notice it handles. The time is a bound the run loop needs, not a wake-up.
                let ended = unsafe { CFRunLoopRunInMode(kCFRunLoopDefaultMode, 1.0e10, 1) };
                if self.changed.swap(false, Ordering::SeqCst) {
                    return true;
                }
                // `kCFRunLoopRunHandledSource` with no notice: the waker's source; any other
                // end (stopped, or finished for want of sources) is no notice either.
                if ended != 4 || self.woken.swap(false, Ordering::SeqCst) {
                    return false;
                }
            }
        }

        fn waker(&self) -> Closer {
            let (run_loop, woken) = (Arc::clone(&self.run_loop), Arc::clone(&self.woken));
            // A signal while the run loop does not run is handled by its next run, at once.
            Closer::new(move || {
                woken.store(true, Ordering::SeqCst);
                run_loop.wake();
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
