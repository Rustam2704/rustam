//! The memory of rustam in the window: one budget for the heavy work of all sessions (`rustam_client::budget`, told by the client
//! with `SessionEvent::Budget`), the strip at the top of the work column when the work is at it, the list of what uses it
//! (the commands of Claude Code sessions and the whole Codex and shell sessions, each with Pause and Stop), and the mark on
//! the rows of the sessions that have a part in it.
//!
//! Who owns what: the last reading, the kills seen at the first reading, the list open or not and its last consumers are
//! `Memories` (in `ViewState`, so that `view` stays a function of its inputs); the reading itself is the slice's (the
//! client's watch); the raise on its way is `Memories::raising`, set when the call goes out and cleared by
//! `SessionEvent::BudgetSet`. Without the window's sessions (tests, `--sample`) the calls go through `link.hooks` and the
//! window answers them at once.
use std::collections::HashSet;
use rustam_client::budget::{Budget, Consumer, Fence};
use rustam_client::sessions::SessionEvent;
use rustam_tree::{Align, AxisRule, Edges, Fills, Flex, Key, Kind, Node, SizeRule};
use super::Ui;
use super::view::dimmed;
use super::widgets::{fill, fixed, text, text_button};
use crate::app::Cx;
use crate::i18n::{tr, trf};

const GB: f64 = (1u64 << 30) as f64;
/// A reading's size in tenths of a GB, as the window shows it.
fn tenths(bytes: u64) -> u64 { (bytes as f64 / GB * 10.0).round() as u64 }
/// `15.1`: bytes in GB with one decimal.
pub fn gb(bytes: u64) -> String { format!("{:.1}", tenths(bytes) as f64 / 10.0) }
/// What a raise sets: the budget and a quarter, rounded to half a GB, and always more than the budget was.
pub fn raise_target(high: u64) -> u64 {
    let half = GB / 2.0;
    let target = ((high as f64 * 1.25 / half).round() * half) as u64;
    if target > high { target } else { ((high as f64 / half).floor() * half + half) as u64 }
}
/// `23` or `22.5`: a target in GB.
fn half_gb(bytes: u64) -> String {
    let halves = (bytes as f64 / GB * 2.0).round() as u64;
    if halves.is_multiple_of(2) { format!("{}", halves / 2) } else { format!("{}.5", halves / 2) }
}

/// The window's view of the budget.
#[derive(Debug, Default)]
pub struct Memories {
    last: Option<Budget>,
    /// The kernel's kills at the first reading of this window: only the ones after it are told (and "Dismiss" moves it up).
    kills_base: u64,
    open: bool,
    consumers: Vec<Consumer>,
    raising: bool,
    /// The units whose stop is on its way (their "Stop" is dimmed until the answer).
    stopping: HashSet<String>,
    /// The budget B of the owner (the settings'): what the heavy work is held to. Not the slice's own `memory.high`, which
    /// the client moves above the usage while single children are held. `None`: not known, the reading's `high` is used.
    budget: Option<u64>,
    /// The fence (`MemoryMax` of the slice): the budget cannot be raised above it.
    fence: Option<u64>,
    /// This window owns the budget (the main window on the real folders): only it may raise it.
    can_raise: bool,
    /// The unit whose "Stop" asked "Stop the whole session?" and waits for the second click.
    armed: Option<String>,
}
impl Memories {
    pub fn last(&self) -> Option<&Budget> { self.last.as_ref() }
    /// The kills the window tells: those after its first reading (or its last "Dismiss").
    pub fn kills(&self) -> u64 { self.last.map_or(0, |b| b.oom_kills.saturating_sub(self.kills_base)) }
    /// The budget the window shows: B, or (not known) the reading's `high`.
    /// The child the window paused before the fence, while it is paused.
    pub fn fence_paused(&self) -> Option<(usize, &Consumer)> { self.consumers.iter().enumerate().find(|(_, c)| c.fence == Fence::Paused && c.frozen) }
    pub fn limit(&self) -> Option<u64> { self.budget.or(self.last.and_then(|b| b.high)) }
    /// The work is at its budget: a child is held, or the usage is within a twentieth of B.
    pub fn at_limit(&self) -> bool {
        let Some(b) = self.last else { return false };
        // Only the usage says "reached": a hold left after the work shrank (the kernel tells no fall) is said as a hold, not as
        // the budget reached (critic 4 B3).
        match self.budget { Some(limit) => b.current >= limit - limit / 20, None => b.at_limit() }
    }
    /// Something of the heavy work is held or frozen (by the brake, before the fence, or by the owner): it is seen while it
    /// lasts, whatever the usage (critic 4 A1).
    pub fn busy(&self) -> bool { self.last.is_some_and(|b| b.held > 0 || b.frozen > 0) }
    /// B, the fence and whether this window may raise: told by the window at its start and whenever the settings change.
    /// True when what is shown changed.
    pub fn set_budget(&mut self, budget: Option<u64>, fence: Option<u64>, can_raise: bool) -> bool {
        let before = self.face();
        (self.budget, self.fence, self.can_raise) = (budget, fence, can_raise);
        if !self.shows_strip() { self.close(); }
        before != self.face()
    }
    /// What a "Raise" sets: the budget and a quarter, never above the fence; `None` where a raise is not honest (not the
    /// window that owns the budget, no budget known, or already at the fence).
    pub fn raise_to(&self) -> Option<u64> {
        let (budget, fence) = (self.budget?, self.fence?);
        (self.can_raise && budget < fence).then(|| raise_target(budget).min(fence))
    }
    /// "Stop" of a whole session was pressed once: the second press stops. False when it was not armed for this unit.
    pub fn armed(&self, unit: &str) -> bool { self.armed.as_deref() == Some(unit) }
    pub fn arm(&mut self, unit: &str) -> bool { self.armed.replace(unit.to_owned()).as_deref() != Some(unit) }
    /// Forget the asking; true when there was one.
    pub fn disarm(&mut self) -> bool { self.armed.take().is_some() }
    /// The strip is there: the work is at the budget, or the kernel killed something since the window looked.
    pub fn shows_strip(&self) -> bool { self.at_limit() || self.busy() || self.kills() > 0 }
    pub fn open(&self) -> bool { self.open }
    fn close(&mut self) { self.open = false; self.armed = None; }
    pub fn consumers(&self) -> &[Consumer] { &self.consumers }
    /// The consumers are read (the window asks when the list is open or the work is at the budget; else it keeps none).
    pub fn wants_consumers(&self) -> bool { self.open || self.at_limit() || self.busy() }
    pub fn raising(&self) -> bool { self.raising }
    pub fn set_raising(&mut self, on: bool) -> bool { std::mem::replace(&mut self.raising, on) != on }
    /// Keep a reading; true when what is shown of it changed. The first one is where the kills are counted from
    /// (`first_base`: the kills of that reading, or what the script gives).
    pub fn set(&mut self, budget: Budget, first_base: u64) -> bool {
        let before = self.face();
        if self.last.is_none() { self.kills_base = first_base; }
        self.last = Some(budget);
        if !self.shows_strip() { self.close(); }
        before != self.face()
    }
    /// "Dismiss": the kills told so far are not told again. True when that changed the picture.
    pub fn dismiss(&mut self) -> bool {
        let Some(budget) = self.last else { return false };
        if self.kills() == 0 { return false; }
        self.kills_base = budget.oom_kills;
        if !self.shows_strip() { self.close(); }
        true
    }
    /// Open or close the list; true when it changed (it opens only under the strip). Closing it takes the asking back.
    pub fn toggle_open(&mut self) -> bool {
        if !self.open && !self.shows_strip() { return false; }
        if self.open { self.close(); } else { self.open = true; }
        true
    }
    /// Keep the consumers; true when they changed. A unit that is not in the new reading is not asked about any more.
    pub fn set_consumers(&mut self, list: Vec<Consumer>) -> bool {
        if self.armed.as_ref().is_some_and(|unit| !list.iter().any(|c| &c.unit == unit)) { self.armed = None; }
        if self.consumers == list { false } else { self.consumers = list; true }
    }
    /// A unit's stop went out (`true`) or was answered (`false`; a stop that worked takes the unit off the list too).
    pub fn stopping(&mut self, unit: &str, on: bool, gone: bool) -> bool {
        let before = self.consumers.len();
        if on { return self.stopping.insert(unit.to_owned()); }
        let was = self.stopping.remove(unit);
        if gone { self.consumers.retain(|c| c.unit != unit); }
        if self.armed(unit) { self.armed = None; }
        was || self.consumers.len() != before
    }
    /// What the sessions' rows show: the memory the heavy work of `session` holds, while the work is at the budget.
    pub fn row_total(&self, session: &str) -> Option<u64> {
        if !self.at_limit() && !self.busy() { return None; }
        let mut mine = self.consumers.iter().filter(|c| c.session.as_deref() == Some(session)).peekable();
        mine.peek()?;
        Some(mine.map(|c| c.current).sum())
    }
    /// `row_total` with whether something of the session is paused: what the row's mark shows.
    pub fn row_mark(&self, session: &str) -> Option<(u64, bool)> {
        let total = self.row_total(session)?;
        Some((total, self.consumers.iter().any(|c| c.session.as_deref() == Some(session) && c.frozen)))
    }
    /// The strip with its list (when open), at the top of the work column. `name`: a session's name by its id.
    pub fn panel(&self, name: impl Fn(&str) -> Option<String>) -> Option<Node> { panel(self, &name) }
    pub fn forget_session(&mut self, session: &str) { self.consumers.retain(|c| c.session.as_deref() != Some(session)); }
    /// What the window shows of the reading and the budget: two states with the same face are the same picture.
    fn face(&self) -> Option<Face> {
        let b = self.last?;
        Some(Face { current: tenths(b.current), limit: self.limit().map(tenths), swap: tenths(b.swap), swap_max: b.swap_max.map(tenths),
            stall: if b.stall_pct < 1.0 { 0 } else { b.stall_pct.round() as u32 }, kills: self.kills(), held: b.held, at_limit: self.at_limit(), strip: self.shows_strip(),
            raise: self.raise_to().map(tenths) })
    }
}
#[derive(PartialEq)]
struct Face { current: u64, limit: Option<u64>, swap: u64, swap_max: Option<u64>, stall: u32, kills: u64, held: u32, at_limit: bool, strip: bool, raise: Option<u64> }

