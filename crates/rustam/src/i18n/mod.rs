//! The language of the window: English (the texts in the code), Russian, Ukrainian.
//!
//! Who owns what:
//! - which language is in force: the thread-local `LANG`, set by `set` from ONE place: where the window takes a new
//!   `Settings` (`Ui::config_taken` for a load of `config.toml`, `Ui::set_language` for the settings page's choice). The
//!   window is single-threaded; a thread that never calls `set` (a test, a worker) is English. Texts are translated on
//!   the window's thread only;
//! - the texts: one catalog per language, `ru.tsv` and `uk.tsv`, a line per text, `English<TAB>Translation`. A newline
//!   and a tab inside a text are written as the two characters `\n` and `\t`, a backslash as `\\`; a line that starts
//!   with `#` is a comment. The catalogs are parsed at first use. The English text is the key, so a text without a
//!   line shows in English, and the test at the end of this file fails for a literal without a line and for a line
//!   without a literal;
//! - the marks in the code: `tr("…")` (a text), `trf("… {0} …", &[&a])` (a template, positional, a translation may
//!   reorder the places) and `tr_key("…")` (a literal that is translated later, at its use: a constant, a table).
//!   What a name, a path, a number or a program's output is, is never passed through them.
use std::borrow::Cow;
use std::cell::Cell;
use std::collections::HashMap;
use std::fmt::Display;
use std::sync::OnceLock;

/// A language of the window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Lang { #[default] En, Ru, Uk }
impl Lang {
    pub const ALL: [Lang; 3] = [Lang::En, Lang::Ru, Lang::Uk];
    /// The value of `language` in `config.toml`.
    pub fn code(self) -> &'static str { match self { Lang::En => "en", Lang::Ru => "ru", Lang::Uk => "uk" } }
    pub fn from_code(code: &str) -> Option<Lang> { Self::ALL.into_iter().find(|lang| lang.code() == code.trim()) }
    /// The language's name in itself; never translated.
    pub fn native_name(self) -> &'static str { match self { Lang::En => "English", Lang::Ru => "Русский", Lang::Uk => "Українська" } }
}

thread_local! { static LANG: Cell<Lang> = const { Cell::new(Lang::En) }; }
/// The window's language is `lang` from now on.
pub fn set(lang: Lang) { LANG.with(|cell| cell.set(lang)); }
pub fn current() -> Lang { LANG.with(Cell::get) }

type Catalog = HashMap<String, String>;
/// The lines of a catalog's text as (English, translation); a line without a tab, a comment and an empty line are none.
fn lines(source: &str) -> Vec<(String, String)> {
    source.lines().filter(|line| !line.starts_with('#') && !line.trim().is_empty()).filter_map(|line| {
        let (en, tr) = line.split_once('\t')?;
        Some((unescape(en), unescape(tr)))
    }).collect()
}
/// `\n`, `\t` and `\\` of a catalog's text.
fn unescape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut chars = text.chars();
    while let Some(c) = chars.next() {
        if c != '\\' { out.push(c); continue; }
        match chars.next() { Some('n') => out.push('\n'), Some('t') => out.push('\t'), Some(other) => out.push(other), None => out.push('\\') }
    }
    out
}
fn catalog(lang: Lang) -> Option<&'static Catalog> {
    static RU: OnceLock<Catalog> = OnceLock::new();
    static UK: OnceLock<Catalog> = OnceLock::new();
    match lang {
        Lang::En => None,
        Lang::Ru => Some(RU.get_or_init(|| lines(include_str!("ru.tsv")).into_iter().collect())),
        Lang::Uk => Some(UK.get_or_init(|| lines(include_str!("uk.tsv")).into_iter().collect())),
    }
}

