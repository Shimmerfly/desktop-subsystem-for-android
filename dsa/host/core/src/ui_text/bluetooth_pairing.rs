//! The words of the question a Bluetooth pairing that an Android app asked for is confirmed
//! with, in each of the languages the interface is shown in.
//!
//! The host asks once, in its own dialog, and Android's side of the pairing then completes
//! without asking again. A device that only needs consent is asked about by name; one that
//! shows a code is asked about with the code, which the user compares with the device's.

use crate::ui_language::UiLanguage;

/// The question's words in one language. The heading has `{device}`, the device's name; the
/// body that compares codes has `{code}`, the six digits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PairingQuestionText {
    pub heading: &'static str,
    /// The body when the device only needs consent.
    pub consent: &'static str,
    /// The body when the user compares a code with the device's.
    pub compare: &'static str,
    pub pair: &'static str,
    pub cancel: &'static str,
}

/// The question's words in `language`.
pub fn pairing_question_text(language: UiLanguage) -> PairingQuestionText {
    let words = |heading, consent, compare, pair, cancel| PairingQuestionText {
        heading,
        consent,
        compare,
        pair,
        cancel,
    };
    match language {
        UiLanguage::English => words(
            "Pair with \u{201c}{device}\u{201d}?",
            "An Android app wants to pair with this device.",
            "An Android app wants to pair with this device. Pair only if the device shows {code}.",
            "Pair",
            "Cancel",
        ),
        UiLanguage::Korean => words(
            "\u{201c}{device}\u{201d}와(과) 페어링할까요?",
            "Android 앱이 이 장치와 페어링하려고 합니다.",
            "Android 앱이 이 장치와 페어링하려고 합니다. 장치에 {code}이(가) 표시될 때만 페어링하세요.",
            "페어링",
            "취소",
        ),
        UiLanguage::Japanese => words(
            "「{device}」とペアリングしますか?",
            "Android アプリがこのデバイスとペアリングしようとしています。",
            "Android アプリがこのデバイスとペアリングしようとしています。デバイスに {code} と表示されている場合のみペアリングしてください。",
            "ペアリング",
            "キャンセル",
        ),
        UiLanguage::ChineseSimplified => words(
            "要与\u{201c}{device}\u{201d}配对吗?",
            "一个 Android 应用想要与此设备配对。",
            "一个 Android 应用想要与此设备配对。仅当设备显示 {code} 时才进行配对。",
            "配对",
            "取消",
        ),
        UiLanguage::ChineseTraditional => words(
            "要與「{device}」配對嗎?",
            "一個 Android 應用程式想要與此裝置配對。",
            "一個 Android 應用程式想要與此裝置配對。只有在裝置顯示 {code} 時才進行配對。",
            "配對",
            "取消",
        ),
        UiLanguage::Spanish => words(
            "¿Emparejar con \u{201c}{device}\u{201d}?",
            "Una aplicación de Android quiere emparejarse con este dispositivo.",
            "Una aplicación de Android quiere emparejarse con este dispositivo. Empareja solo si el dispositivo muestra {code}.",
            "Emparejar",
            "Cancelar",
        ),
        UiLanguage::French => words(
            "Associer \u{ab}\u{a0}{device}\u{a0}\u{bb}\u{a0}?",
            "Une application Android veut s\u{2019}associer à cet appareil.",
            "Une application Android veut s\u{2019}associer à cet appareil. N\u{2019}associez que si l\u{2019}appareil affiche {code}.",
            "Associer",
            "Annuler",
        ),
        UiLanguage::German => words(
            "Mit \u{201e}{device}\u{201c} koppeln?",
            "Eine Android-App möchte sich mit diesem Gerät koppeln.",
            "Eine Android-App möchte sich mit diesem Gerät koppeln. Koppeln Sie nur, wenn das Gerät {code} anzeigt.",
            "Koppeln",
            "Abbrechen",
        ),
        UiLanguage::PortugueseBrazil => words(
            "Emparelhar com \u{201c}{device}\u{201d}?",
            "Um app Android quer emparelhar com este dispositivo.",
            "Um app Android quer emparelhar com este dispositivo. Emparelhe somente se o dispositivo mostrar {code}.",
            "Emparelhar",
            "Cancelar",
        ),
        UiLanguage::Russian => words(
            "Создать пару с \u{ab}{device}\u{bb}?",
            "Приложение Android хочет создать пару с этим устройством.",
            "Приложение Android хочет создать пару с этим устройством. Создавайте пару, только если на устройстве показан код {code}.",
            "Создать пару",
            "Отмена",
        ),
        UiLanguage::Italian => words(
            "Associare \u{ab}{device}\u{bb}?",
            "Un\u{2019}app Android vuole associarsi a questo dispositivo.",
            "Un\u{2019}app Android vuole associarsi a questo dispositivo. Associa solo se il dispositivo mostra {code}.",
            "Associa",
            "Annulla",
        ),
        UiLanguage::Vietnamese => words(
            "Ghép nối với \u{201c}{device}\u{201d}?",
            "Một ứng dụng Android muốn ghép nối với thiết bị này.",
            "Một ứng dụng Android muốn ghép nối với thiết bị này. Chỉ ghép nối nếu thiết bị hiển thị {code}.",
            "Ghép nối",
            "Hủy",
        ),
        UiLanguage::Indonesian => words(
            "Sandingkan dengan \u{201c}{device}\u{201d}?",
            "Aplikasi Android ingin menyandingkan dengan perangkat ini.",
            "Aplikasi Android ingin menyandingkan dengan perangkat ini. Sandingkan hanya jika perangkat menampilkan {code}.",
            "Sandingkan",
            "Batal",
        ),
        UiLanguage::Turkish => words(
            "\u{201c}{device}\u{201d} ile eşleştirilsin mi?",
            "Bir Android uygulaması bu cihazla eşleşmek istiyor.",
            "Bir Android uygulaması bu cihazla eşleşmek istiyor. Yalnızca cihaz {code} gösteriyorsa eşleştirin.",
            "Eşleştir",
            "İptal",
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ui_text::fill;

    #[test]
    fn fr26_every_language_asks_about_the_device_and_shows_the_code() {
        for language in UiLanguage::ALL {
            let text = pairing_question_text(language);
            assert!(text.heading.contains("{device}"), "{language:?}");
            assert!(text.compare.contains("{code}"), "{language:?}");
            assert!(!text.consent.contains("{code}"), "{language:?}");
            assert!(
                !text.pair.is_empty() && !text.cancel.is_empty(),
                "{language:?}"
            );
            for line in [
                text.heading,
                text.consent,
                text.compare,
                text.pair,
                text.cancel,
            ] {
                assert!(
                    !line.contains(char::from_u32(0x2014).unwrap()),
                    "{language:?}: an em dash"
                );
            }
        }
    }

    #[test]
    fn fr26_the_english_question_names_the_device_and_the_code() {
        let text = pairing_question_text(UiLanguage::English);
        assert_eq!(
            fill(text.heading, &[("device", "Belt")]),
            "Pair with \u{201c}Belt\u{201d}?"
        );
        assert!(fill(text.compare, &[("code", "123456")]).ends_with("shows 123456."));
    }
}