/// `1 command held` / `3 commands held`.
fn held_words(n: u32) -> String { if n == 1 { tr("1 command held").into_owned() } else { trf("{0} commands held", &[&n]) } }
/// The words of the strip; `None` when there is no strip. The first line is the facts (the budget B, never the slice's own
/// limit); what they mean follows after " — " and rides the buttons' line. The kills are the Dismiss button's.
#[cfg(test)]
fn words(m: &Memories) -> Option<String> { words_named(m, &|_| None) }
/// `words`, the session of a child paused before the fence named by `name` (its id when `name` does not know it).
fn words_named(m: &Memories, name: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let b = m.last()?;
    // Paused before the fence: said first and plainly — whose, why, then the command (a narrow strip cuts the command, never
    // the why); what Resume does (the one not plain from its name) leads the second line (critic 4 C4).
    if let Some((_, c)) = m.fence_paused() {
        let head = match whose(c, name) {
            Some(who) => trf("«{0}» paused: rustam memory almost full · {1}", &[&who, &c.command]),
            None => trf("paused: rustam memory almost full · {0}", &[&c.command]),
        };
        let tail = match m.fence {
            Some(f) => trf("Resume lets it grow until the kernel kills it at {0} GB; Stop ends it", &[&gb(f)]),
            None => tr("Resume lets it grow until the kernel kills it; Stop ends it").into_owned(),
        };
        return Some(format!("{head} — {tail}"));
    }
    if m.at_limit() {
        let mut line = match m.limit() { Some(limit) => trf("Memory budget reached: {0} of {1} GB", &[&gb(b.current), &gb(limit)]), None => trf("Memory budget reached: {0} GB", &[&gb(b.current)]) };
        // who is held comes right after the budget: a narrow area cuts the end of the line, and this is what changed
        if b.held > 0 { line.push_str(&format!(" · {}", held_words(b.held))); }
        if b.swap > 0 {
            match b.swap_max { Some(max) => line.push_str(&format!(" · {}", trf("swap {0} of {1} GB", &[&gb(b.swap), &gb(max)]))), None => line.push_str(&format!(" · {}", trf("swap {0} GB", &[&gb(b.swap)]))) }
        }
        if b.stall_pct >= 1.0 { line.push_str(&format!(" · {}", trf("slowed {0}%", &[&b.stall_pct.round()]))); }
        // A child the owner resumed after its pause before the fence: what comes next is said, not left to be found out.
        if let Some(c) = m.consumers.iter().find(|c| c.fence == Fence::Spared) {
            let tail = match m.fence {
                Some(f) => trf("{0} runs on to the fence ({1} GB): there the kernel stops it", &[&c.command, &gb(f)]),
                None => trf("{0} runs on to the fence: there the kernel stops it", &[&c.command]),
            };
            return Some(format!("{line} — {tail}"));
        }
        return Some(format!("{line} — {}", tr("the largest commands are slowed, the rest are not")));
    }
    if m.busy() {
        let mut line = match m.limit() {
            Some(limit) => trf("rustam memory: {0} of {1} GB", &[&gb(b.current), &gb(limit)]),
            None => trf("rustam memory: {0}", &[&gb(b.current)]),
        };
        if b.held > 0 { line.push_str(&format!(" · {}", held_words(b.held))); }
        if b.frozen > 0 { line.push_str(&format!(" · {}", trf("{0} paused", &[&b.frozen]))); }
        return Some(format!("{line} — {}", tr("Resume or Stop under What uses it")));
    }
    let kills = m.kills();
    if kills == 0 { return None; }
    let line = match m.limit() { Some(limit) => trf("rustam memory: {0} of {1} GB", &[&gb(b.current), &gb(limit)]), None => trf("rustam memory: {0} GB", &[&gb(b.current)]) };
    Some(format!("{line} — {}", if kills == 1 { tr("the kernel stopped 1 heavy process").into_owned() } else { trf("the kernel stopped {0} heavy processes", &[&kills]) }))
}
/// The row with its mark in place of its time: `▲ 3.2 GB`.
pub fn with_row_mark(mut row: Node, total: Option<(u64, bool)>) -> Node {
    let Some((total, paused)) = total else { return row };
    let time = row.key.child_text("time");
    row.children.retain(|c| c.key != time);
    // `‖` when something of the session is paused (by the owner or before the fence), `▲` when it is only held or at the budget.
    let mark_text = if paused { format!("‖ {} GB", gb(total)) } else { format!("▲ {} GB", gb(total)) };
    let mut mark = text(row.key.child_text("memory"), mark_text, rustam_style::Role::MemoryAmber.color(), 11.0, false);
    mark.size.w = AxisRule::new(SizeRule::Content);
    row.children.push(mark);
    row
}

