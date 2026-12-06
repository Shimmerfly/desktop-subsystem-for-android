//! DSA's Group Policy templates (`installer/policy`): every string and presentation the ADMX
//! names exists in the ADML of every language DSA's interface is shown in, and every value the
//! ADMX writes is one the service reads.

use std::path::PathBuf;

use dsa_host_core::org_policy::names;
use dsa_host_core::ui_language::UiLanguage;

/// The ADML folder of each interface language, as Windows names its cultures.
fn culture(language: UiLanguage) -> &'static str {
    match language {
        UiLanguage::English => "en-US",
        UiLanguage::Korean => "ko-KR",
        UiLanguage::Japanese => "ja-JP",
        UiLanguage::ChineseSimplified => "zh-CN",
        UiLanguage::ChineseTraditional => "zh-TW",
        UiLanguage::Spanish => "es-ES",
        UiLanguage::French => "fr-FR",
        UiLanguage::German => "de-DE",
        UiLanguage::PortugueseBrazil => "pt-BR",
        UiLanguage::Russian => "ru-RU",
        UiLanguage::Italian => "it-IT",
        UiLanguage::Vietnamese => "vi-VN",
        UiLanguage::Indonesian => "id-ID",
        UiLanguage::Turkish => "tr-TR",
    }
}

fn templates() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("installer/policy")
}

/// Every `$(kind.id)` reference in `text`.
fn references<'a>(text: &'a str, kind: &str) -> Vec<&'a str> {
    let open = format!("$({kind}.");
    let mut found = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find(&open) {
        let after = &rest[at + open.len()..];
        let end = after.find(')').expect("a reference ends with )");
        found.push(&after[..end]);
        rest = &after[end..];
    }
    found
}

/// The text of the element `<tag id="id">` in `adml`, if there is one.
fn element<'a>(adml: &'a str, tag: &str, id: &str) -> Option<&'a str> {
    let open = format!("<{tag} id=\"{id}\"");
    let at = adml.find(&open)?;
    let after = &adml[at + open.len()..];
    let start = after.find('>')? + 1;
    let end = after.find(&format!("</{tag}>"))?;
    Some(&after[start..end])
}

#[test]
fn fr45_policy_template_strings_exist_in_every_language() {
    let admx = std::fs::read_to_string(templates().join("dsa.admx")).unwrap();
    let strings = references(&admx, "string");
    let presentations = references(&admx, "presentation");
    assert!(strings.len() > 20, "{strings:?}");
    assert_eq!(presentations.len(), 3, "{presentations:?}");
    for language in UiLanguage::ALL {
        let path = templates().join(culture(language)).join("dsa.adml");
        let adml = std::fs::read_to_string(&path)
            .unwrap_or_else(|e| panic!("{} cannot be read: {e}", path.display()));
        for id in &strings {
            let text = element(&adml, "string", id)
                .unwrap_or_else(|| panic!("{} has no string {id}", path.display()));
            assert!(
                !text.trim().is_empty(),
                "{} leaves {id} empty",
                path.display()
            );
        }
        for id in &presentations {
            assert!(
                element(&adml, "presentation", id).is_some(),
                "{} has no presentation {id}",
                path.display()
            );
        }
        assert!(
            !adml.contains(char::from_u32(0x2014).unwrap()),
            "{} has an em dash",
            path.display()
        );
    }
    // The values the templates write are the ones the service reads.
    for name in names::ALL {
        if name == names::INSTALL_ALLOWLIST {
            assert!(admx.contains(r"Desktop Subsystem for Android\InstallAllowlist"));
        } else {
            assert!(
                admx.contains(&format!("valueName=\"{name}\"")),
                "the templates write no {name}"
            );
        }
    }
    assert!(admx.contains(dsa_host_windows::org_policy::POLICY_KEY));
}
