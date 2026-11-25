//! The dictation language: the `language` setting of Claude Code mapped to a service code (`ist` of Claude Code).

/// Language names (English and native) to codes.
const NAMES: &[(&str, &str)] = &[
    ("english", "en"),
    ("spanish", "es"),
    ("español", "es"),
    ("espanol", "es"),
    ("french", "fr"),
    ("français", "fr"),
    ("francais", "fr"),
    ("japanese", "ja"),
    ("日本語", "ja"),
    ("german", "de"),
    ("deutsch", "de"),
    ("portuguese", "pt"),
    ("português", "pt"),
    ("portugues", "pt"),
    ("italian", "it"),
    ("italiano", "it"),
    ("korean", "ko"),
    ("한국어", "ko"),
    ("hindi", "hi"),
    ("हिन्दी", "hi"),
    ("हिंदी", "hi"),
    ("indonesian", "id"),
    ("bahasa indonesia", "id"),
    ("bahasa", "id"),
    ("russian", "ru"),
    ("русский", "ru"),
    ("polish", "pl"),
    ("polski", "pl"),
    ("turkish", "tr"),
    ("türkçe", "tr"),
    ("turkce", "tr"),
    ("dutch", "nl"),
    ("nederlands", "nl"),
    ("ukrainian", "uk"),
    ("українська", "uk"),
    ("greek", "el"),
    ("ελληνικά", "el"),
    ("czech", "cs"),
    ("čeština", "cs"),
    ("cestina", "cs"),
    ("danish", "da"),
    ("dansk", "da"),
    ("swedish", "sv"),
    ("svenska", "sv"),
    ("norwegian", "no"),
    ("norsk", "no"),
];

/// The codes the service accepts.
const CODES: &[&str] = &[
    "en", "es", "fr", "ja", "de", "pt", "it", "ko", "hi", "id", "ru", "pl", "tr", "nl", "uk", "el", "cs", "da", "sv",
    "no",
];

/// Maps a language setting (a code, a name, or a locale like `pt-BR`) to a service code; anything else is `en`.
pub fn language_code(setting: Option<&str>) -> &'static str {
    let Some(setting) = setting else { return "en" };
    let n = setting.to_lowercase();
    let n = n.trim();
    if n.is_empty() {
        return "en";
    }
    if let Some(code) = CODES.iter().find(|c| **c == n) {
        return code;
    }
    if let Some((_, code)) = NAMES.iter().find(|(name, _)| *name == n) {
        return code;
    }
    let head = n.split('-').next().unwrap_or("");
    CODES.iter().find(|c| **c == head).copied().unwrap_or("en")
}

#[cfg(test)]
mod tests {
    use super::language_code;

    #[test]
    fn table() {
        let cases: &[(Option<&str>, &str)] = &[
            (None, "en"),
            (Some(""), "en"),
            (Some("   "), "en"),
            (Some("ru"), "ru"),
            (Some(" RU "), "ru"),
            (Some("Russian"), "ru"),
            (Some("русский"), "ru"),
            (Some("Українська"), "uk"),
            (Some("ESPAÑOL"), "es"),
            (Some("日本語"), "ja"),
            (Some("bahasa indonesia"), "id"),
            (Some("pt-BR"), "pt"),
            (Some("en-US"), "en"),
            (Some("zh-CN"), "en"),
            (Some("klingon"), "en"),
        ];
        for (setting, code) in cases {
            assert_eq!(language_code(*setting), *code, "{setting:?}");
        }
    }
}
