//! The keys in a hint (a status line, a tooltip): one reading of the text for every hint of the window, so a key stands
//! apart from the words around it (the owner's word of 6.12: the keys light and bold, and what a key does after « = » in a
//! soft yellow, not in one grey sentence). The text stays one translated string (`crate::i18n`); this only tells its
//! pieces apart: a key ("Ctrl+Enter", "Esc"), a key with what it does ("Ctrl+Enter: Send" or, at the start of a part of a
//! list of keys, "Ctrl+Enter send" → "Ctrl+Enter = send", up to the next " · " or the end), and the words between.
use rustam_tree::{Color, Span};

/// A key's name alone that reads as a key without a modifier before it.
const BARE: [&str; 3] = ["Enter", "Esc", "Space"];
const MODIFIERS: [&str; 4] = ["Ctrl", "Shift", "Alt", "Super"];
const NAMED: [&str; 18] = ["Enter", "Esc", "Tab", "Space", "Backspace", "Delete", "Insert", "Home", "End", "PgUp", "PgDn", "PageUp", "PageDown", "Up", "Down", "Left", "Right", "Menu"];
/// The mark between a key and what it does, and between two such pairs.
const BETWEEN: &str = " · ";

/// Whether `word` is a key: modifiers joined by "+" and a key (`NAMED`, F1–F12, or one letter or digit after a modifier),
/// or a key of `BARE` alone.
fn is_key(word: &str) -> bool {
    let parts: Vec<&str> = word.split('+').collect();
    let Some((last, mods)) = parts.split_last() else { return false };
    if !mods.iter().all(|m| MODIFIERS.contains(m)) { return false; }
    let function = last.strip_prefix('F').and_then(|n| n.parse::<u8>().ok()).is_some_and(|n| (1..=12).contains(&n));
    if mods.is_empty() { return BARE.contains(last) || function; }
    NAMED.contains(last) || function || (last.chars().count() == 1 && last.chars().all(|c| c.is_ascii_alphanumeric()))
}

/// The spans of the hint `text` of `size`: the words in `color`, each key light and bold, and a key's action (after
/// "KEY: ") in the hint's yellow behind " = ".
pub fn spans(text: &str, color: Color, size: f32) -> Vec<Span> {
    let key_color = rustam_style::Role::Text.color();
    let action_color = rustam_style::Role::HintAction.color();
    let mut out: Vec<Span> = Vec::new();
    let mut words = String::new();
    let flush = |words: &mut String, out: &mut Vec<Span>| if !words.is_empty() { out.push(Span::plain(std::mem::take(words), color, size)); };
    let mut rest = text;
    while let Some(c) = rest.chars().next() {
        let run = rest.find(|c: char| !(c.is_ascii_alphanumeric() || c == '+')).unwrap_or(rest.len());
        if run == 0 { words.push(c); rest = &rest[c.len_utf8()..]; continue; }
        let word = &rest[..run];
        // A key starts a word: "xCtrl+A" is not one.
        if !is_key(word) || words.chars().last().is_some_and(char::is_alphanumeric) { words.push_str(word); rest = &rest[run..]; continue; }
        // A key that starts the text or a part of a list ("… · Ctrl+Enter send") is followed by what it does.
        let leads = words.is_empty() || words.ends_with(BETWEEN);
        flush(&mut words, &mut out);
        out.push(Span { weight: 700, ..Span::plain(word, key_color, size) });
        rest = &rest[run..];
        if let Some(after) = rest.strip_prefix(": ").or_else(|| rest.strip_prefix(' ').filter(|_| leads)) {
            let end = after.find(BETWEEN).unwrap_or(after.len());
            out.push(Span::plain(" = ", color, size));
            out.push(Span::plain(&after[..end], action_color, size));
            rest = &after[end..];
        }
    }
    flush(&mut words, &mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn pieces(text: &str) -> Vec<(String, &'static str)> {
        let grey = Color { r: 1, g: 2, b: 3, a: 255 };
        spans(text, grey, 12.0).into_iter().map(|s| (s.text, if s.weight == 700 { "key" } else if s.color == grey { "words" } else { "action" })).collect()
    }
    #[test]
    fn a_key_with_its_action_reads_key_equals_action_and_the_pairs_keep_their_dot() {
        let p = pieces("Ctrl+Enter: Send to «a» · Ctrl+Shift+Enter: Insert · Esc: hide");
        let want = [("Ctrl+Enter", "key"), (" = ", "words"), ("Send to «a»", "action"), (" · ", "words"), ("Ctrl+Shift+Enter", "key"), (" = ", "words"), ("Insert", "action"), (" · ", "words"), ("Esc", "key"), (" = ", "words"), ("hide", "action")];
        assert_eq!(p, want.map(|(t, k)| (t.to_string(), k)));
    }
    #[test]
    fn a_list_of_keys_without_colons_reads_the_same_and_a_key_inside_words_keeps_them() {
        let p = pieces("Ctrl+Enter send · Ctrl+Shift+Enter insert · hold Space to dictate");
        let want = [("Ctrl+Enter", "key"), (" = ", "words"), ("send", "action"), (" · ", "words"), ("Ctrl+Shift+Enter", "key"), (" = ", "words"), ("insert", "action"), (" · hold ", "words"), ("Space", "key"), (" to dictate", "words")];
        assert_eq!(p, want.map(|(t, k)| (t.to_string(), k)));
    }
    #[test]
    fn keys_in_words_are_bold_and_names_that_are_not_keys_stay_words() {
        let p = pieces("Send pastes the draft and presses Enter; Insert only pastes it (Ctrl+Shift+Enter)");
        let keys: Vec<&str> = p.iter().filter(|(_, k)| *k == "key").map(|(t, _)| t.as_str()).collect();
        assert_eq!(keys, ["Enter", "Ctrl+Shift+Enter"], "a bare Insert or Delete is a button's name, not a key");
        assert_eq!(p.iter().map(|(t, _)| t.as_str()).collect::<String>(), "Send pastes the draft and presses Enter; Insert only pastes it (Ctrl+Shift+Enter)");
        assert!(pieces("Paste (Ctrl+V), F5 again").iter().any(|(t, k)| t == "F5" && *k == "key"));
        assert!(pieces("Entering Escape Ctrl+Nothing").iter().all(|(_, k)| *k == "words"));
    }
}
