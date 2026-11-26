//! What the window takes from the old hub's `config.toml`: the font and the history of the terminal, the program a
//! session starts, the `claude` renderer. The config comes with every load of the store (`Loaded.config`); the window
//! keeps the last one here, and a terminal node made later takes the new look (a node that is open keeps its own).
//! The other keys of the config (roots, depth, exclude) are the store's own.
use rustam_data::store::projects::Config;
use rustam_proto::unit::MemoryLimits;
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
    /// The memory limits of the sessions (the section "Memory"): the machine's, with the owner's values over them.
    pub memory: MemoryLimits,
    /// The machine's own limits (what an empty field of "Memory" means).
    pub machine: MemoryLimits,
    /// What the owner set, in GB (`session_memory_gb`, `sessions_memory_gb`); zero is the machine's default.
    pub memory_gb: (f64, f64),
}
impl Default for Settings {
    fn default() -> Self { Self::from_config(&Config::default()) }
}

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;
/// The least an owner's limit may be, in GB.
pub const MIN_GB: f64 = 1.0;
/// The limits of the machine `machine` with the owner's values over them: `session_gb` replaces the limit of one
/// session, `all_gb` that of all sessions together (zero or less: the machine's own; at least `MIN_GB`). One session
/// never gets more than all of them; the wall of all sessions (`all_max`) is never below their limit; the swap caps
/// stay the machine's.
pub fn limits_over(machine: MemoryLimits, session_gb: f64, all_gb: f64) -> MemoryLimits {
    let bytes = |gb: f64| ((gb.max(MIN_GB) * GIB as f64) as u64) / MIB * MIB;
    let owner = |gb: f64| (gb.is_finite() && gb > 0.0).then(|| bytes(gb));
    let all_high = owner(all_gb).unwrap_or(machine.all_high);
    let session_high = owner(session_gb).unwrap_or(machine.session_high).min(all_high);
    MemoryLimits { session_high, all_high, all_max: all_high.max(machine.all_max), ..machine }
}
/// A limit in GB as the page shows it: one decimal, cut (not rounded), so the figure is never above the limit.
pub fn gb_text(bytes: u64) -> String { format!("{:.1}", (bytes as f64 / GIB as f64 * 10.0).floor() / 10.0) }
/// What a memory field says: nothing (empty: the default), a number of GB, or why it is not one.
pub fn parse_gb(text: &str) -> Result<Option<f64>, &'static str> {
    let text = text.trim();
    let number = text.strip_suffix("GB").or_else(|| text.strip_suffix("gb")).unwrap_or(text).trim().replace(',', ".");
    if number.is_empty() { return Ok(None); }
    match number.parse::<f64>() {
        Ok(gb) if gb.is_finite() && gb > 0.0 => Ok(Some(gb)),
        _ => Err("Not a number of GB: the last value stays."),
    }
}
impl Settings {
    /// `from_config`, over the limits of the machine `machine` (the tests give their own).
    pub fn from_config(config: &Config) -> Self { Self::from_config_on(config, MemoryLimits::from_meminfo()) }
    pub fn from_config_on(config: &Config, machine: MemoryLimits) -> Self {
        let (family, pt) = parse_font(&config.font);
        // zero or less: no history at all
        let scrollback = usize::try_from(config.scrollback_lines).unwrap_or(0);
        let claude_bin = if config.claude_bin.trim().is_empty() { "claude".to_string() } else { config.claude_bin.trim().to_string() };
        Self { look: Look { family, pt, scrollback }, claude_bin, fullscreen: config.claude_fullscreen, first_root: config.roots.first().cloned(), prompts: Prompts::from_config(config),
            machine, memory: limits_over(machine, config.session_memory_gb, config.sessions_memory_gb),
            memory_gb: (config.session_memory_gb.max(0.0), config.sessions_memory_gb.max(0.0)) }
    }
}

