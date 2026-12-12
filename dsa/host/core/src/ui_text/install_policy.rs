//! The words of the install policy every host shows: the notification of an install the
//! policy refused, and the administrator prompt that loosening the policy asks.

use crate::ui_language::UiLanguage;

/// The install policy's words in one language.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InstallPolicyWords {
    /// The notification's title when the organization's policy refused an install. The app's
    /// name is the notification's text.
    pub blocked: &'static str,
    /// The administrator prompt's sentence when a user loosens the install policy: a freer
    /// mode, or a certificate added to the allowlist. `{what}` is what changes.
    pub loosen: &'static str,
    /// What loosening asks for, on a line of its own.
    pub loosen_command: &'static str,
}

/// The install policy's words in `language`.
pub fn words(language: UiLanguage) -> InstallPolicyWords {
    let [blocked, loosen, loosen_command] = match language {
        UiLanguage::English => [
            "Organization policy blocked an installation",
            "Desktop Subsystem for Android wants to allow more app installs on this computer: \
             {what}.",
            "loosen the app install policy",
        ],
        UiLanguage::Korean => [
            "조직 정책으로 설치가 막혔습니다",
            "Desktop Subsystem for Android에서 이 컴퓨터의 앱 설치 제한을 풀려고 합니다: \
             {what}.",
            "앱 설치 제한 풀기",
        ],
        UiLanguage::Japanese => [
            "組織のポリシーによりインストールがブロックされました",
            "Desktop Subsystem for Android が、このコンピューターのアプリのインストール制限を\
             緩めようとしています: {what}。",
            "アプリのインストール制限を緩める",
        ],
        UiLanguage::ChineseSimplified => [
            "组织策略阻止了安装",
            "Desktop Subsystem for Android 想要放宽此电脑的应用安装限制：{what}。",
            "放宽应用安装限制",
        ],
        UiLanguage::ChineseTraditional => [
            "組織原則封鎖了安裝",
            "Desktop Subsystem for Android 想要放寬這部電腦的應用程式安裝限制：{what}。",
            "放寬應用程式安裝限制",
        ],
        UiLanguage::Spanish => [
            "La directiva de la organización bloqueó una instalación",
            "Desktop Subsystem for Android quiere permitir más instalaciones de aplicaciones en \
             este equipo: {what}.",
            "relajar la directiva de instalación de aplicaciones",
        ],
        UiLanguage::French => [
            "La stratégie de l'organisation a bloqué une installation",
            "Desktop Subsystem for Android souhaite autoriser davantage d'installations \
             d'applications sur cet ordinateur\u{a0}: {what}.",
            "assouplir la stratégie d'installation des applications",
        ],
        UiLanguage::German => [
            "Die Richtlinie der Organisation hat eine Installation blockiert",
            "Desktop Subsystem for Android möchte auf diesem Computer mehr App-Installationen \
             erlauben: {what}.",
            "die Richtlinie für App-Installationen lockern",
        ],
        UiLanguage::PortugueseBrazil => [
            "A política da organização bloqueou uma instalação",
            "Desktop Subsystem for Android quer permitir mais instalações de apps neste \
             computador: {what}.",
            "flexibilizar a política de instalação de apps",
        ],
        UiLanguage::Russian => [
            "Политика организации заблокировала установку",
            "Desktop Subsystem for Android хочет разрешить больше установок приложений на этом \
             компьютере: {what}.",
            "ослабить политику установки приложений",
        ],
        UiLanguage::Italian => [
            "Il criterio dell'organizzazione ha bloccato un'installazione",
            "Desktop Subsystem for Android vuole consentire più installazioni di app su questo \
             computer: {what}.",
            "allentare il criterio di installazione delle app",
        ],
        UiLanguage::Vietnamese => [
            "Chính sách của tổ chức đã chặn một lượt cài đặt",
            "Desktop Subsystem for Android muốn cho phép cài đặt thêm ứng dụng trên máy tính \
             này: {what}.",
            "nới lỏng chính sách cài đặt ứng dụng",
        ],
        UiLanguage::Indonesian => [
            "Kebijakan organisasi memblokir sebuah penginstalan",
            "Desktop Subsystem for Android ingin mengizinkan lebih banyak penginstalan aplikasi \
             di komputer ini: {what}.",
            "melonggarkan kebijakan penginstalan aplikasi",
        ],
        UiLanguage::Turkish => [
            "Kuruluş ilkesi bir yüklemeyi engelledi",
            "Desktop Subsystem for Android bu bilgisayarda daha fazla uygulama yüklenmesine \
             izin vermek istiyor: {what}.",
            "uygulama yükleme ilkesini gevşetme",
        ],
    };
    InstallPolicyWords {
        blocked,
        loosen,
        loosen_command,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fr45_the_blocked_notification_and_the_prompt_exist_in_every_language() {
        assert_eq!(
            words(UiLanguage::Korean).blocked,
            "조직 정책으로 설치가 막혔습니다"
        );
        for language in UiLanguage::ALL {
            let words = words(language);
            for text in [words.blocked, words.loosen, words.loosen_command] {
                assert!(!text.trim().is_empty(), "{language:?}");
                assert!(
                    !text.contains(char::from_u32(0x2014).unwrap()),
                    "{language:?} has an em dash"
                );
            }
            assert!(words.loosen.contains("{what}"), "{language:?}");
            if language != UiLanguage::English {
                assert_ne!(words.blocked, super::words(UiLanguage::English).blocked);
            }
        }
    }
}