/// One thing the strip or the list does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Do { Raise, List, Dismiss, Pause(usize), Stop(usize), FenceResume, FenceStop }
const RAISE: &str = "memory-raise";
const LIST: &str = "memory-list-button";
const DISMISS: &str = "memory-dismiss";
fn pause_key(i: usize) -> Key { Key::from_text("memory-pause").child_number(i as u64) }
fn stop_key(i: usize) -> Key { Key::from_text("memory-stop").child_number(i as u64) }
impl Do {
    pub fn key(self) -> Key {
        match self { Do::Raise => Key::from_text(RAISE), Do::List => Key::from_text(LIST), Do::Dismiss => Key::from_text(DISMISS), Do::Pause(i) => pause_key(i), Do::Stop(i) => stop_key(i),
            Do::FenceResume => Key::from_text("memory-fence-resume"), Do::FenceStop => Key::from_text("memory-fence-stop") }
    }
    fn of_key(key: Key, consumers: usize) -> Option<Do> {
        [Do::Raise, Do::List, Do::Dismiss, Do::FenceResume, Do::FenceStop].into_iter().chain((0..consumers).flat_map(|i| [Do::Pause(i), Do::Stop(i)])).find(|d| d.key() == key)
    }
}
/// The buttons of the strip, each with whether it is dimmed (a raise on its way dims it).
fn buttons(m: &Memories) -> Vec<(Do, String, bool)> {
    let mut out = Vec::new();
    if m.fence_paused().is_some() { out.push((Do::FenceResume, tr("Resume").into_owned(), false)); out.push((Do::FenceStop, tr("Stop").into_owned(), false)); }
    if m.at_limit() && let Some(target) = m.raise_to() { out.push((Do::Raise, trf("Raise to {0} GB", &[&half_gb(target)]), m.raising())); }
    out.push((Do::List, tr("What uses it").into_owned(), false));
    match m.kills() { 0 => {} 1 => out.push((Do::Dismiss, tr("Dismiss 1 kill").into_owned(), false)), n => out.push((Do::Dismiss, trf("Dismiss {0} kills", &[&n]), false)) }
    out
}
/// Whose a child of the work slice is: its session's name (its id when `name` does not know it), or the Codex daemon,
/// whose app server is the heavy work of all Codex sessions and of none (Claude Code's daemon is not in the slice).
fn whose(c: &Consumer, name: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    if let Some(id) = c.session.as_deref() { return Some(name(id).unwrap_or_else(|| id.to_owned())); }
    (c.unit == rustam_proto::names::CODEX_DAEMON_UNIT).then(|| tr("Codex daemon").into_owned())
}
/// The words of a consumer's line: held at its cap · session · command · memory · swap · paused.
pub fn consumer_words(c: &Consumer, session: &str) -> String {
    // A held one says so first: a narrow list cuts the end of the line, never the hold (critic 3 C3).
    let held = match c.fence {
        Fence::Paused if c.frozen => format!("{} · ", tr("paused before the fence")),
        Fence::Spared => format!("{} · ", tr("runs on to the fence")),
        _ => c.cap.map(|cap| format!("{} · ", trf("held at {0} GB", &[&gb(cap)]))).unwrap_or_default(),
    };
    let mut line = format!("{held}{session} · {} · {} GB", c.command, gb(c.current));
    if c.swap > 0 { line.push_str(&format!(" · {}", trf("swap {0} GB", &[&gb(c.swap)]))); }
    if c.frozen { line.push_str(&format!(" · {}", tr("paused"))); }
    line
}
/// A whole Codex or shell session (a service unit): its Stop asks first.
fn is_session_unit(unit: &str) -> bool { unit.ends_with(".service") }
/// Consumers shown at most; the rest are counted.
const LIST_MAX: usize = 8;
const LINE_H: f32 = 26.0;
/// Height of the strip: its words' line and its buttons' line with the padding.
const STRIP_H: f32 = 58.0;
/// The strip of a pause before the fence: what Resume does has a line of its own over the buttons, so a narrow window
/// still reads it (critic 4 C4: beside the buttons it was cut at "Resume runs it on to …" on 640 px).
const FENCE_STRIP_H: f32 = 80.0;

