//! A session's memory in the window: what its unit holds against its limit (`rustam_client::memory::MemState`, told by
//! the client with `SessionEvent::Memory`), the mark on its row, the strip under its bar with the owner's acts (raise the
//! limit, pause or resume the program, list the processes by what they hold).
//!
//! Who owns what: the last reading of each session is `Memories` (in `ViewState`, so that `view` stays a function of its
//! inputs); the reading itself is the unit's (the client's watch); the raise on its way is `Memories::raising`, set when the
//! call goes out and cleared by `SessionEvent::HighSet`. Without the window's sessions (tests, `--sample`) the calls go
//! through `link.hooks` and the window answers them at once.
use std::collections::{HashMap, HashSet};
use rustam_client::memory::MemState;
use rustam_client::sessions::SessionEvent;
use rustam_proto::{Alive, Process};
use rustam_tree::{Align, AxisRule, Edges, Fills, Flex, Key, Kind, Node, SizeRule};
use super::Ui;
use super::text::rgba;
use super::view::dimmed;
use super::widgets::{TEXT, fill, fixed, text, text_button};
use crate::app::Cx;

const GB: f64 = (1u64 << 30) as f64;
/// A reading's size in tenths of a GB, as the window shows it.
fn tenths(bytes: u64) -> u64 { (bytes as f64 / GB * 10.0).round() as u64 }
/// `15.1`: bytes in GB with one decimal.
pub fn gb(bytes: u64) -> String { format!("{:.1}", tenths(bytes) as f64 / 10.0) }
/// What a raise sets: the limit and a half, rounded to half a GB.
pub fn raise_target(high: u64) -> u64 {
    let half = GB / 2.0;
    ((high as f64 * 1.5 / half).round() * half) as u64
}
/// `23` or `22.5`: a target in GB.
fn half_gb(bytes: u64) -> String {
    let halves = (bytes as f64 / GB * 2.0).round() as u64;
    if halves.is_multiple_of(2) { format!("{}", halves / 2) } else { format!("{}.5", halves / 2) }
}
/// What the window shows of a reading: two readings with the same face are the same picture.
fn face(s: &MemState) -> (u64, Option<u64>, u64, Option<u64>, u32, bool, u64, bool) {
    (tenths(s.current), s.high.map(tenths), tenths(s.swap), s.swap_max.map(tenths), if s.stall_pct < 1.0 { 0 } else { s.stall_pct.round() as u32 }, s.frozen, s.oom_kills, s.at_limit())
}

/// The last reading of each session and the raises on their way.
#[derive(Debug, Default)]
pub struct Memories { by: HashMap<String, MemState>, raising: HashSet<String> }
impl Memories {
    pub fn get(&self, id: &str) -> Option<&MemState> { self.by.get(id) }
    /// Keep the reading; true when what is shown of it changed.
    pub fn set(&mut self, id: &str, state: MemState) -> bool { self.by.insert(id.to_owned(), state).is_none_or(|old| face(&old) != face(&state)) }
    pub fn forget(&mut self, id: &str) { self.by.remove(id); self.raising.remove(id); }
    /// The raise of `id` went out (`true`) or was answered (`false`); true when that changed.
    pub fn raise(&mut self, id: &str, on: bool) -> bool { if on { self.raising.insert(id.to_owned()) } else { self.raising.remove(id) } }
    pub fn raising(&self, id: &str) -> bool { self.raising.contains(id) }
    /// The strip under the bar of the session `id`, when its reading asks for one. `lost`: this window is cut off from it.
    pub fn strip(&self, id: &str, lost: bool) -> Option<Node> { strip(id, self.by.get(id)?, self.raising(id), lost) }
}