/// One field of the settings' section "Memory".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryField { Session, All }
impl MemoryField {
    pub const ALL: [MemoryField; 2] = [MemoryField::Session, MemoryField::All];
    pub fn title(self) -> &'static str { match self { MemoryField::Session => "Memory per session, GB", MemoryField::All => "Memory for all sessions, GB" } }
    /// What the field means and its default on this machine; an empty field is the default.
    pub fn note(self, machine: &MemoryLimits) -> String {
        match self {
            MemoryField::Session => format!("A session over it is slowed down, not killed. Default: half of the RAM ({} GB)", gb_text(machine.session_high)),
            MemoryField::All => format!("All rustam sessions together. Default: 80% of the RAM ({} GB)", gb_text(machine.all_high)),
        }
    }
    /// What the field shows for the limit in force.
    pub fn shown(self, memory: &MemoryLimits) -> String { gb_text(match self { MemoryField::Session => memory.session_high, MemoryField::All => memory.all_high }) }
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

    /// A machine of 32 GiB of RAM and 8 GiB of swap.
    fn machine() -> MemoryLimits { MemoryLimits::for_machine(32 * GIB, 8 * GIB) }

    #[test]
    fn no_memory_keys_give_the_machines_limits_and_the_owners_values_replace_them() {
        let m = machine();
        let s = Settings::from_config_on(&Config::default(), m);
        assert_eq!((s.memory, s.memory_gb), (m, (0.0, 0.0)));
        let s = Settings::from_config_on(&Config { session_memory_gb: 6.0, sessions_memory_gb: 20.0, ..Config::default() }, m);
        assert_eq!((s.memory.session_high, s.memory.all_high), (6 * GIB, 20 * GIB));
        assert_eq!((s.memory.session_swap, s.memory.all_swap), (m.session_swap, m.all_swap), "the swap caps stay the machine's");
        assert_eq!(s.memory.all_max, m.all_max, "the wall stays where it was while it is above the limit");
        // zero or less is the default, one key alone leaves the other as it is
        for gb in [0.0, -3.0, f64::NAN] {
            assert_eq!(Settings::from_config_on(&Config { session_memory_gb: gb, sessions_memory_gb: gb, ..Config::default() }, m).memory, m, "{gb}");
        }
        let only_all = limits_over(m, 0.0, 10.0);
        assert_eq!((only_all.session_high, only_all.all_high), (10 * GIB, 10 * GIB), "the default of one session is clamped to all of them");
    }

    #[test]
    fn a_session_never_gets_more_than_all_sessions_and_nothing_is_under_one_gb() {
        let m = machine();
        let l = limits_over(m, 30.0, 12.0);
        assert_eq!((l.session_high, l.all_high), (12 * GIB, 12 * GIB));
        let l = limits_over(m, 0.2, 0.5);
        assert_eq!((l.session_high, l.all_high), (GIB, GIB), "the minimum is 1 GB");
        let l = limits_over(m, 1.0, 30.0);
        assert_eq!((l.all_high, l.all_max), (30 * GIB, 30 * GIB), "the wall is never below the limit it guards");
        let unknown = MemoryLimits { session_high: u64::MAX, session_swap: u64::MAX, all_high: u64::MAX, all_max: u64::MAX, all_swap: u64::MAX };
        assert_eq!(limits_over(unknown, 4.0, 0.0).session_high, 4 * GIB, "a machine of unknown memory still takes the owner's value");
    }

    #[test]
    fn the_memory_fields_read_gb_in_the_ways_an_owner_writes_them() {
        assert_eq!(parse_gb("12"), Ok(Some(12.0)));
        assert_eq!(parse_gb(" 7,5 GB "), Ok(Some(7.5)));
        assert_eq!(parse_gb("3.25gb"), Ok(Some(3.25)));
        assert_eq!(parse_gb("  "), Ok(None));
        for bad in ["abc", "0", "-2", "1e999", "nan", "12 MB"] { assert!(parse_gb(bad).is_err(), "{bad}"); }
    }

    #[test]
    fn the_notes_of_the_memory_fields_name_the_machines_default() {
        let m = machine();
        assert_eq!(MemoryField::Session.note(&m), "A session over it is slowed down, not killed. Default: half of the RAM (16.0 GB)");
        assert_eq!(MemoryField::All.note(&m), "All rustam sessions together. Default: 80% of the RAM (25.5 GB)", "25.599 GB is shown cut, not rounded up");
        assert_eq!((MemoryField::Session.title(), MemoryField::All.title()), ("Memory per session, GB", "Memory for all sessions, GB"));
        assert_eq!(MemoryField::Session.shown(&limits_over(m, 6.0, 0.0)), "6.0");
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