fn button(act: Do, label: &str, dim: bool) -> Node {
    let mut b = text_button(act.key(), label);
    b.size.w = AxisRule::new(SizeRule::Content); b.size.h = fixed(22.0);
    b.style.padding.left = 10.0; b.style.padding.right = 10.0;
    if dim { dimmed(b) } else { b }
}
fn panel(m: &Memories, name: &dyn Fn(&str) -> Option<String>) -> Option<Node> {
    let words = words_named(m, name)?;
    let fence = m.fence_paused().is_some();
    let strip_h = if fence { FENCE_STRIP_H } else { STRIP_H };
    let mut strip = Node::new(Key::from_text("memory-strip"), Kind::Col);
    strip.size.w = fill(); strip.size.h = fixed(strip_h);
    strip.flex = Flex { gap: 4.0, ..Flex::default() };
    strip.style.fill = Some(Fills { normal: rustam_style::Role::MemoryStrip.color(), hover: None, pressed: None, disabled: None, selected: None });
    strip.style.padding = Edges { left: 10.0, top: 5.0, right: 10.0, bottom: 6.0 };
    // A narrow work area cuts the line with "…" (the text node has no wrapping); the whole sentence is its tooltip.
    // The facts take the first line; what they mean ("heavy commands are throttled, agents are not") rides the buttons' line,
    // so a narrow area cuts the meaning, never the facts.
    let (head, tail) = words.split_once(" — ").map_or((words.as_str(), None), |(head, tail)| (head, Some(tail)));
    let mut line = text(Key::from_text("memory-words"), head, rustam_style::Role::MemoryAmber.color(), 12.0, true);
    line.size.h = fixed(18.0);
    line.behave.tooltip = Some(words.clone());
    let mut row = Node::new(Key::from_text("memory-buttons"), Kind::Row);
    row.size.w = fill(); row.size.h = fixed(24.0);
    row.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
    row.children = buttons(m).into_iter().map(|(act, label, dim)| button(act, &label, dim)).collect();
    strip.children = vec![line];
    if let Some(tail) = tail {
        let mut meaning = text(Key::from_text("memory-meaning"), tail, rustam_style::Role::MemoryText.color(), 12.0, true);
        meaning.size.w = fill(); meaning.size.h = fixed(18.0);
        meaning.behave.tooltip = Some(words);
        if fence { strip.children.push(meaning); } else { row.children.push(meaning); }
    }
    strip.children.push(row);
    let mut column = Node::new(Key::from_text("memory-column"), Kind::Col);
    column.size.w = fill();
    let mut height = strip_h;
    column.children.push(strip);
    if m.open() {
        let list = list(m, name);
        height += list.size_h();
        column.children.push(list);
    }
    column.size.h = fixed(height);
    let mut clip = Node::new(Key::from_text("memory-strip-clip"), Kind::Clip);
    clip.size.w = fill(); clip.size.h = fixed(height);
    clip.children.push(column);
    Some(clip)
}
/// The list under the strip: one line per consumer, largest first, with its Pause or Resume and Stop.
fn list(m: &Memories, name: &dyn Fn(&str) -> Option<String>) -> Node {
    let mut list = Node::new(Key::from_text("memory-list"), Kind::Col);
    list.size.w = fill();
    list.style.fill = Some(Fills { normal: rustam_style::Role::PanelDeep.color(), hover: None, pressed: None, disabled: None, selected: None });
    list.style.padding = Edges { left: 10.0, top: 4.0, right: 10.0, bottom: 4.0 };
    let shown = m.consumers().len().min(LIST_MAX);
    let mut height = 8.0;
    if m.consumers().is_empty() {
        let mut empty = text(Key::from_text("memory-empty"), tr("Nothing heavy is running right now."), rustam_style::Role::Text.color(), 12.0, false);
        empty.size.h = fixed(LINE_H);
        list.children.push(empty);
        height += LINE_H;
    }
    for (i, c) in m.consumers().iter().take(shown).enumerate() {
        let session = whose(c, name).unwrap_or_else(|| tr("(no session)").into_owned());
        let words = consumer_words(c, &session);
        let mut row = Node::new(Key::from_text("memory-consumer").child_number(i as u64), Kind::Row);
        row.size.w = fill(); row.size.h = fixed(LINE_H);
        row.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
        let mut label = text(Key::from_text("memory-consumer-words").child_number(i as u64), words.clone(), if c.cap.is_some() { rustam_style::Role::MemoryAmber.color() } else { rustam_style::Role::Text.color() }, 12.0, true);
        label.size.w = fill(); label.size.h = fixed(18.0);
        label.behave.tooltip = Some(words);
        let stopping = m.stopping.contains(&c.unit);
        let stop = if m.armed(&c.unit) { tr("Stop the whole session?") } else { tr("Stop") };
        row.children = vec![label, button(Do::Pause(i), &if c.frozen { tr("Resume") } else { tr("Pause") }, stopping), button(Do::Stop(i), &stop, stopping)];
        list.children.push(row);
        height += LINE_H;
    }
    if m.consumers().len() > shown {
        let mut more = text(Key::from_text("memory-more"), trf("…{0} more", &[&(m.consumers().len() - shown)]), rustam_style::Role::Text.color(), 12.0, false);
        more.size.h = fixed(LINE_H);
        list.children.push(more);
        height += LINE_H;
    }
    list.size.h = fixed(height);
    list
}
trait Height { fn size_h(&self) -> f32; }
impl Height for Node {
    fn size_h(&self) -> f32 { match self.size.h.rule { SizeRule::Fixed(h) => h, _ => 0.0 } }
}
/// The work area's column with the strip right under its bar (over the list of who is alive).
pub fn with_strip(mut column: Node, strip: Option<Node>) -> Node {
    if let Some(strip) = strip && column.key == Key::from_text("work-column") && !column.children.is_empty() { column.children.insert(1, strip); }
    column
}

/// ` · 3.2 GB` and ` · swap 1.1 GB` (when there is any) after a process's words in the bar's list.
pub fn process_suffix((rss, swap): (u64, u64)) -> String {
    format!(" · {} GB{}", gb(rss), if swap > 0 { format!(" · {}", trf("swap {0} GB", &[&gb(swap)])) } else { String::new() })
}

/// The sample's heavy work (the window without sessions answers "What uses it" with it): a command of a Claude Code session
/// and a whole Codex session, and two more; the `held` largest carry a cap of their own (the sample's: three quarters of
/// what they hold).
/// `frozen` > 0: the largest held one was paused before the fence (the script's `frozen=N`).
pub fn stand_consumers(ids: &[String], held: u32, frozen: u32) -> Vec<Consumer> {
    let gib = |tenths: u64| tenths * (1u64 << 30) / 10;
    let session = |i: usize| ids.get(i).or(ids.first()).cloned();
    let one = |unit: String, i: usize, command: &str, current: u64, swap: u64| Consumer { unit, session: session(i), command: command.into(), current: gib(current), swap: gib(swap), frozen: false, cap: None, fence: Fence::None };
    let mut list = vec![
        one("rustam-w-sample0000001-4101.scope".into(), 0, "cargo build --release -p rustam", 112, 11),
        one("rustam-s-sample0000002.service".into(), 1, "codex --model gpt-5", 66, 0),
        one("rustam-w-sample0000003-4207.scope".into(), 0, "python3 train.py --epochs 40", 32, 0),
        one("rustam-w-sample0000004-4310.scope".into(), 2, "node server.js", 4, 0),
    ];
    for c in list.iter_mut().take(held as usize) { c.cap = Some(c.current / 4 * 3); }
    if frozen > 0 && held > 0 { list[0].frozen = true; list[0].fence = Fence::Paused; }
    list
}