/// The words of the strip; `None` when the reading calls for no strip.
pub fn words(s: &MemState) -> Option<String> {
    let kills = match s.oom_kills { 0 => String::new(), 1 => " · the kernel killed 1 process here".into(), n => format!(" · the kernel killed {n} processes here") };
    if s.frozen { return Some(format!("Paused: the program and all its processes are frozen · {} GB held{kills}", gb(s.current))); }
    if s.at_limit() {
        let mut line = format!("Memory limit reached: {} of {} GB", gb(s.current), gb(s.high?));
        if s.swap > 0 {
            match s.swap_max { Some(max) => line.push_str(&format!(" · swap {} of {} GB", gb(s.swap), gb(max))), None => line.push_str(&format!(" · swap {} GB", gb(s.swap))) }
        }
        if s.stall_pct >= 1.0 { line.push_str(&format!(" · slowed {}%", s.stall_pct.round())); }
        return Some(format!("{line}{kills} — the session is throttled, not killed"));
    }
    if s.oom_kills == 0 { return None; }
    Some(match s.high { Some(high) => format!("Memory: {} of {} GB{kills}", gb(s.current), gb(high)), None => format!("Memory: {} GB{kills}", gb(s.current)) })
}
/// The mark of the session's row: its words and whether it is the amber one; `None` when the row shows nothing.
pub fn row_words(s: &MemState) -> Option<(String, bool)> {
    if s.frozen { Some(("‖ paused".into(), false)) } else if s.at_limit() { Some((format!("▲ {} GB", gb(s.current)), true)) } else { None }
}
const AMBER: rustam_tree::Color = rustam_tree::Color { r: 240, g: 176, b: 64, a: 255 };
/// The row with its memory mark in place of its time.
pub fn with_row_mark(mut row: Node, s: Option<&MemState>) -> Node {
    let Some((words, amber)) = s.and_then(row_words) else { return row };
    let time = row.key.child_text("time");
    row.children.retain(|c| c.key != time);
    let mut mark = text(row.key.child_text("memory"), words, if amber { AMBER } else { rgba(150, 190, 220) }, 11.0, false);
    mark.size.w = AxisRule::new(SizeRule::Content);
    row.children.push(mark);
    row
}

/// One thing the strip does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do { Raise, Pause, Resume, Processes }
impl Do {
    const ALL: [Do; 4] = [Do::Raise, Do::Pause, Do::Resume, Do::Processes];
    fn name(self) -> &'static str { match self { Do::Raise => "memory-raise", Do::Pause => "memory-pause", Do::Resume => "memory-resume", Do::Processes => "memory-processes" } }
    pub fn key(self) -> Key { Key::from_text(self.name()) }
    fn from_key(key: Key) -> Option<Do> { Do::ALL.into_iter().find(|d| d.key() == key) }
}
/// The buttons the reading offers, each with whether it is dimmed (a raise on its way dims all; a cut-off window cannot
/// raise (the call is on the session's unit) or ask who is alive; pausing is the unit's cgroup, which needs no connection).
fn buttons(s: &MemState, raising: bool, lost: bool) -> Vec<(Do, String, bool)> {
    let raise = s.high.map(|high| format!("Raise to {} GB", half_gb(raise_target(high))));
    if s.frozen { return vec![(Do::Resume, "Resume".into(), raising)]; }
    if s.at_limit() {
        let mut out = Vec::new();
        if let Some(label) = raise { out.push((Do::Raise, label, raising || lost)); }
        out.push((Do::Pause, "Pause".into(), raising));
        out.push((Do::Processes, "Processes".into(), raising || lost));
        return out;
    }
    if s.oom_kills > 0 { return vec![(Do::Processes, "Processes".into(), raising || lost)]; }
    Vec::new()
}
/// Height of the strip: its words' line and its buttons' line with the padding.
const STRIP_H: f32 = 58.0;
fn strip(id: &str, s: &MemState, raising: bool, lost: bool) -> Option<Node> {
    let words = words(s)?;
    let _ = id;
    let mut strip = Node::new(Key::from_text("memory-strip"), Kind::Col);
    strip.size.w = fill(); strip.size.h = fixed(STRIP_H);
    strip.flex = Flex { gap: 4.0, ..Flex::default() };
    let warm = !s.frozen;
    strip.style.fill = Some(Fills { normal: if warm { rgba(42, 31, 12) } else { rgba(14, 32, 46) }, hover: None, pressed: None, disabled: None, selected: None });
    strip.style.padding = Edges { left: 10.0, top: 5.0, right: 10.0, bottom: 6.0 };
    // A narrow work area cuts the line with "…" (the text node has no wrapping); the whole sentence is its tooltip.
    let mut line = text(Key::from_text("memory-words"), words.clone(), if warm { AMBER } else { TEXT }, 12.0, true);
    line.size.h = fixed(18.0);
    line.behave.tooltip = Some(words);
    let mut row = Node::new(Key::from_text("memory-buttons"), Kind::Row);
    row.size.w = fill(); row.size.h = fixed(24.0);
    row.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
    row.children = buttons(s, raising, lost).into_iter().map(|(act, label, dim)| {
        let mut b = text_button(act.key(), &label);
        b.size.w = AxisRule::new(SizeRule::Content); b.size.h = fixed(22.0);
        b.style.padding.left = 10.0; b.style.padding.right = 10.0;
        if dim { dimmed(b) } else { b }
    }).collect();
    strip.children = vec![line, row];
    let mut clip = Node::new(Key::from_text("memory-strip-clip"), Kind::Clip);
    clip.size.w = fill(); clip.size.h = fixed(STRIP_H);
    clip.children.push(strip);
    Some(clip)
}
/// The work area's column with the strip right under its bar (over the list of who is alive).
pub fn with_strip(mut column: Node, strip: Option<Node>) -> Node {
    if let Some(strip) = strip && column.key == Key::from_text("work-column") && !column.children.is_empty() { column.children.insert(1, strip); }
    column
}

