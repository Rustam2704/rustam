//! What the window takes from the old hub's `config.toml`: the font and the history of the terminal, the program a
//! session starts, the `claude` renderer. The config comes with every load of the store (`Loaded.config`); the window
//! keeps the last one here, and a terminal node made later takes the new look (a node that is open keeps its own).
//! The other keys of the config (roots, depth, exclude) are the store's own.
use rustam_data::store::projects::Config;
use rustam_proto::unit::MemoryLimits;
use crate::i18n::{Lang, tr_key, trf};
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
    /// All the project roots of `config.toml`: where the terminal also looks for a relative name it opens.
    pub roots: Vec<std::path::PathBuf>,
    /// The template that opens a file at a line (`open_at_line`; blank is not set).
    pub open_at_line: Option<String>,
    /// The texts the window itself gives a session (`prompt_summary`, `prompt_continue`): every place of use takes them
    /// from here.
    pub prompts: Prompts,
    /// The memory budget of rustam (the section "Memory"): the machine's limits, with the owner's budget over them.
    pub memory: MemoryLimits,
    /// The machine's own limits (what an empty field of "Memory" means).
    pub machine: MemoryLimits,
    /// What the owner set, in GB (`sessions_memory_gb`); zero is the machine's default.
    pub memory_gb: f64,
    /// The language of the window (`language`); the window's texts are shown in it (`i18n`).
    pub language: Lang,
}
impl Default for Settings {
    fn default() -> Self { Self::from_config(&Config::default()) }
}

const GIB: u64 = 1 << 30;
const MIB: u64 = 1 << 20;
/// The least an owner's limit may be, in GB.
pub const MIN_GB: f64 = 1.0;
/// The limits of the machine `machine` with the owner's budget over them: `all_gb` replaces the budget of all heavy work
/// (zero or less: the machine's own; at least `MIN_GB`, at most the fence). The fence (`all_max`, 90% of the RAM) is
/// never lifted: it is the machine's, whatever the owner's budget is; a budget above it is taken as the fence. The swap
/// cap stays the machine's. (`session_high` is not used any more.)
pub fn limits_over(machine: MemoryLimits, all_gb: f64) -> MemoryLimits {
    let bytes = |gb: f64| ((gb.max(MIN_GB) * GIB as f64) as u64) / MIB * MIB;
    let all_high = if all_gb.is_finite() && all_gb > 0.0 { bytes(all_gb).min(machine.all_max) } else { machine.all_high };
    MemoryLimits { all_high, all_max: machine.all_max, ..machine }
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
        _ => Err(tr_key("Not a number of GB: the last value stays.")),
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
        Self { look: Look { family, pt, scrollback }, claude_bin, fullscreen: config.claude_fullscreen, first_root: config.roots.first().cloned(), roots: config.roots.clone(), open_at_line: Some(config.open_at_line.trim().to_string()).filter(|t| !t.is_empty()), prompts: Prompts::from_config(config),
            machine, memory: limits_over(machine, config.sessions_memory_gb), memory_gb: config.sessions_memory_gb.max(0.0), language: Lang::from_code(&config.language).unwrap_or_default() }
    }
}