/// The script's steps (`budget-state`, `budget-raise`, `budget-list`, `budget-pause`, `budget-stop`, `budget-dismiss`).
#[derive(Clone, Debug)]
pub enum Step { State(Budget, u64), Do(Do) }
/// `budget-state <current-gb> <high-gb> [swap-gb] [stall-pct] [kills=N] [held=N] [budget=GB]`: the reading the window is told
/// (its swap limit, when it holds swap, is 28.4 GB; the kills count from none; `held` children are held; the budget B the
/// window shows is `budget`, without it the `high` argument).
pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let words: Vec<&str> = part.split_whitespace().collect();
    let (first, rest) = words.split_first()?;
    let none = |act: Do| if rest.is_empty() { Ok(Step::Do(act)) } else { Err(format!("{first} takes no arguments")) };
    let index = |make: fn(usize) -> Do| match rest {
        [n] => n.parse().map(|n| Step::Do(make(n))).map_err(|_| format!("invalid consumer number: {n}")),
        _ => Err(format!("{first} takes the number of a consumer (from 0)")),
    };
    Some(match *first {
        "budget-raise" => none(Do::Raise), "budget-list" => none(Do::List), "budget-dismiss" => none(Do::Dismiss), "budget-fence-resume" => none(Do::FenceResume), "budget-fence-stop" => none(Do::FenceStop),
        "budget-pause" => index(Do::Pause), "budget-stop" => index(Do::Stop),
        "budget-state" => parse_state(rest),
        _ => return None,
    })
}
fn parse_state(args: &[&str]) -> Result<Step, String> {
    let num = |s: &str| s.parse::<f64>().ok().filter(|n| n.is_finite() && *n >= 0.0).ok_or_else(|| format!("invalid number: {s}"));
    let bytes = |gb: f64| (gb * GB) as u64;
    let [current, high, rest @ ..] = args else { return Err("budget-state requires <current-gb> <high-gb>".into()) };
    let mut state = Budget { current: bytes(num(current)?), high: Some(bytes(num(high)?)), ..Budget::default() };
    let mut numbers = Vec::new();
    let mut budget = bytes(num(high)?);
    for arg in rest {
        if let Some(n) = arg.strip_prefix("kills=") { state.oom_kills = n.parse().map_err(|_| format!("invalid kills: {n}"))?; }
        else if let Some(n) = arg.strip_prefix("held=") { state.held = n.parse().map_err(|_| format!("invalid held: {n}"))?; }
        else if let Some(n) = arg.strip_prefix("frozen=") { state.frozen = n.parse().map_err(|_| format!("invalid frozen: {n}"))?; }
        else if let Some(n) = arg.strip_prefix("budget=") { budget = bytes(num(n)?); }
        else { numbers.push(num(arg)?); }
    }
    if let Some(swap) = numbers.first() { state.swap = bytes(*swap); if state.swap > 0 { state.swap_max = Some(bytes(28.4)); } }
    if let Some(stall) = numbers.get(1) { state.stall_pct = *stall as f32; }
    Ok(Step::State(state, budget))
}