/// The sample's list of who is alive and what each holds (the window without sessions answers with it).
pub fn stand_alive() -> Alive {
    let p = |pid: u32, command: &str| Process { pid, comm: command.split(' ').next().unwrap_or_default().into(), command: command.into(), age: Some(600 + u64::from(pid % 100)), ..Default::default() };
    Alive { time: "12:00:01".into(), processes: vec![p(91001, "claude --resume"), p(91002, "node server.js"), p(91003, "python3 train.py")], agents: Default::default() }
}
pub fn stand_process_memory(pid: u32) -> Option<(u64, u64)> {
    let gib = |tenths: u64| tenths * (1u64 << 30) / 10;
    match pid { 91001 => Some((gib(11), 0)), 91002 => Some((gib(4), 0)), 91003 => Some((gib(32), gib(11))), _ => None }
}
/// ` · 3.2 GB` and ` · swap 1.1 GB` (when there is any) after a process's words.
pub fn process_suffix((rss, swap): (u64, u64)) -> String {
    format!(" · {} GB{}", gb(rss), if swap > 0 { format!(" · swap {} GB", gb(swap)) } else { String::new() })
}

/// The script's steps (`memory-state`, `memory-raise`, `memory-pause`, `memory-resume`, `memory-processes`).
#[derive(Clone, Debug)]
pub enum Step { State(MemState), Do(Do) }
/// `memory-state <current-gb> <high-gb> [swap-gb] [stall-pct] [paused] [kills=N]`: the reading the selected session tells
/// (its swap limit, when it holds swap, is 11.8 GB).
pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let words: Vec<&str> = part.split_whitespace().collect();
    let (first, rest) = words.split_first()?;
    let act = match *first {
        "memory-raise" => Do::Raise, "memory-pause" => Do::Pause, "memory-resume" => Do::Resume, "memory-processes" => Do::Processes,
        "memory-state" => return Some(parse_state(rest)),
        _ => return None,
    };
    Some(if rest.is_empty() { Ok(Step::Do(act)) } else { Err(format!("{first} takes no arguments")) })
}
fn parse_state(args: &[&str]) -> Result<Step, String> {
    let num = |s: &str| s.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0).ok_or_else(|| format!("invalid number: {s}"));
    let bytes = |gb: f64| (gb * GB) as u64;
    let [current, high, rest @ ..] = args else { return Err("memory-state requires <current-gb> <high-gb>".into()) };
    let mut state = MemState { current: bytes(num(current)?), high: Some(bytes(num(high)?)), ..MemState::default() };
    let mut numbers = Vec::new();
    for arg in rest {
        if *arg == "paused" { state.frozen = true; }
        else if let Some(n) = arg.strip_prefix("kills=") { state.oom_kills = n.parse().map_err(|_| format!("invalid kills: {n}"))?; }
        else { numbers.push(num(arg)?); }
    }
    if let Some(swap) = numbers.first() { state.swap = bytes(*swap); if state.swap > 0 { state.swap_max = Some(bytes(11.8)); } }
    if let Some(stall) = numbers.get(1) { state.stall_pct = *stall as f32; }
    Ok(Step::State(state))
}