/// The field of the settings' section "Memory": one budget for the heavy work of all sessions.
pub const MEMORY_TITLE: &str = tr_key("Memory for heavy work of all sessions, GB");
/// What the field means and its default on this machine; an empty field is the default.
pub fn memory_note(machine: &MemoryLimits) -> String {
    trf("Commands of Claude Code sessions and whole Codex/shell sessions share it. Over it the largest heavy commands are slowed down, not killed; small commands and agents are not. Default: 80% of the RAM ({0} GB). The fence at 90% of the RAM ({1} GB) stays, and the budget cannot be above it: there the kernel stops the largest heavy process. A value above the fence is taken as the fence.", &[&gb_text(machine.all_high), &gb_text(machine.all_max)])
}
/// Said under the field when what it holds is above the fence: what it will be taken as. `None` when it is not above.
pub fn over_fence(text: &str, machine: &MemoryLimits) -> Option<String> {
    let gb = parse_gb(text).ok().flatten()?;
    (gb * GIB as f64 > machine.all_max as f64).then(|| trf("Above the fence: it is taken as {0} GB.", &[&gb_text(machine.all_max)]))
}
/// What the field shows for the budget in force.
pub fn memory_shown(memory: &MemoryLimits) -> String { gb_text(memory.all_high) }
/// One prompt of the settings' section "Prompts".
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Prompt { Summary, Continue }
impl Prompt {
    pub const ALL: [Prompt; 2] = [Prompt::Summary, Prompt::Continue];
    pub fn title(self) -> &'static str { match self { Prompt::Summary => tr_key("Generate summary"), Prompt::Continue => tr_key("Continue in new session") } }
    /// What the field's labels stand for, said under it.
    pub fn note(self) -> &'static str {
        match self {
            Prompt::Summary => tr_key("Asked of claude -p in the project's folder. An empty field is the default."),
            Prompt::Continue => tr_key("Put into the new session's input box. {name}: the conversation's name, {id}: its id, {transcript}: its transcript file. An empty field is the default."),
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
    fn the_open_at_line_template_is_trimmed_and_a_blank_one_is_not_set() {
        let with = |text: &str| Settings::from_config(&Config { open_at_line: text.into(), ..Config::default() }).open_at_line;
        assert_eq!(with(" kate -l {line} {path} "), Some("kate -l {line} {path}".to_string()));
        assert_eq!((with(""), with("  \t")), (None, None));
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
        assert_eq!((s.memory, s.memory_gb), (m, 0.0));
        // `session_memory_gb` is not read any more
        let s = Settings::from_config_on(&Config { session_memory_gb: 6.0, sessions_memory_gb: 20.0, ..Config::default() }, m);
        assert_eq!((s.memory.session_high, s.memory.all_high), (m.session_high, 20 * GIB));
        assert_eq!((s.memory.session_swap, s.memory.all_swap), (m.session_swap, m.all_swap), "the swap caps stay the machine's");
        assert_eq!(s.memory.all_max, m.all_max, "the fence stays where it was while it is above the budget");
        // zero or less is the default
        for gb in [0.0, -3.0, f64::NAN] {
            assert_eq!(Settings::from_config_on(&Config { sessions_memory_gb: gb, ..Config::default() }, m).memory, m, "{gb}");
        }
    }

    #[test]
    fn the_fence_is_never_lifted_and_nothing_is_under_one_gb() {
        let m = machine();
        let l = limits_over(m, 0.5);
        assert_eq!(l.all_high, GIB, "the minimum is 1 GB");
        let l = limits_over(m, 30.0);
        assert_eq!((l.all_high, l.all_max), (m.all_max, m.all_max), "a budget above the fence is taken as the fence");
        let l = limits_over(m, 26.0);
        assert_eq!((l.all_high, l.all_max), (26 * GIB, m.all_max), "under the fence the budget is the owner's and the fence stays");
        assert_eq!(over_fence("30", &m), Some("Above the fence: it is taken as 28.7 GB.".into()));
        assert_eq!((over_fence("26", &m), over_fence("", &m), over_fence("lots", &m)), (None, None, None));
        let unknown = MemoryLimits { session_high: u64::MAX, session_swap: u64::MAX, all_high: u64::MAX, all_max: u64::MAX, all_swap: u64::MAX };
        assert_eq!(limits_over(unknown, 4.0).all_high, 4 * GIB, "a machine of unknown memory still takes the owner's value");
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
    fn the_note_of_the_memory_field_names_the_machines_default() {
        let m = machine();
        assert!(memory_note(&m).contains("Default: 80% of the RAM (25.5 GB)"), "25.599 GB is shown cut, not rounded up: {}", memory_note(&m));
        assert!(memory_note(&m).contains("the largest heavy commands are slowed down, not killed; small commands and agents are not"));
        assert!(memory_note(&m).contains("The fence at 90% of the RAM (28.7 GB) stays, and the budget cannot be above it: there the kernel stops the largest heavy process. A value above the fence is taken as the fence."), "{}", memory_note(&m));
        assert_eq!(MEMORY_TITLE, "Memory for heavy work of all sessions, GB");
        assert_eq!(memory_shown(&limits_over(m, 6.0)), "6.0");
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