impl Ui {
    /// The sessions of this window, when it has them.
    fn budget_sessions(&self) -> Option<&rustam_client::sessions::Sessions<'static, crate::wl::Win>> { self.data.as_ref().and_then(super::data::Data::sessions) }
    /// Read the heavy work now, when the window shows it (the list is open or the work is at the budget; else nothing is
    /// kept). True when the list changed. Without the window's sessions the list stays as it is (the sample's own).
    pub(super) fn memory_read(&mut self) -> bool {
        if !self.state.memory.wants_consumers() { return self.state.memory.set_consumers(Vec::new()); }
        let Some(sessions) = self.budget_sessions() else { return false };
        let list = sessions.consumers();
        self.state.memory.set_consumers(list)
    }
    /// The window without sessions has the sample's list as soon as the strip wants one.
    fn memory_sample(&mut self) {
        if self.budget_sessions().is_some() || !self.state.memory.wants_consumers() || !self.state.memory.consumers().is_empty() { return; }
        let ids: Vec<String> = self.model.sessions.iter().filter_map(|s| s.terminal.clone()).collect();
        let held = self.state.memory.last().map_or(0, |b| b.held);
        let frozen = self.state.memory.last().map_or(0, |b| b.frozen);
        self.state.memory.set_consumers(stand_consumers(&ids, held, frozen));
    }
    /// The window's budget B (the settings'), its fence, and whether this window owns the budget (`limits_live`: only the main
    /// window on the real folders; any other cannot reach the main window's brake, so it offers no Raise). Told at the
    /// start, when the settings change and with every reading. True when what is shown changed.
    pub(super) fn memory_sync(&mut self) -> bool {
        let limits = self.settings.memory;
        self.state.memory.set_budget(Some(limits.all_high), Some(limits.all_max), self.limits_live)
    }
    /// A reading of the budget from the client (or the script's, counted from no kills and with the budget `script_limit`):
    /// the view changes when what is shown did. True when it did.
    pub(super) fn memory_told(&mut self, budget: Budget, script: Option<u64>) -> bool {
        let first = if script.is_some() { 0 } else { budget.oom_kills };
        let synced = match script {
            Some(limit) => self.state.memory.set_budget(Some(limit), Some(self.settings.memory.all_max), self.limits_live),
            None => self.memory_sync(),
        };
        let shown = self.state.memory.set(budget, first) | synced;
        self.memory_sample();
        let read = self.memory_read();
        shown | read
    }
    /// A click on a key: `None` when it is not a button of the strip or the list.
    pub(super) fn memory_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        let act = Do::of_key(key, self.state.memory.consumers().len())?;
        Some(self.memory_do(act, cx))
    }
    /// Run one act on the strip or the list, when it is offered now and not dimmed.
    pub(super) fn memory_do(&mut self, act: Do, cx: &mut Cx) -> bool {
        if !self.state.memory.shows_strip() { return false; }
        // Any act but a Stop takes back the question "Stop the whole session?"; a Stop decides it itself.
        let disarmed = !matches!(act, Do::Stop(_)) && self.state.memory.disarm();
        self.memory_act(act, cx) | disarmed
    }
    fn memory_act(&mut self, act: Do, cx: &mut Cx) -> bool {
        match act {
            Do::List => { let changed = self.state.memory.toggle_open(); self.memory_sample(); self.memory_read(); changed }
            Do::Dismiss => self.state.memory.dismiss(),
            // The strip's buttons for the child paused before the fence: its own line's Resume (the owner's resume spares
            // it from a second pause: it runs on to the fence) and Stop.
            Do::FenceResume | Do::FenceStop => {
                let Some((i, _)) = self.state.memory.fence_paused() else { return false };
                self.memory_do(if act == Do::FenceResume { Do::Pause(i) } else { Do::Stop(i) }, cx)
            }
            Do::Raise => {
                if !buttons(&self.state.memory).into_iter().any(|(a, _, dim)| a == Do::Raise && !dim) { return false; }
                let Some(target) = self.state.memory.raise_to() else { return false };
                self.state.memory.set_raising(true);
                if let Err(why) = self.raise_budget(target as f64 / GB, cx) { self.state.memory.set_raising(false); self.toast_error(trf("Could not raise the memory budget: {0}", &[&why]), cx); }
                true
            }
            Do::Pause(i) | Do::Stop(i) => {
                let Some(consumer) = self.state.memory.consumers().get(i).cloned() else { return false };
                if self.state.memory.stopping.contains(&consumer.unit) { return false; }
                if matches!(act, Do::Stop(_)) {
                    // A whole session asks first: the first press arms the button, the second stops.
                    if is_session_unit(&consumer.unit) && !self.state.memory.armed(&consumer.unit) { return self.state.memory.arm(&consumer.unit); }
                    let disarmed = self.state.memory.disarm();
                    return self.memory_stop(&consumer.unit, cx) | disarmed;
                }
                let on = !consumer.frozen;
                let result = match self.budget_sessions() {
                    Some(sessions) => sessions.pause_unit(&consumer.unit, on).map(|()| Some(sessions.consumers())),
                    None => (self.link.hooks.memory_pause)(&consumer.unit, on).map(|()| None),
                };
                match result {
                    // A pause gives no `Budget`: the list is read again now (the sample's own is flipped).
                    Ok(Some(list)) => { self.state.memory.set_consumers(list); }
                    Ok(None) => { let list = self.state.memory.consumers().iter().cloned().map(|c| if c.unit == consumer.unit { Consumer { frozen: on, ..c } } else { c }).collect(); self.state.memory.set_consumers(list); }
                    Err(why) => self.toast_error(if on { trf("Could not pause {0}: {1}", &[&consumer.command, &why]) } else { trf("Could not resume {0}: {1}", &[&consumer.command, &why]) }, cx),
                }
                true
            }
        }
    }
    /// "Raise": the budget is `gb` GB. It is the settings' too (saved like the Settings field does), and the slice is given it
    /// whichever window it is pressed in; the answer is `BudgetSet`, then `Budget`. Without the window's sessions the hook
    /// takes it and the window answers at once.
    fn raise_budget(&mut self, gb: f64, cx: &mut Cx) -> Result<(), String> {
        self.set_memory_gb(gb, cx);
        let limits = self.settings.memory;
        match self.data.as_ref() {
            Some(data) => data.sessions().ok_or_else(|| tr("sessions are unavailable").into_owned()).map(|sessions| sessions.set_budget(limits)),
            None => {
                (self.link.hooks.budget_set)(limits)?;
                if let Some(last) = self.state.memory.last().copied() { self.answer_now(SessionEvent::Budget(Budget { high: Some(limits.all_high), ..last })); }
                self.answer_now(SessionEvent::BudgetSet(Ok(())));
                Ok(())
            }
        }
    }
    fn memory_stop(&mut self, unit: &str, cx: &mut Cx) -> bool {
        self.state.memory.stopping(unit, true, false);
        match self.budget_sessions() {
            // The answer is `Stopped(unit, result)`; the list is read again then.
            Some(sessions) => sessions.stop_unit_named(unit),
            None => match (self.link.hooks.memory_stop)(unit) {
                Ok(()) => self.answer_now(SessionEvent::Stopped(unit.to_owned(), Ok(()))),
                Err(why) => { self.state.memory.stopping(unit, false, false); self.toast_error(trf("Could not stop {0}: {1}", &[&unit, &why]), cx); }
            },
        }
        true
    }
    /// The answer to a stop of a unit of the slice: the list without it, read again.
    pub(super) fn memory_stopped(&mut self, unit: &str, ok: bool) -> bool {
        let gone = self.state.memory.stopping(unit, false, ok);
        let read = self.memory_read();
        gone | read
    }
    /// The script's steps.
    pub(super) fn script_memory(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let changed = match step {
            Step::Do(act) => self.memory_do(act, cx),
            Step::State(budget, limit) => self.memory_told(budget, Some(limit)),
        };
        if changed { self.rebuild(cx) } else { (0, 0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(current: f64, high: f64) -> Budget { Budget { current: (current * GB) as u64, high: Some((high * GB) as u64), ..Budget::default() } }
    fn consumer(unit: &str, session: &str, current: f64) -> Consumer { Consumer { unit: unit.into(), session: Some(session.into()), command: "cargo test".into(), current: (current * GB) as u64, swap: 0, frozen: false, cap: None, fence: Fence::None } }

    /// The window's state: the reading `b`, the budget B the settings give (`high` of the reading when not told), the kills
    /// since the first reading.
    fn mem(b: Budget, kills: u64) -> Memories {
        let mut m = Memories::default();
        m.set(Budget { oom_kills: kills, ..b }, 0);
        m
    }
    /// The main window with a budget of `budget` GB under a fence of `fence` GB.
    fn owner(b: Budget, budget: f64, fence: f64) -> Memories {
        let mut m = mem(b, 0);
        m.set_budget(Some((budget * GB) as u64), Some((fence * GB) as u64), true);
        m
    }

    #[test]
    fn the_words_of_the_strip() {
        assert_eq!(words(&mem(at(5.0, 24.5), 0)), None, "far from the budget: no strip");
        let limit = Budget { swap: (3.0 * GB) as u64, swap_max: Some((28.4 * GB) as u64), stall_pct: 40.0, ..at(24.1, 24.5) };
        assert_eq!(words(&mem(limit, 0)).unwrap(), "Memory budget reached: 24.1 of 24.5 GB · swap 3.0 of 28.4 GB · slowed 40% — the largest commands are slowed, the rest are not");
        assert_eq!(words(&mem(at(24.1, 24.5), 0)).unwrap(), "Memory budget reached: 24.1 of 24.5 GB — the largest commands are slowed, the rest are not", "no swap and no slowing: neither is said");
        assert_eq!(words(&mem(at(24.1, 24.5), 1)).unwrap(), words(&mem(at(24.1, 24.5), 0)).unwrap(), "the kills are the Dismiss button's, not the first line's");
        assert_eq!(words(&mem(at(1.0, 24.5), 2)).unwrap(), "rustam memory: 1.0 of 24.5 GB — the kernel stopped 2 heavy processes");
        assert_eq!(words(&mem(at(1.0, 24.5), 1)).unwrap(), "rustam memory: 1.0 of 24.5 GB — the kernel stopped 1 heavy process");
    }
    #[test]
    fn the_strip_shows_the_owners_budget_not_the_slices_limit_and_tells_who_is_held() {
        // The slice's own `memory.high` (25 GB here) was moved above the usage; the budget is B = 20 GB.
        let held = Budget { held: 2, ..at(21.0, 25.0) };
        let m = owner(held, 20.0, 28.0);
        assert!(m.at_limit());
        assert_eq!(words(&m).unwrap(), "Memory budget reached: 21.0 of 20.0 GB · 2 commands held — the largest commands are slowed, the rest are not");
        let one = owner(Budget { held: 1, ..at(5.0, 25.0) }, 20.0, 28.0);
        assert!(!one.at_limit() && one.shows_strip(), "a hold left below the budget is shown as a hold, not as the budget reached");
        assert_eq!(words(&one).unwrap(), "rustam memory: 5.0 of 20.0 GB · 1 command held — Resume or Stop under What uses it");
        let paused = owner(Budget { frozen: 1, ..at(3.0, 25.0) }, 20.0, 28.0);
        assert!(paused.shows_strip() && paused.wants_consumers(), "a pause is seen while it lasts (critic 4 A1)");
        assert_eq!(words(&paused).unwrap(), "rustam memory: 3.0 of 20.0 GB · 1 paused — Resume or Stop under What uses it");
        assert!(!owner(at(18.9, 25.0), 20.0, 28.0).at_limit(), "under B - B/20 and none held: not at the budget");
        assert!(owner(at(19.0, 25.0), 20.0, 28.0).at_limit(), "within a twentieth of B");
        assert!(!owner(at(24.1, 25.0), 30.0, 32.0).at_limit(), "B, not the slice's high, is the budget");
        assert!(mem(at(24.1, 24.5), 0).at_limit(), "no B known: the reading's high");
        assert_eq!(held_words(1), "1 command held");
    }
    #[test]
    fn the_raise_is_the_budget_and_a_quarter_to_half_a_gb_and_always_more() {
        assert_eq!(half_gb(raise_target((24.5 * GB) as u64)), "30.5");
        assert_eq!(half_gb(raise_target(20 * (1 << 30))), "25");
        assert_eq!(half_gb(raise_target(1 << 30)), "1.5", "a small budget still grows");
        assert_eq!(buttons(&owner(at(24.1, 24.5), 24.5, 40.0))[0].1, "Raise to 30.5 GB");
    }
    #[test]
    fn a_raise_is_offered_only_to_the_window_that_owns_the_budget_and_never_over_the_fence() {
        let mut m = owner(at(24.1, 24.5), 24.5, 28.0);
        assert_eq!(buttons(&m)[0].1, "Raise to 28 GB", "30.5 GB is cut at the fence");
        assert_eq!(m.raise_to(), Some(28 << 30));
        m.set_budget(Some((24.5 * GB) as u64), Some((28.0 * GB) as u64), false);
        assert_eq!(m.raise_to(), None);
        assert!(buttons(&m).iter().all(|b| b.0 != Do::Raise), "a window that does not own the budget has no Raise");
        let at_fence = owner(at(27.0, 28.0), 28.0, 28.0);
        assert!(at_fence.at_limit() && buttons(&at_fence).iter().all(|b| b.0 != Do::Raise), "at the fence there is nothing to raise to");
        assert!(buttons(&mem(at(24.1, 24.5), 0)).iter().all(|b| b.0 != Do::Raise), "no budget told: no honest raise");
    }
    #[test]
    fn kills_count_from_the_first_reading_and_dismiss_moves_the_start() {
        let mut m = Memories::default();
        m.set(Budget { oom_kills: 3, ..at(1.0, 24.5) }, 3);
        assert_eq!((m.kills(), m.shows_strip()), (0, false), "kills of before the window looked are not told");
        assert!(m.set(Budget { oom_kills: 4, ..at(1.0, 24.5) }, 4));
        assert_eq!((m.kills(), m.shows_strip()), (1, true));
        assert!(m.dismiss() && !m.shows_strip());
        assert!(!m.dismiss());
        m.set(Budget { oom_kills: 4, ..at(24.1, 24.5) }, 0);
        m.set_budget(Some((24.5 * GB) as u64), Some((28.0 * GB) as u64), true);
        assert_eq!(buttons(&m).iter().map(|b| b.0).collect::<Vec<_>>(), [Do::Raise, Do::List], "no kills: no Dismiss");
        m.set(Budget { oom_kills: 5, ..at(24.1, 24.5) }, 0);
        assert_eq!(buttons(&m).last().unwrap().1, "Dismiss 1 kill");
        m.set(Budget { oom_kills: 7, ..at(24.1, 24.5) }, 0);
        assert_eq!(buttons(&m).last().unwrap().1, "Dismiss 3 kills");
    }
    #[test]
    fn a_whole_sessions_stop_asks_first_and_anything_else_takes_the_question_back() {
        let mut m = mem(at(24.1, 24.5), 0);
        m.toggle_open();
        m.set_consumers(vec![consumer("rustam-s-x.service", "s1", 3.0), consumer("rustam-w-y-1.scope", "s1", 1.0)]);
        assert!(!m.armed("rustam-s-x.service"));
        assert!(m.arm("rustam-s-x.service") && m.armed("rustam-s-x.service"));
        assert!(!m.arm("rustam-s-x.service"), "asking again changes nothing");
        assert!(m.disarm() && !m.disarm());
        m.arm("rustam-s-x.service");
        m.set_consumers(vec![consumer("rustam-s-x.service", "s1", 2.9), consumer("rustam-w-y-1.scope", "s1", 1.0)]);
        assert!(m.armed("rustam-s-x.service"), "a new reading that still has the unit keeps the question");
        m.set_consumers(vec![consumer("rustam-w-y-1.scope", "s1", 1.0)]);
        assert!(!m.armed("rustam-s-x.service"), "the unit is gone from the reading");
        m.set_consumers(vec![consumer("rustam-s-x.service", "s1", 3.0)]);
        m.arm("rustam-s-x.service");
        assert!(m.toggle_open() && !m.armed("rustam-s-x.service"), "closing the list takes the question back");
        assert!(is_session_unit("rustam-s-x.service") && !is_session_unit("rustam-w-y-1.scope"));
    }
    #[test]
    fn a_reading_that_shows_the_same_is_not_a_change() {
        let mut m = Memories::default();
        assert!(m.set(at(24.10, 24.5), 0));
        assert!(!m.set(at(24.12, 24.5), 0), "a hundredth of a GB is not shown");
        assert!(m.set(at(24.2, 24.5), 0));
        assert!(m.set(at(1.0, 24.5), 0), "the strip went");
    }
    #[test]
    fn the_rows_mark_is_the_sessions_share_and_only_at_the_budget() {
        let mut m = Memories::default();
        m.set(at(24.1, 24.5), 0);
        m.set_consumers(vec![consumer("a", "s1", 3.2), consumer("b", "s1", 1.0), consumer("c", "s2", 5.0)]);
        assert_eq!(m.row_total("s1"), Some((3.2 * GB) as u64 + GB as u64), "its two consumers together");
        assert_eq!(m.row_total("s3"), None);
        m.set(at(3.0, 24.5), 0);
        assert_eq!(m.row_total("s1"), None);
    }
    #[test]
    fn the_list_opens_under_the_strip_only_and_a_stop_takes_the_unit_off() {
        let mut m = Memories::default();
        assert!(!m.toggle_open(), "no strip, no list");
        m.set(at(24.1, 24.5), 0);
        assert!(m.toggle_open() && m.open());
        m.set_consumers(vec![consumer("a", "s1", 3.2), consumer("b", "s1", 1.0)]);
        assert!(m.stopping("a", true, false));
        assert!(m.stopping("a", false, true));
        assert_eq!(m.consumers().iter().map(|c| c.unit.as_str()).collect::<Vec<_>>(), ["b"]);
        m.set(at(3.0, 24.5), 0);
        assert!(!m.open(), "the list goes with the strip");
    }
    #[test]
    fn a_consumer_says_who_what_and_how_much() {
        let c = Consumer { swap: (1.1 * GB) as u64, frozen: true, ..consumer("a", "s1", 3.2) };
        assert_eq!(consumer_words(&c, "Fix build"), "Fix build · cargo test · 3.2 GB · swap 1.1 GB · paused");
        assert_eq!(consumer_words(&consumer("a", "s1", 3.2), "x"), "x · cargo test · 3.2 GB");
        let held = Consumer { cap: Some((9.0 * GB) as u64), ..consumer("a", "s1", 11.2) };
        assert_eq!(consumer_words(&held, "x"), "held at 9.0 GB · x · cargo test · 11.2 GB");
        let paused = Consumer { frozen: true, fence: Fence::Paused, ..held.clone() };
        assert_eq!(consumer_words(&paused, "x"), "paused before the fence · x · cargo test · 11.2 GB · paused");
        assert_eq!(consumer_words(&Consumer { fence: Fence::Spared, ..held }, "x"), "runs on to the fence · x · cargo test · 11.2 GB");
    }
    #[test]
    fn the_codex_daemon_in_the_work_slice_is_named_as_such_not_as_no_session() {
        let daemon = Consumer { session: None, command: "codex app-server --listen".into(), ..consumer(rustam_proto::names::CODEX_DAEMON_UNIT, "-", 2.0) };
        let none = |_: &str| None;
        assert_eq!(whose(&daemon, &none).as_deref(), Some("Codex daemon"));
        assert_eq!(whose(&Consumer { unit: "rustam-other.service".into(), ..daemon.clone() }, &none), None, "another unit of no session stays nameless");
        assert_eq!(whose(&consumer("u", "s1", 1.0), &|_| Some("Fix build".into())).as_deref(), Some("Fix build"));
        // Paused before the fence, the strip says whose it is too.
        let mut m = owner(Budget { current: (26.0 * GB) as u64, held: 1, frozen: 1, ..Budget::default() }, 24.5, 27.6);
        m.set_consumers(vec![Consumer { frozen: true, fence: Fence::Paused, ..daemon }]);
        assert!(words(&m).unwrap().starts_with("«Codex daemon» paused: "), "{:?}", words(&m));
    }
    #[test]
    fn a_child_paused_before_the_fence_is_said_plainly_with_resume_and_stop_first() {
        let mut m = owner(Budget { current: (26.0 * GB) as u64, held: 1, frozen: 1, ..Budget::default() }, 24.5, 27.6);
        m.set_consumers(vec![Consumer { cap: Some((19.0 * GB) as u64), frozen: true, fence: Fence::Paused, ..consumer("u", "s1", 20.0) }]);
        assert_eq!(words(&m).unwrap(), "«s1» paused: rustam memory almost full · cargo test — Resume lets it grow until the kernel kills it at 27.6 GB; Stop ends it");
        assert!(words_named(&m, &|id| (id == "s1").then(|| "Fix build".to_owned())).unwrap().starts_with("«Fix build» paused: rustam memory almost full · cargo test — "), "the session by its name");
        let acts: Vec<Do> = buttons(&m).into_iter().map(|(act, _, _)| act).collect();
        assert_eq!(&acts[..2], &[Do::FenceResume, Do::FenceStop]);
        // Resumed (not frozen any more): back to the budget's words, no fence buttons.
        m.set_consumers(vec![Consumer { cap: Some((19.0 * GB) as u64), fence: Fence::Spared, ..consumer("u", "s1", 20.0) }]);
        assert!(words(&m).unwrap().starts_with("Memory budget reached"));
        assert!(words(&m).unwrap().ends_with("— cargo test runs on to the fence (27.6 GB): there the kernel stops it"), "{:?}", words(&m));
        assert!(!buttons(&m).iter().any(|(act, _, _)| *act == Do::FenceResume));
    }
    #[test]
    fn the_sample_holds_its_largest_first() {
        let list = stand_consumers(&["a".into()], 2, 0);
        assert_eq!(list.iter().map(|c| c.cap.is_some()).collect::<Vec<_>>(), [true, true, false, false]);
        assert!(stand_consumers(&["a".into()], 0, 0).iter().all(|c| c.cap.is_none()));
    }
    #[test]
    fn the_steps_parse() {
        let Some(Ok(Step::State(s, b))) = parse_step("budget-state 24.1 24.5 3.0 40 kills=2") else { panic!() };
        assert_eq!((gb(s.current), gb(s.high.unwrap()), gb(s.swap), s.stall_pct, s.oom_kills, s.held, gb(b)), ("24.1".into(), "24.5".into(), "3.0".into(), 40.0, 2, 0, "24.5".into()), "without budget= B is the high argument");
        let Some(Ok(Step::State(s, b))) = parse_step("budget-state 24.1 30 3.0 40 held=2 budget=20 kills=1") else { panic!() };
        assert_eq!((s.held, s.oom_kills, gb(b), gb(s.high.unwrap())), (2, 1, "20.0".into(), "30.0".into()));
        assert!(matches!(parse_step("budget-state 1 2 held=x"), Some(Err(_))));
        assert!(matches!(parse_step("budget-list"), Some(Ok(Step::Do(Do::List)))));
        assert!(matches!(parse_step("budget-pause 1"), Some(Ok(Step::Do(Do::Pause(1))))));
        assert!(matches!(parse_step("budget-stop x"), Some(Err(_))));
        assert!(matches!(parse_step("budget-raise 1"), Some(Err(_))));
        assert!(matches!(parse_step("budget-state 1"), Some(Err(_))));
        assert!(parse_step("wait 5").is_none());
    }
    #[test]
    fn a_process_says_what_it_holds() {
        assert_eq!(process_suffix(((3.2 * GB) as u64, 0)), " · 3.2 GB");
        assert_eq!(process_suffix(((3.2 * GB) as u64, (1.1 * GB) as u64)), " · 3.2 GB · swap 1.1 GB");
    }
    #[test]
    fn the_keys_find_their_acts() {
        assert_eq!(Do::of_key(Do::Pause(1).key(), 2), Some(Do::Pause(1)));
        assert_eq!(Do::of_key(Do::Stop(2).key(), 2), None, "no such consumer");
        assert_eq!(Do::of_key(Do::Raise.key(), 0), Some(Do::Raise));
    }
}