impl Ui {
    /// The selected live session and its last reading.
    fn memory_target(&self) -> Option<(String, MemState)> {
        let (id, _) = self.bar_target()?;
        let state = *self.state.memory.get(&id)?;
        Some((id, state))
    }
    /// A click on a key: `None` when it is not a button of the strip.
    pub(super) fn memory_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> { Do::from_key(key).map(|act| self.memory_do(act, cx)) }
    /// Run one act of the strip on the selected session, when the strip offers it now and it is not dimmed.
    pub(super) fn memory_do(&mut self, act: Do, cx: &mut Cx) -> bool {
        let Some((id, state)) = self.memory_target() else { return false };
        let lost = self.state.bars.get(&id).is_some_and(|e| e.lost.is_some());
        if !buttons(&state, self.state.memory.raising(&id), lost).into_iter().any(|(a, _, dim)| a == act && !dim) { return false; }
        match act {
            Do::Raise => {
                let Some(high) = state.high else { return false };
                let bytes = raise_target(high);
                self.state.memory.raise(&id, true);
                match &self.data {
                    Some(data) => match data.sessions() {
                        Some(sessions) => sessions.set_session_high(&id, bytes),
                        None => { self.state.memory.raise(&id, false); self.toast_error("Could not raise the limit: sessions are unavailable", cx); }
                    },
                    None => match (self.link.hooks.memory_high)(&id, bytes) {
                        // The window without sessions answers at once: the new limit, then the end of the raise.
                        Ok(()) => { self.answer_now(SessionEvent::Memory(id.clone(), MemState { high: Some(bytes), ..state })); self.answer_now(SessionEvent::HighSet(id, Ok(()))); }
                        Err(why) => { self.state.memory.raise(&id, false); self.toast_error(format!("Could not raise the memory limit of session {id}: {why}"), cx); }
                    },
                }
                true
            }
            Do::Pause | Do::Resume => {
                let on = act == Do::Pause;
                let result = match &self.data {
                    Some(data) => data.sessions().ok_or_else(|| "sessions are unavailable".to_string()).and_then(|s| s.pause(&id, on)),
                    None => (self.link.hooks.memory_pause)(&id, on).inspect(|()| self.answer_now(SessionEvent::Memory(id.clone(), MemState { frozen: on, ..state }))),
                };
                if let Err(why) = result { self.toast_error(format!("Could not {} session {id}: {why}", if on { "pause" } else { "resume" }), cx); }
                true
            }
            Do::Processes => self.bar_ask_memory(&id, cx),
        }
    }
    /// The script's steps.
    pub(super) fn script_memory(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let changed = match step {
            Step::Do(act) => self.memory_do(act, cx),
            Step::State(state) => match self.bar_target() {
                Some((id, _)) => { self.answer_now(SessionEvent::Memory(id, state)); true }
                None => false,
            },
        };
        if changed { self.rebuild(cx) } else { (0, 0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(current: f64, high: f64) -> MemState { MemState { current: (current * GB) as u64, high: Some((high * GB) as u64), ..MemState::default() } }

    #[test]
    fn the_words_of_the_strip() {
        assert_eq!(words(&state(5.0, 15.3)), None, "far from the limit: no strip");
        let limit = MemState { swap: (2.0 * GB) as u64, swap_max: Some((11.8 * GB) as u64), stall_pct: 63.2, ..state(15.1, 15.3) };
        assert_eq!(words(&limit).unwrap(), "Memory limit reached: 15.1 of 15.3 GB · swap 2.0 of 11.8 GB · slowed 63% — the session is throttled, not killed");
        assert_eq!(words(&state(15.1, 15.3)).unwrap(), "Memory limit reached: 15.1 of 15.3 GB — the session is throttled, not killed", "no swap and no slowing: neither is said");
        assert_eq!(words(&MemState { stall_pct: 0.4, ..state(15.1, 15.3) }).unwrap(), words(&state(15.1, 15.3)).unwrap());
        assert_eq!(words(&MemState { frozen: true, ..state(15.1, 15.3) }).unwrap(), "Paused: the program and all its processes are frozen · 15.1 GB held");
        assert!(words(&MemState { oom_kills: 1, ..state(15.1, 15.3) }).unwrap().contains("the kernel killed 1 process here —"));
        assert!(words(&MemState { oom_kills: 3, frozen: true, ..state(1.0, 15.3) }).unwrap().ends_with("1.0 GB held · the kernel killed 3 processes here"));
        assert_eq!(words(&MemState { oom_kills: 2, ..state(1.0, 15.3) }).unwrap(), "Memory: 1.0 of 15.3 GB · the kernel killed 2 processes here");
    }
    #[test]
    fn the_raise_is_a_limit_and_a_half_to_half_a_gb() {
        assert_eq!(raise_target((15.3 * GB) as u64), (23.0 * GB) as u64);
        assert_eq!(half_gb(raise_target((15.3 * GB) as u64)), "23");
        assert_eq!(half_gb(raise_target(15 * (1 << 30))), "22.5");
        assert_eq!(buttons(&state(15.1, 15.3), false, false)[0].1, "Raise to 23 GB");
    }
    #[test]
    fn the_buttons_follow_the_reading_and_dim_with_the_state_of_the_window() {
        let at = state(15.1, 15.3);
        let names = |s: &MemState, raising, lost| buttons(s, raising, lost).into_iter().map(|(a, _, d)| (a, d)).collect::<Vec<_>>();
        assert_eq!(names(&at, false, false), [(Do::Raise, false), (Do::Pause, false), (Do::Processes, false)]);
        assert_eq!(names(&at, true, false), [(Do::Raise, true), (Do::Pause, true), (Do::Processes, true)], "a raise on its way dims all");
        assert_eq!(names(&at, false, true), [(Do::Raise, true), (Do::Pause, false), (Do::Processes, true)], "cut off: what needs the connection");
        assert_eq!(names(&MemState { frozen: true, ..at }, false, false), [(Do::Resume, false)]);
        assert!(buttons(&state(1.0, 15.3), false, false).is_empty());
    }
    #[test]
    fn a_reading_that_shows_the_same_is_not_a_change_and_the_row_marks_say_the_two_states() {
        let mut memories = Memories::default();
        assert!(memories.set("a", state(15.10, 15.3)));
        assert!(!memories.set("a", state(15.12, 15.3)), "a hundredth of a GB is not shown");
        assert!(memories.set("a", state(15.2, 15.3)));
        assert_eq!(row_words(&state(15.1, 15.3)), Some(("▲ 15.1 GB".into(), true)));
        assert_eq!(row_words(&MemState { frozen: true, ..state(15.1, 15.3) }), Some(("‖ paused".into(), false)));
        assert_eq!(row_words(&state(3.0, 15.3)), None);
        memories.forget("a");
        assert!(memories.get("a").is_none());
    }
    #[test]
    fn the_steps_parse() {
        let Some(Ok(Step::State(s))) = parse_step("memory-state 15.1 15.3 2.0 63 paused kills=2") else { panic!() };
        assert_eq!((gb(s.current), gb(s.high.unwrap()), gb(s.swap), s.stall_pct, s.frozen, s.oom_kills), ("15.1".into(), "15.3".into(), "2.0".into(), 63.0, true, 2));
        assert!(matches!(parse_step("memory-pause"), Some(Ok(Step::Do(Do::Pause)))));
        assert!(matches!(parse_step("memory-processes x"), Some(Err(_))));
        assert!(matches!(parse_step("memory-state 1"), Some(Err(_))));
        assert!(parse_step("wait 5").is_none());
    }
    #[test]
    fn a_process_says_what_it_holds() {
        assert_eq!(process_suffix(((3.2 * GB) as u64, 0)), " · 3.2 GB");
        assert_eq!(process_suffix(((3.2 * GB) as u64, (1.1 * GB) as u64)), " · 3.2 GB · swap 1.1 GB");
    }
}
