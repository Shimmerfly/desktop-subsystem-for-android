//! The words a host shows around a root request itself: the name of an app the guest gave
//! none, and how long the person has, in every interface language.

use dsa_host_core::ui_language::{placeholders, UiLanguage};
use dsa_host_core::ui_text::root_approval::{request_words, time_limit_text, time_words};

/// Panics when `text`, the `language` translation of `english`, is empty, holds an em dash or
/// has other placeholders than the English one.
fn assert_translation(language: UiLanguage, what: &str, english: &str, text: &str) {
    let tag = language.tag();
    assert!(!text.trim().is_empty(), "{what} is empty in {tag}");
    assert!(
        !text.contains(char::from_u32(0x2014).unwrap()),
        "{what} has an em dash in {tag}: {text}"
    );
    assert_eq!(
        placeholders(text),
        placeholders(english),
        "{what} in {tag} has other placeholders than in English: {text}"
    );
}

#[test]
fn fr17_the_request_words_read_in_every_language() {
    let english = request_words(UiLanguage::English);
    for language in UiLanguage::ALL {
        let words = request_words(language);
        for (what, en, text) in [
            ("the unnamed app", english.unnamed, words.unnamed),
            ("the time limit", english.time_limit, words.time_limit),
        ] {
            assert_translation(language, what, en, text);
        }
        assert!(words.unnamed.contains("Android"), "{language:?}");
    }
}

#[test]
fn fr35_time_limit_is_said_in_every_language() {
    for language in UiLanguage::ALL {
        for seconds in [1, 2, 5, 21, 60, 120, 300] {
            let time = time_words(seconds, language);
            let limit = time_limit_text(seconds, language).unwrap();
            assert!(limit.contains(&time), "{language:?}: {limit}");
            assert!(!limit.contains('{'), "{language:?}: {limit}");
        }
    }
    assert_eq!(time_words(1, UiLanguage::English), "1 second");
    assert_eq!(time_words(120, UiLanguage::German), "2 Minuten");
    assert_eq!(time_words(60, UiLanguage::Russian), "1 минуты");
    assert_eq!(time_words(21, UiLanguage::Russian), "21 секунды");
    assert_eq!(time_words(300, UiLanguage::Russian), "5 минут");
    assert_eq!(time_words(11, UiLanguage::Russian), "11 секунд");
    assert_eq!(
        time_limit_text(60, UiLanguage::English).as_deref(),
        Some("If nobody answers within 1 minute, the request is refused.")
    );
    assert_eq!(
        time_limit_text(300, UiLanguage::Korean).as_deref(),
        Some("5분 안에 답하지 않으면 요청은 거부됩니다.")
    );
    // A program started by an older service, which gives no time, says nothing about it.
    assert_eq!(time_limit_text(0, UiLanguage::English), None);
}
