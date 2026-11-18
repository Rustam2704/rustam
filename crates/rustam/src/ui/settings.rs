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
        Self { look: Look { family, pt, scrollback }, claude_bin, fullscreen: config.claude_fullscreen, first_root: config.roots.first().cloned() }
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
}