/// `en` in the language `lang`: its line of the catalog, or `en` itself (English, or a text without a line, or a line
/// left empty).
pub fn tr_in(lang: Lang, en: &'static str) -> Cow<'static, str> {
    match catalog(lang).and_then(|catalog| catalog.get(en)).filter(|text| !text.is_empty()) {
        Some(text) => Cow::Owned(text.clone()),
        None => Cow::Borrowed(en),
    }
}
/// `en` in the window's language.
pub fn tr(en: &'static str) -> Cow<'static, str> { tr_in(current(), en) }
/// `text` in the window's language when it is a text of the catalog, else `text` itself: for a text that traveled as a
/// `String` (an error a worker made from a `tr_key` constant) and is shown later on the window's thread.
pub fn tr_known(text: &str) -> Cow<'_, str> {
    match catalog(current()).and_then(|catalog| catalog.get(text)).filter(|t| !t.is_empty()) {
        Some(known) => Cow::Owned(known.clone()),
        None => Cow::Borrowed(text),
    }
}
/// The mark of a literal that is translated later, where it is used (`tr(NAME)`): the text itself, for the catalog test.
pub const fn tr_key(en: &'static str) -> &'static str { en }
/// The template `en` in the window's language with `{0}`, `{1}`… replaced by `args`.
pub fn trf(en: &'static str, args: &[&dyn Display]) -> String { trf_in(current(), en, args) }
pub fn trf_in(lang: Lang, en: &'static str, args: &[&dyn Display]) -> String { fill(&tr_in(lang, en), args) }
/// `template` with each `{N}` replaced by argument N, in one pass (an argument that holds `{1}` stays as it is); a place
/// without an argument stays as written.
fn fill(template: &str, args: &[&dyn Display]) -> String {
    let (mut out, mut rest) = (String::with_capacity(template.len() + 16), template);
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let place = after.find('}').and_then(|close| after[..close].parse::<usize>().ok().map(|n| (n, close)));
        match place.and_then(|(n, close)| args.get(n).map(|arg| (arg, close))) {
            Some((arg, close)) => { out.push_str(&arg.to_string()); rest = &after[close + 1..]; }
            None => { out.push('{'); rest = after; }
        }
    }
    out.push_str(rest);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{BTreeMap, BTreeSet};
    use std::path::Path;

    #[test]
    fn languages_have_codes_and_native_names() {
        assert_eq!(Lang::default(), Lang::En);
        for lang in Lang::ALL { assert_eq!(Lang::from_code(lang.code()), Some(lang)); }
        assert_eq!(Lang::from_code(""), None);
        assert_eq!(Lang::from_code("de"), None);
        assert_eq!(Lang::Uk.native_name(), "Українська");
    }
    #[test]
    fn a_text_is_translated_per_language_and_english_is_the_fallback() {
        assert_eq!(tr_in(Lang::En, "Settings"), "Settings");
        assert_eq!(tr_in(Lang::Ru, "Settings"), "Настройки");
        assert_eq!(tr_in(Lang::Uk, "Settings"), "Налаштування");
        assert_eq!(tr_in(Lang::Ru, "No such text anywhere"), "No such text anywhere");
        // the thread of a test is English until it says otherwise
        assert_eq!(tr("Settings"), "Settings");
        set(Lang::Uk);
        assert_eq!(tr("Settings"), "Налаштування");
        set(Lang::En);
        assert_eq!(current(), Lang::En);
    }
    #[test]
    fn a_template_fills_its_places_and_a_translation_may_reorder_them() {
        assert_eq!(fill("{0} of {1}", &[&3, &"ten"]), "3 of ten");
        assert_eq!(fill("{1} / {0}", &[&"a", &"b"]), "b / a");
        assert_eq!(fill("{0} {0}", &[&"x"]), "x x");
        // an argument that looks like a place is not filled again; a place without an argument stays
        assert_eq!(fill("{0} {1}", &[&"{1}", &"y"]), "{1} y");
        assert_eq!(fill("{2} {", &[&"a"]), "{2} {");
        assert_eq!(unescape("a\\nb\\tc\\\\d"), "a\nb\tc\\d");
        assert_eq!(trf_in(Lang::Ru, "Goes to «{0}» · Ctrl+Enter send · Ctrl+Shift+Enter insert", &[&"alpha"]), "Уйдёт в «alpha» · Ctrl+Enter — отправить · Ctrl+Shift+Enter — вставить");
        assert_eq!(trf_in(Lang::Uk, "Goes to «{0}» · Ctrl+Enter send · Ctrl+Shift+Enter insert", &[&"alpha"]), "Піде до «alpha» · Ctrl+Enter — надіслати · Ctrl+Shift+Enter — вставити");
        assert_eq!(trf_in(Lang::En, "Goes to «{0}» · Ctrl+Enter send · Ctrl+Shift+Enter insert", &[&"alpha"]), "Goes to «alpha» · Ctrl+Enter send · Ctrl+Shift+Enter insert");
    }

    /// The text of every literal in `source` that is an argument of `tr(`, `trf(` or `tr_key(` (a call, not a method or a
    /// longer name), as the program sees it.
    fn literals(source: &str) -> Vec<String> {
        let (bytes, mut found) = (source.as_bytes(), Vec::new());
        for name in ["tr_key(", "trf(", "tr("] {
            for (at, _) in source.match_indices(name) {
                let before = source[..at].chars().next_back();
                if before.is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '.') { continue; }
                let mut i = at + name.len();
                while bytes.get(i).is_some_and(u8::is_ascii_whitespace) { i += 1; }
                if bytes.get(i) != Some(&b'"') { continue; }
                let (mut text, mut chars) = (String::new(), source[i + 1..].chars().peekable());
                while let Some(c) = chars.next() {
                    match c {
                        '"' => { found.push(text); break; }
                        '\\' => match chars.next() {
                            Some('n') => text.push('\n'),
                            Some('t') => text.push('\t'),
                            Some('u') => {
                                let hex: String = chars.by_ref().skip(1).take_while(|c| *c != '}').collect();
                                text.extend(u32::from_str_radix(&hex, 16).ok().and_then(char::from_u32));
                            }
                            // a line continued: the new line and the indent after it are not part of the text
                            Some('\n') => while chars.peek().is_some_and(|c| c.is_whitespace()) { chars.next(); },
                            Some(other) => text.push(other),
                            None => break,
                        },
                        c => text.push(c),
                    }
                }
            }
        }
        found
    }
    fn walk(dir: &Path, out: &mut BTreeSet<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else { return };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() { if path.file_name().is_none_or(|n| n != "i18n") { walk(&path, out); } continue; }
            if path.extension().is_some_and(|e| e == "rs") { out.extend(literals(&std::fs::read_to_string(&path).unwrap_or_default())); }
        }
    }
    fn places(text: &str) -> BTreeSet<String> {
        text.match_indices('{').filter_map(|(at, _)| { let rest = &text[at + 1..]; let close = rest.find('}')?; rest[..close].parse::<usize>().ok().map(|n| n.to_string()) }).collect()
    }

    #[test]
    fn every_marked_text_has_a_line_in_each_catalog_and_every_line_has_a_text() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let mut marked = BTreeSet::new();
        walk(&root.join("src"), &mut marked);
        walk(&root.join("../rustam-tray/src"), &mut marked);
        assert!(!marked.is_empty(), "no marked text found: the walk looks in the wrong place");
        let mut problems = Vec::new();
        for (name, source) in [("ru.tsv", include_str!("ru.tsv")), ("uk.tsv", include_str!("uk.tsv"))] {
            let mut catalog = BTreeMap::new();
            for (en, translation) in lines(source) {
                if catalog.insert(en.clone(), translation).is_some() { problems.push(format!("{name}: twice: {en:?}")); }
            }
            for en in &marked {
                match catalog.get(en) {
                    None => problems.push(format!("{name}: no line for {en:?}")),
                    Some(t) if t.trim().is_empty() => problems.push(format!("{name}: empty line for {en:?}")),
                    Some(t) if places(t) != places(en) => problems.push(format!("{name}: the places differ in {en:?}")),
                    Some(_) => {}
                }
            }
            for en in catalog.keys().filter(|en| !marked.contains(*en)) { problems.push(format!("{name}: no text in the code for {en:?}")); }
        }
        assert!(problems.is_empty(), "{} problems:\n{}", problems.len(), problems.join("\n"));
    }
}
