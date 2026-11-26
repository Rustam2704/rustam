//! The dictation language: the `language` setting of Claude Code mapped to a service code (`ist` of Claude Code), or,
//! when it is not set, the system's message locale.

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

/// The language of a dictation: Claude Code's `language` setting when it is set, otherwise the language of the
/// system's message locale (`ru_RU.UTF-8`, `uk_UA@euro`, `pt_BR`); `C`, `POSIX` and anything the service does not
/// take are `en`. The service takes one language per connection: its parameter has no list and no automatic value
/// (Claude Code sends one of `CODES` and falls back to `en`); speech in another language is still recognised.
pub fn dictation_language(setting: Option<&str>, locale: Option<&str>) -> &'static str {
    if let Some(setting) = setting.filter(|s| !s.trim().is_empty()) {
        return language_code(Some(setting));
    }
    let tag = locale.map(|l| l.split(['.', '@']).next().unwrap_or("").replace('_', "-"));
    match tag.as_deref().map(str::trim) {
        None | Some("") | Some("C") | Some("POSIX") => "en",
        Some(tag) => language_code(Some(tag)),
    }
}

/// The message locale as the C library chooses it: the first set of `LC_ALL`, `LC_MESSAGES`, `LANG`.
pub fn message_locale(var: impl Fn(&str) -> Option<String>) -> Option<String> {
    ["LC_ALL", "LC_MESSAGES", "LANG"].into_iter().find_map(|name| var(name).filter(|v| !v.is_empty()))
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

    #[test]
    fn the_setting_wins_and_without_it_the_locale_speaks() {
        use super::dictation_language as lang;
        let cases: &[(Option<&str>, Option<&str>, &str)] = &[
            (Some("German"), Some("ru_RU.UTF-8"), "de"),
            (Some("  "), Some("ru_RU.UTF-8"), "ru"),
            (None, Some("ru_RU.UTF-8"), "ru"),
            (None, Some("uk_UA@euro"), "uk"),
            (None, Some("pt_BR"), "pt"),
            (None, Some("en_US.UTF-8"), "en"),
            (None, Some("C"), "en"),
            (None, Some("POSIX"), "en"),
            (None, Some("C.UTF-8"), "en"),
            (None, Some("zh_CN.UTF-8"), "en"),
            (None, Some(""), "en"),
            (None, None, "en"),
        ];
        for (setting, locale, code) in cases {
            assert_eq!(lang(*setting, *locale), *code, "{setting:?} {locale:?}");
        }
    }

    #[test]
    fn the_locale_is_the_first_of_lc_all_lc_messages_lang() {
        let vars = |set: &'static [(&'static str, &'static str)]| {
            move |name: &str| set.iter().find(|(n, _)| *n == name).map(|(_, v)| v.to_string())
        };
        let of = super::message_locale;
        assert_eq!(of(vars(&[("LANG", "en_US.UTF-8"), ("LC_MESSAGES", "ru_RU.UTF-8")])).as_deref(), Some("ru_RU.UTF-8"));
        assert_eq!(of(vars(&[("LANG", "en_US.UTF-8"), ("LC_ALL", "uk_UA.UTF-8"), ("LC_MESSAGES", "ru_RU")])).as_deref(), Some("uk_UA.UTF-8"));
        assert_eq!(of(vars(&[("LANG", "ru_RU.UTF-8"), ("LC_ALL", "")])).as_deref(), Some("ru_RU.UTF-8"));
        assert_eq!(of(vars(&[])), None);
    }
}
