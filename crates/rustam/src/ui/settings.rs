//! What the window takes from the old hub's `config.toml`: the font and the history of the terminal, the program a
//! session starts, the `claude` renderer. The config comes with every load of the store (`Loaded.config`); the window
//! keeps the last one here, and a terminal node made later takes the new look (a node that is open keeps its own).
//! The other keys of the config (roots, depth, exclude) are the store's own.
use rustam_data::store::projects::Config;
use crate::term::{Look, palette::parse_font};

#[derive(Clone, Debug, PartialEq)]
pub struct Settings {
    pub look: Look,
    /// The program of a new session (`claude_bin`).
    pub claude_bin: String,
    /// `claude_fullscreen`: Claude Code's own full-screen renderer.
    pub fullscreen: bool,
    /// The first of `roots`: where a new project is made by default (`None`: the home folder).
    pub first_root: Option<std::path::PathBuf>,
    /// The texts the window itself gives a session (`prompt_summary`, `prompt_continue`): every place of use takes them
    /// from here.
    pub prompts: Prompts,
}
impl Default for Settings {
    fn default() -> Self { Self::from_config(&Config::default()) }
}
impl Settings {
    pub fn from_config(config: &Config) -> Self {
        let (family, pt) = parse_font(&config.font);
        // zero or less: no history at all
        let scrollback = usize::try_from(config.scrollback_lines).unwrap_or(0);
        let claude_bin = if config.claude_bin.trim().is_empty() { "claude".to_string() } else { config.claude_bin.trim().to_string() };
        Self { look: Look { family, pt, scrollback }, claude_bin, fullscreen: config.claude_fullscreen, first_root: config.roots.first().cloned(), prompts: Prompts::from_config(config) }
    }
}

/// One prompt of the settings' section "Prompts".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt { Summary, Continue }
impl Prompt {
    pub const ALL: [Prompt; 2] = [Prompt::Summary, Prompt::Continue];
    pub fn title(self) -> &'static str { match self { Prompt::Summary => "Generate summary", Prompt::Continue => "Continue in new session" } }
    /// What the field's labels stand for, said under it.
    pub fn note(self) -> &'static str {
        match self {
            Prompt::Summary => "Asked of claude -p in the project's folder. An empty field is the default.",
            Prompt::Continue => "Put into the new session's input box. {name}: the conversation's name, {id}: its id, {transcript}: its transcript file. An empty field is the default.",
        }
    }
    pub fn default_text(self) -> &'static str { match self { Prompt::Summary => rustam_data::store::summary::PROMPT, Prompt::Continue => rustam_data::store::projects::CONTINUE_PROMPT } }
}
/// The prompts as config.toml gives them; an empty one (or only spaces) is the default.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Prompts { pub summary: String, pub continue_new: String }
impl Default for Prompts {
    fn default() -> Self { Self::from_config(&Config::default()) }
}
impl Prompts {
    pub fn from_config(config: &Config) -> Self {
        let or_default = |text: &str, prompt: Prompt| if text.trim().is_empty() { prompt.default_text().to_owned() } else { text.to_owned() };
        Self { summary: or_default(&config.prompt_summary, Prompt::Summary), continue_new: or_default(&config.prompt_continue, Prompt::Continue) }
    }
    pub fn get(&self, prompt: Prompt) -> &str { match prompt { Prompt::Summary => &self.summary, Prompt::Continue => &self.continue_new } }
    /// The text of "Continue in new session…": the template with its labels filled in one pass (a name that holds
    /// "{id}" stays as it is).
    pub fn continue_text(&self, name: &str, id: &str, transcript: &std::path::Path) -> String {
        let transcript = transcript.display().to_string();
        let values = [("{name}", name), ("{id}", id), ("{transcript}", transcript.as_str())];
        let (mut out, mut rest) = (String::new(), self.continue_new.as_str());
        'next: while let Some(c) = rest.chars().next() {
            for (label, value) in values {
                if let Some(after) = rest.strip_prefix(label) { out.push_str(value); rest = after; continue 'next; }
            }
            out.push(c);
            rest = &rest[c.len_utf8()..];
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_built_in_config_gives_what_the_window_had_as_constants() {
        let s = Settings::default();
        assert_eq!((s.look.family.as_str(), s.look.pt, s.look.scrollback), ("monospace", 11.0, 10_000));
        assert_eq!((s.claude_bin.as_str(), s.fullscreen), ("claude", false));
        assert_eq!(s.look, Look::default());
    }

    #[test]
    fn every_setting_comes_from_its_key() {
        let config = Config { font: "Iosevka Term 14".into(), scrollback_lines: 250, claude_bin: "/opt/claude/bin/claude".into(), claude_fullscreen: true, ..Config::default() };
        let s = Settings::from_config(&config);
        assert_eq!((s.look.family.as_str(), s.look.pt, s.look.scrollback), ("Iosevka Term", 14.0, 250));
        assert_eq!((s.claude_bin.as_str(), s.fullscreen), ("/opt/claude/bin/claude", true));
    }

    #[test]
    fn no_history_for_zero_or_less_and_a_broken_font_is_the_default() {
        for lines in [0, -1, i64::MIN] {
            assert_eq!(Settings::from_config(&Config { scrollback_lines: lines, ..Config::default() }).look.scrollback, 0);
        }
        let s = Settings::from_config(&Config { font: "no size here".into(), claude_bin: "  ".into(), ..Config::default() });
        assert_eq!((s.look.family.as_str(), s.look.pt, s.claude_bin.as_str()), ("monospace", 11.0, "claude"));
    }

    #[test]
    fn the_prompts_come_from_their_keys_an_empty_one_is_the_default_and_labels_are_filled_once() {
        let default = Prompts::default();
        assert_eq!(default.continue_text("Mine", "abc-1", std::path::Path::new("/c/p/abc-1.jsonl")),
            "Continue from session \"Mine\" (id abc-1, transcript /c/p/abc-1.jsonl). Read its last messages before acting. Task: ", "the original's text");
        assert_eq!(default.get(Prompt::Summary), rustam_data::store::summary::PROMPT);
        let p = Prompts::from_config(&Config { prompt_summary: "Short.".into(), prompt_continue: "{id} / {name} / {transcript} {other}".into(), ..Config::default() });
        assert_eq!(p.summary, "Short.");
        assert_eq!(p.continue_text("has {id}", "x1", std::path::Path::new("/t.jsonl")), "x1 / has {id} / /t.jsonl {other}");
        assert_eq!(Prompts::from_config(&Config { prompt_summary: " \n".into(), prompt_continue: String::new(), ..Config::default() }), default);
    }
}
