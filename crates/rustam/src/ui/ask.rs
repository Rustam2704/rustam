//! The questions panel: the sets of questions a program in a session (Claude Code) asks the owner with `rustam-ctl ask`,
//! shown in a third column right of the terminal, answered there and sent back into the session.
//!
//! Who owns what:
//! - a set: its file `<ask root>/<session>/<id>.json`, written once by `rustam-ctl` (`rustam_data::ask`); the window only
//!   reads it, and learns of a new one from its inotify watch (`AskWatch`): an event, never a look on a timer;
//! - the owner's draft (the marks and the texts): `Questions.sets` while the window runs, and the file `<id>.answers.json`
//!   beside the set, written by the window alone at the events of leaving — a field left, a mark changed, the panel
//!   closed, another session shown, the window leaving — and read when the set is first read;
//! - the life of a set is the window's: sent and taken by the session, or dismissed, both files go; the session's unit
//!   gone (its `Removed`, or not among the live units at the start), its folder goes;
//! - whether the panel shows for a session is derived, never stored: while the session has a set the owner has not
//!   closed the panel for (`Questions.closed`). A new set is one he has not closed it for, so it opens the panel;
//! - what has the keyboard in the panel: `Questions.focus`, which counts only while the terminal does not have it
//!   (`Ui::ask_keys`); a click in the terminal gives the keyboard back to it, a click in the panel takes it.
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;
use calloop::LoopHandle;
use rustam_data::ask::{self as store, Answer, AskChange, AskSet, AskWatch, Draft};
use rustam_tree::{Align, Behave, Cursor, Edges, Fills, Flex, Key, Kind, Leaf, Node, ScrollAxis, ScrollSpec, Stroke};
use super::Ui;
use super::lines::LinesField;
use super::text::TextMeasure;
use super::widgets::{ACCENT, CHOICE_BG, HOVER, MUTED, PRESSED, TEXT, fill, fixed, icon_button, panel, text, text_button};
use crate::app::{Board, Content, Cx, Pasted};
use crate::wl::Win;
use crate::wl::input::InputEvent;

mod voice;

/// The panel's width when the owner has not set one (logical points), and the least it is made.
pub const WIDTH: f32 = 380.0;
pub const MIN_WIDTH: f32 = 240.0;
/// The least the work area keeps beside the panel: the bar over the terminal with its name, the questions' button and its
/// own buttons (a narrower work area pushed them, and the panel after them, past the window's edge).
pub const WORK_LEAST: f32 = 440.0;
const PAD: f32 = 10.0;
const CARD_PAD: f32 = 10.0;
const SIZE: f32 = 13.0;
const HINT: &str = "Your answer or comment";

pub fn panel_key() -> Key { Key::from_text("ask-panel") }
pub fn divider_key() -> Key { Key::from_text("ask-divider") }
pub fn button_key() -> Key { Key::from_text("ask-button") }
fn close_key() -> Key { Key::from_text("ask-close") }
pub fn scroll_key() -> Key { Key::from_text("ask-scroll") }
fn set_key(id: &str) -> Key { Key::from_text("ask-set").child_text(id) }
fn question_key(id: &str, q: usize) -> Key { set_key(id).child_number(q as u64) }
fn details_key(id: &str, q: usize) -> Key { question_key(id, q).child_text("details") }
fn option_key(id: &str, q: usize, o: usize) -> Key { question_key(id, q).child_text("option").child_number(o as u64) }
pub fn field_key(id: &str, q: usize) -> Key { question_key(id, q).child_text("field") }
fn send_key(id: &str) -> Key { set_key(id).child_text("send") }
fn dismiss_key(id: &str) -> Key { set_key(id).child_text("dismiss") }

/// One question as the owner answers it: the marks of its options, the field, whether its details are shown.
struct Card { chosen: Vec<bool>, field: LinesField, details: bool }
/// A set in the panel: the set as its file has it, the owner's answers, whether they changed since the draft was written,
/// and the number of the paste that carries them while the session has not answered it.
struct Shown { set: AskSet, cards: Vec<Card>, dirty: bool, sending: Option<u64> }
impl Shown {
    fn new(set: AskSet, draft: Draft) -> Self {
        let cards = set.questions.iter().enumerate().map(|(k, q)| {
            let answer = draft.answers.get(k).cloned().unwrap_or_default();
            let mut chosen = vec![false; q.options.len()];
            for i in answer.chosen { if let Some(on) = chosen.get_mut(i) { *on = true; } }
            // One choice: the first mark of the file holds.
            if !q.multi && let Some(first) = chosen.iter().position(|on| *on) { for (i, on) in chosen.iter_mut().enumerate() { *on = i == first; } }
            Card { chosen, field: LinesField::new(&answer.text), details: false }
        }).collect();
        Self { set, cards, dirty: false, sending: None }
    }
    fn draft(&self) -> Draft {
        Draft { answers: self.cards.iter().map(|c| Answer { chosen: c.chosen.iter().enumerate().filter(|(_, on)| **on).map(|(i, _)| i).collect(), text: c.field.text() }).collect() }
    }
    /// A mark of option `o` of question `q`: several may be marked in a `multi` question, else one (a second press takes it off).
    fn choose(&mut self, q: usize, o: usize) {
        let multi = self.set.questions.get(q).is_some_and(|q| q.multi);
        let Some(card) = self.cards.get_mut(q) else { return };
        if o >= card.chosen.len() { return; }
        let was = card.chosen[o];
        if !multi { card.chosen.iter_mut().for_each(|on| *on = false); }
        card.chosen[o] = !was;
        self.dirty = true;
    }
}

/// What has the keyboard in the panel: (set, question[, option]) by their places in the shown session's list.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot { Details(usize, usize), Choice(usize, usize, usize), Field(usize, usize), Send(usize), Dismiss(usize) }
impl Spot {
    fn set(self) -> usize { match self { Spot::Details(s, _) | Spot::Choice(s, _, _) | Spot::Field(s, _) | Spot::Send(s) | Spot::Dismiss(s) => s } }
}

#[derive(Default)]
pub struct Questions {
    /// `<state>/rustam/ask`; none in the sample and in tests that do not give one: no sets then.
    root: Option<PathBuf>,
    /// The sets of each session, in the order of their ids (time).
    sets: BTreeMap<String, Vec<Shown>>,
    /// (session, set id) the owner closed the panel for.
    closed: BTreeSet<(String, String)>,
    focus: Option<Spot>,
    /// The session whose sets the panel showed at the last rebuild: its drafts are written when another one is shown.
    shown: Option<String>,
    inbox: Rc<RefCell<Vec<AskChange>>>,
    watch: Option<AskWatch<'static, Win>>,
    /// The divider in the hand: the panel's width and the pointer's x when it was taken.
    drag: Option<(f32, i32)>,
    /// Dictation into the answer fields (Space held in a field).
    voice: voice::Voice,
}
impl Questions {
    pub fn set_root(&mut self, root: Option<PathBuf>) { self.root = root; }
    /// Read the session's sets again: the ones already shown keep the owner's answers, new ones come with their drafts,
    /// gone ones go. The ids of the new ones.
    fn reread(&mut self, session: &str) -> Vec<String> {
        let Some(root) = self.root.clone() else { return Vec::new() };
        let (fresh, bad) = store::read_sets(&root, session);
        for line in bad { eprintln!("rustam: questions: skipped {line}"); }
        let mut old = self.sets.remove(session).unwrap_or_default();
        let mut news = Vec::new();
        let mut list = Vec::with_capacity(fresh.len());
        for set in fresh {
            match old.iter().position(|s| s.set.id == set.id) {
                Some(k) => list.push(old.swap_remove(k)),
                None => {
                    news.push(set.id.clone());
                    let draft = store::read_draft(&root, session, &set.id);
                    list.push(Shown::new(set, draft));
                }
            }
        }
        self.closed.retain(|(s, id)| s != session || list.iter().any(|x| x.set.id == *id));
        if !list.is_empty() { self.sets.insert(session.to_owned(), list); }
        news
    }
    /// Every session folder of the root (at the start, and after a lost queue of the watch).
    fn reread_all(&mut self) -> Vec<(String, Vec<String>)> {
        let Some(root) = self.root.clone() else { return Vec::new() };
        let mut names: BTreeSet<String> = store::sessions(&root).into_iter().collect();
        names.extend(self.sets.keys().cloned());
        names.into_iter().map(|s| { let news = self.reread(&s); (s, news) }).collect()
    }
    fn list(&self, session: &str) -> &[Shown] { self.sets.get(session).map_or(&[], Vec::as_slice) }
    /// The number of questions the session's sets hold.
    pub fn count(&self, session: &str) -> usize { self.list(session).iter().map(|s| s.set.questions.len()).sum() }
    /// The panel shows for the session: it has a set the owner did not close the panel for.
    pub fn open_for(&self, session: &str) -> bool { self.list(session).iter().any(|s| !self.closed.contains(&(session.to_owned(), s.set.id.clone()))) }
    /// The panel's button: closed for every set the session has now, or open again.
    fn toggle(&mut self, session: &str) {
        let ids: Vec<(String, String)> = self.list(session).iter().map(|s| (session.to_owned(), s.set.id.clone())).collect();
        if self.open_for(session) { self.save(session); self.closed.extend(ids); self.focus = None; } else { for id in ids { self.closed.remove(&id); } }
    }
    /// The drafts of the session's sets that changed go to their files.
    fn save(&mut self, session: &str) {
        let Some(root) = self.root.clone() else { return };
        for shown in self.sets.get_mut(session).into_iter().flatten().filter(|s| s.dirty) {
            match store::write_draft(&root, session, &shown.set.id, &shown.draft()) {
                Ok(()) => shown.dirty = false,
                Err(e) => eprintln!("rustam: questions: draft of {session}/{}: {e}", shown.set.id),
            }
        }
    }
    fn save_all(&mut self) { let names: Vec<String> = self.sets.keys().cloned().collect(); for s in names { self.save(&s); } }
    /// The set is over (sent and taken, or dismissed): both its files go.
    fn finish(&mut self, session: &str, id: &str) {
        if let Some(root) = &self.root && let Err(e) = store::remove_set(root, session, id) { eprintln!("rustam: questions: remove {session}/{id}: {e}"); }
        if let Some(list) = self.sets.get_mut(session) { list.retain(|s| s.set.id != id); if list.is_empty() { self.sets.remove(session); } }
        self.closed.remove(&(session.to_owned(), id.to_owned()));
        if self.shown.as_deref() == Some(session) { self.focus = None; }
    }
    /// The session's unit is gone: its folder goes with what is in it.
    fn forget(&mut self, session: &str) {
        if let Some(root) = &self.root && let Err(e) = store::remove_session(root, session) { eprintln!("rustam: questions: remove {session}: {e}"); }
        self.sets.remove(session);
        self.closed.retain(|(s, _)| s != session);
        if self.shown.as_deref() == Some(session) { self.focus = None; }
    }
    /// The places of the panel in the order Tab walks them, for the session's sets.
    fn spots(&self, session: &str) -> Vec<Spot> {
        let mut out = Vec::new();
        for (k, shown) in self.list(session).iter().enumerate() {
            for (q, question) in shown.set.questions.iter().enumerate() {
                if question.details.as_deref().is_some_and(|d| !d.trim().is_empty()) { out.push(Spot::Details(k, q)); }
                out.extend((0..question.options.len()).map(|o| Spot::Choice(k, q, o)));
                out.push(Spot::Field(k, q));
            }
            out.push(Spot::Send(k));
            out.push(Spot::Dismiss(k));
        }
        out
    }
    fn card_mut(&mut self, session: &str, k: usize, q: usize) -> Option<&mut Card> { self.sets.get_mut(session)?.get_mut(k)?.cards.get_mut(q) }
    fn shown_mut(&mut self, session: &str, k: usize) -> Option<&mut Shown> { self.sets.get_mut(session)?.get_mut(k) }
    /// The field of the session's lists under these keys of a hit, as (set, question).
    fn field_in(&self, session: &str, hits: &[Key]) -> Option<(usize, usize)> {
        self.list(session).iter().enumerate().find_map(|(k, s)| (0..s.cards.len()).find(|q| hits.contains(&field_key(&s.set.id, *q))).map(|q| (k, q)))
    }
    /// What a key of the panel stands for.
    fn spot_of(&self, session: &str, key: Key) -> Option<Spot> {
        for (k, s) in self.list(session).iter().enumerate() {
            let id = &s.set.id;
            if key == send_key(id) { return Some(Spot::Send(k)); }
            if key == dismiss_key(id) { return Some(Spot::Dismiss(k)); }
            for (q, question) in s.set.questions.iter().enumerate() {
                if key == details_key(id, q) { return Some(Spot::Details(k, q)); }
                if key == field_key(id, q) { return Some(Spot::Field(k, q)); }
                if let Some(o) = (0..question.options.len()).find(|o| key == option_key(id, q, *o)) { return Some(Spot::Choice(k, q, o)); }
            }
        }
        None
    }
}

/// A plain text that wraps to the width of its column.
fn wrapped(key: Key, value: impl Into<String>, color: rustam_tree::Color, size: f32) -> Node {
    let mut n = text(key, value, color, size, false);
    if let Kind::Leaf(Leaf::Text(spec)) = &mut n.kind { spec.wrap = true; }
    n.size.w = fill();
    n
}
/// The ring of the place that has the keyboard.
fn ring(node: &mut Node, on: bool) { if on { node.style.stroke = Some(Stroke { color: ACCENT, width: 2.0 }); } }
fn click_row(key: Key) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill();
    n.flex = Flex { gap: 6.0, align: Align::Start, ..Flex::default() };
    n.style.padding = Edges { left: 4.0, top: 3.0, right: 4.0, bottom: 3.0 };
    n.style.radius = 4.0;
    n.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(HOVER), pressed: Some(PRESSED), disabled: None, selected: None });
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, ..Behave::default() };
    n
}
/// The button over the terminal: the number of the shown session's questions; it opens and closes the panel.
pub fn button(count: usize, open: bool) -> Node {
    let label = format!("Questions {count}");
    let mut n = icon_button(button_key(), &label);
    n.size.w = rustam_tree::AxisRule { rule: rustam_tree::SizeRule::Content, min: None, max: None };
    n.size.h = fixed(22.0);
    n.style.padding = Edges { left: 8.0, top: 0.0, right: 8.0, bottom: 0.0 };
    n.style.fill = Some(Fills { normal: if open { super::widgets::SELECTED } else { rustam_tree::Color { r: 0x0b, g: 0x4a, b: 0x68, a: 255 } }, hover: Some(super::widgets::CHOSEN_HOVER), pressed: Some(PRESSED), disabled: None, selected: None });
    n.behave.tooltip = Some(if open { "Hide the questions" } else { "Show the questions" }.into());
    if let Some(label) = n.children.first_mut() && let Kind::Leaf(Leaf::Text(spec)) = &mut label.kind { for s in &mut spec.spans { s.color = TEXT; s.size = 12.0; } }
    n
}
/// The mark of a session row whose session waits for answers: the number of its questions on an accent plate.
pub fn row_badge(key: Key, count: usize) -> Node {
    let mut n = Node::new(key.child_text("ask"), Kind::Row);
    n.size.w = rustam_tree::AxisRule { rule: rustam_tree::SizeRule::Content, min: Some(18.0), max: None };
    n.size.h = fixed(18.0);
    n.flex = Flex { align: Align::Center, justify: rustam_tree::Justify::Center, ..Flex::default() };
    n.style.padding = Edges { left: 4.0, top: 0.0, right: 4.0, bottom: 0.0 };
    n.style.radius = 9.0;
    n.style.fill = Some(Fills { normal: ACCENT, hover: None, pressed: None, disabled: None, selected: None });
    n.children.push(text(key.child_text("ask-count"), format!("?{count}"), rustam_tree::Color { r: 0, g: 0, b: 0, a: 255 }, 11.0, false));
    n
}
/// The row with the badge put before its right column (the dot or the time), or at its end in the rail.
pub fn with_row_badge(mut row: Node, count: usize) -> Node {
    if count == 0 { return row; }
    let badge = row_badge(row.key, count);
    let at = row.children.iter().position(|c| c.key == row.key.child_text("right")).unwrap_or(row.children.len());
    row.children.insert(at, badge);
    row
}

impl Questions {
    /// The panel of the session's sets, `width` logical points wide; `focus`: the place with the keyboard, when the panel has it.
    fn panel(&self, session: &str, width: f32, focus: Option<Spot>) -> Node {
        let mut head = Node::new(Key::from_text("ask-head"), Kind::Row);
        head.size.w = fill(); head.size.h = fixed(40.0);
        head.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
        head.style.padding = Edges { left: PAD + 2.0, top: 0.0, right: 4.0, bottom: 0.0 };
        head.children.push(text(Key::from_text("ask-title"), "Questions", TEXT, 14.0, true));
        let mut close = icon_button(close_key(), "×");
        close.behave.tooltip = Some("Hide the questions".into());
        head.children.push(close);
        let mut content = Node::new(Key::from_text("ask-content"), Kind::Col);
        content.size.w = fill();
        content.flex.gap = 10.0;
        content.style.padding = Edges { left: PAD, top: 0.0, right: PAD, bottom: PAD };
        let mut number = 0;
        for (k, shown) in self.list(session).iter().enumerate() {
            let id = &shown.set.id;
            let mut block = Node::new(set_key(id), Kind::Col);
            block.size.w = fill(); block.flex.gap = 8.0;
            if let Some(title) = shown.set.title.as_deref().filter(|t| !t.trim().is_empty()) { block.children.push(wrapped(set_key(id).child_text("title"), title, ACCENT, 14.0)); }
            for (q, question) in shown.set.questions.iter().enumerate() {
                number += 1;
                let card = &shown.cards[q];
                let mut node = Node::new(question_key(id, q), Kind::Col);
                node.size.w = fill(); node.flex.gap = 6.0;
                node.style.padding = Edges { left: CARD_PAD, top: CARD_PAD, right: CARD_PAD, bottom: CARD_PAD };
                node.style.radius = 6.0;
                node.style.fill = Some(Fills { normal: CHOICE_BG, hover: None, pressed: None, disabled: None, selected: None });
                node.children.push(wrapped(question_key(id, q).child_text("short"), format!("{number}. {}", question.short), TEXT, SIZE));
                if let Some(details) = question.details.as_deref().filter(|d| !d.trim().is_empty()) {
                    let mut toggle = click_row(details_key(id, q));
                    toggle.children.push(text(details_key(id, q).child_text("label"), if card.details { "▾ Details" } else { "▸ Details" }, ACCENT, 12.0, false));
                    ring(&mut toggle, focus == Some(Spot::Details(k, q)));
                    node.children.push(toggle);
                    if card.details { node.children.push(wrapped(details_key(id, q).child_text("text"), details, MUTED, 12.0)); }
                }
                for (o, option) in question.options.iter().enumerate() {
                    let mut row = click_row(option_key(id, q, o));
                    let glyph = match (question.multi, card.chosen[o]) { (true, true) => "☑", (true, false) => "☐", (false, true) => "●", (false, false) => "○" };
                    let mut mark = text(option_key(id, q, o).child_text("mark"), glyph, ACCENT, 14.0, false);
                    mark.size.w = fixed(16.0);
                    row.children.push(mark);
                    row.children.push(wrapped(option_key(id, q, o).child_text("label"), option, TEXT, SIZE));
                    ring(&mut row, focus == Some(Spot::Choice(k, q, o)));
                    node.children.push(row);
                }
                node.children.push(card.field.node(field_key(id, q), focus == Some(Spot::Field(k, q)), HINT, SIZE));
                block.children.push(node);
            }
            let mut buttons = Node::new(set_key(id).child_text("buttons"), Kind::Row);
            buttons.size.w = fill(); buttons.flex.gap = 8.0;
            let mut send = text_button(send_key(id), if shown.sending.is_some() { "Sending…" } else { "Send" });
            send.size.w = fixed(110.0); send.size.h = fixed(32.0);
            send.behave.tooltip = Some("Send the answers to the session (Ctrl+Enter)".into());
            send.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0x0b, g: 0x4a, b: 0x68, a: 255 }, hover: Some(super::widgets::CHOSEN_HOVER), pressed: Some(PRESSED), disabled: None, selected: None });
            ring(&mut send, focus == Some(Spot::Send(k)));
            let mut dismiss = text_button(dismiss_key(id), "Dismiss");
            dismiss.size.w = fixed(110.0); dismiss.size.h = fixed(32.0);
            dismiss.behave.tooltip = Some("Drop these questions without an answer".into());
            ring(&mut dismiss, focus == Some(Spot::Dismiss(k)));
            buttons.children.push(if shown.sending.is_some() { super::view::dimmed(send) } else { send });
            buttons.children.push(dismiss);
            block.children.push(buttons);
            content.children.push(block);
        }
        let mut scroll = Node::new(scroll_key(), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
        scroll.size.w = fill(); scroll.size.h = fill();
        scroll.children.push(content);
        panel(panel_key(), Some(width), vec![head, scroll])
    }
}

/// The steps of `--script` for the panel. Sets and questions are counted from 0 in the shown session's panel.
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// `ask-toggle`: the button over the terminal.
    Toggle,
    /// `ask-details S Q`: a question's details open or close.
    Details(usize, usize),
    /// `ask-choose S Q O`: an option is marked or unmarked.
    Choose(usize, usize, usize),
    /// `ask-type S Q TEXT`: the field takes the keyboard and TEXT is typed at its caret (`\n` a new line).
    Type(usize, usize, String),
    /// `ask-send S`, `ask-dismiss S`.
    Send(usize),
    Dismiss(usize),
}
pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let part = part.trim();
    let (word, rest) = part.split_once(' ').map_or((part, ""), |(w, r)| (w, r.trim()));
    let numbers = |n: usize| -> Result<Vec<usize>, String> {
        let got: Vec<&str> = rest.split_whitespace().collect();
        if got.len() != n { return Err(format!("{word}: {n} numbers expected")); }
        got.iter().map(|g| g.parse::<usize>().map_err(|_| format!("{word}: not a number: {g}"))).collect()
    };
    Some(match word {
        "ask-toggle" => Ok(Step::Toggle),
        "ask-details" => numbers(2).map(|n| Step::Details(n[0], n[1])),
        "ask-choose" => numbers(3).map(|n| Step::Choose(n[0], n[1], n[2])),
        "ask-send" => numbers(1).map(|n| Step::Send(n[0])),
        "ask-dismiss" => numbers(1).map(|n| Step::Dismiss(n[0])),
        "ask-type" => {
            let mut parts = rest.splitn(3, ' ');
            match (parts.next().and_then(|s| s.parse().ok()), parts.next().and_then(|q| q.parse().ok()), parts.next()) {
                (Some(s), Some(q), Some(t)) => Ok(Step::Type(s, q, t.replace("\\n", "\n"))),
                _ => Err("ask-type: S Q TEXT expected".into()),
            }
        }
        _ => return None,
    })
}

impl Ui {
    /// The session whose terminal the work area shows live: the one the panel is for.
    fn ask_session(&self) -> Option<String> { super::view::selected_terminal(&self.model, &self.state).map(str::to_owned) }
    /// Where the sets are (`<state>/rustam/ask`, from `main`); without it the window has no questions.
    pub fn set_ask_root(&mut self, root: Option<PathBuf>) { self.questions.set_root(root); }
    /// The panel has the keyboard: a place of it is chosen and nothing else holds the keys.
    pub(super) fn ask_keys(&self) -> bool { self.questions.focus.is_some() && !self.focus_term && self.state.ask_open && self.dialog.is_none() && !self.search.focused }
    /// Join the loop: the root is made, watched, and read once.
    pub(super) fn ask_attach(&mut self, handle: &LoopHandle<'static, Win>) {
        self.questions.voice.attach(handle);
        let Some(root) = self.questions.root.clone() else { return };
        if let Err(e) = std::fs::create_dir_all(&root) { eprintln!("rustam: questions: {}: {e}", root.display()); return; }
        let inbox = self.questions.inbox.clone();
        match AskWatch::new(handle, &root, move |change| inbox.borrow_mut().push(change)) {
            Ok(watch) => self.questions.watch = Some(watch),
            Err(e) => eprintln!("rustam: questions: watch: {e}"),
        }
        self.questions.reread_all();
    }
    /// What the watch said since the loop last woke: the sessions named are read again. A new set for the shown session
    /// opens the panel (it is one the owner has not closed it for); one for another session says so in a toast whose
    /// button shows that session.
    pub(super) fn take_questions(&mut self, cx: &mut Cx) {
        let changes = std::mem::take(&mut *self.questions.inbox.borrow_mut());
        if changes.is_empty() { return; }
        let mut news = Vec::new();
        for change in changes {
            match change {
                AskChange::Session(s) => { let n = self.questions.reread(&s); news.push((s, n)); }
                AskChange::All => news.extend(self.questions.reread_all()),
            }
        }
        let shown = self.ask_session();
        for (session, ids) in news.into_iter().filter(|(_, ids)| !ids.is_empty()) {
            if shown.as_deref() == Some(session.as_str()) { continue; }
            let count: usize = self.questions.list(&session).iter().filter(|s| ids.contains(&s.set.id)).map(|s| s.set.questions.len()).sum();
            let row = self.model.sessions.iter().find(|r| r.terminal.as_deref() == Some(session.as_str())).map(|r| (r.id, r.name.clone()));
            let name = row.as_ref().map_or(session.clone(), |(_, n)| n.clone());
            let what = if count == 1 { "1 question".to_owned() } else { format!("{count} questions") };
            let button = row.map(|(id, _)| super::toast::ToastButton { label: "Show".into(), action: Box::new(move |ui: &mut Ui, cx: &mut Cx| { ui.choose_session(id, cx); }) });
            self.toast_button_with(format!("{what} from {name}"), false, button, cx);
        }
        self.rebuild(cx);
    }
    /// Before each layout: the view's copy of what the panel shows (the counts of the rows, whether the panel stands), the
    /// drafts of the session that is no longer shown written, and the fields measured for the panel's width.
    pub(super) fn ask_prepare(&mut self, cx: &mut Cx) {
        self.state.asks = self.questions.sets.keys().map(|s| (s.clone(), self.questions.count(s))).collect();
        let session = self.ask_session();
        if session != self.questions.shown {
            if let Some(old) = self.questions.shown.take() { self.questions.save(&old); }
            self.voice_cancel();
            self.questions.focus = None;
            self.questions.shown = session.clone();
        }
        self.state.ask_open = session.as_deref().is_some_and(|s| self.questions.open_for(s));
        let Some(session) = session.filter(|_| self.state.ask_open) else { return };
        let scale = self.state.scale120;
        let inner = self.state.shown_ask() - 2.0 * PAD - 2.0 * CARD_PAD - 2.0 * super::lines::PAD_X;
        let width = rustam_tree::logical_px(inner.max(20.0), scale);
        let measure = TextMeasure::new(cx, &self.measures);
        let scroll = &mut self.state.tree.scroll;
        for shown in self.questions.sets.get_mut(&session).into_iter().flatten() {
            for (q, card) in shown.cards.iter_mut().enumerate() { card.field.fit(field_key(&shown.set.id, q), width, scale, SIZE, scroll, &measure); }
        }
    }
    /// The panel and the button over the terminal, for the view.
    pub(super) fn ask_parts(&self) -> (Option<Node>, Option<Node>) {
        let Some(session) = self.questions.shown.as_deref() else { return (None, None) };
        let count = self.questions.count(session);
        if count == 0 { return (None, None); }
        let open = self.state.ask_open;
        let focus = self.questions.focus.filter(|_| self.ask_keys());
        (open.then(|| self.questions.panel(session, self.state.shown_ask(), focus)), Some(button(count, open)))
    }
    /// The input method's box at the caret of the field that has the keyboard.
    pub(super) fn ask_ime(&mut self, cx: &mut Cx) {
        if !self.ask_keys() { return; }
        let (Some(Spot::Field(k, q)), Some(session)) = (self.questions.focus, self.questions.shown.clone()) else { return };
        let Some(id) = self.questions.list(&session).get(k).map(|s| s.set.id.clone()) else { return };
        let Some(card) = self.questions.card_mut(&session, k, q) else { return };
        if let Some(area) = card.field.ime_area(&self.root, &self.laid, field_key(&id, q), self.state.scale120, cx) { cx.ime(Some(area)); }
    }
    /// The place with the keyboard moves to `spot`; leaving a field writes the drafts.
    fn ask_focus(&mut self, spot: Option<Spot>) {
        let left_field = matches!(self.questions.focus, Some(Spot::Field(..))) && self.questions.focus != spot;
        if left_field && let Some(s) = self.questions.shown.clone() { self.questions.save(&s); }
        if self.questions.focus != spot { self.voice_cancel(); }
        self.questions.focus = spot;
        if spot.is_some() { self.focus_term = false; }
    }
    /// The keyboard goes back to the terminal (Esc, the panel closed, the last set gone); the panel stays as it is.
    fn ask_to_terminal(&mut self) {
        self.ask_focus(None);
        if self.pane.is_some() { self.focus_term = true; }
    }
    fn ask_toggle(&mut self) -> bool {
        let Some(session) = self.questions.shown.clone() else { return false };
        if self.questions.count(&session) == 0 { return false; }
        let was_open = self.questions.open_for(&session);
        self.questions.toggle(&session);
        if was_open { self.ask_to_terminal(); }
        true
    }
    /// Press or toggle the place: a mark, the details, Send, Dismiss; a field takes the keyboard.
    fn ask_activate(&mut self, spot: Spot, cx: &mut Cx) -> bool {
        let Some(session) = self.questions.shown.clone() else { return false };
        match spot {
            Spot::Choice(k, q, o) => {
                self.ask_focus(Some(spot));
                if let Some(shown) = self.questions.shown_mut(&session, k) { shown.choose(q, o); }
                self.questions.save(&session);
            }
            Spot::Details(k, q) => { self.ask_focus(Some(spot)); if let Some(card) = self.questions.card_mut(&session, k, q) { card.details = !card.details; } }
            Spot::Field(..) => self.ask_focus(Some(spot)),
            Spot::Send(k) => return self.ask_send(k, cx),
            Spot::Dismiss(k) => {
                let Some(id) = self.questions.list(&session).get(k).map(|s| s.set.id.clone()) else { return false };
                self.questions.finish(&session, &id);
                if self.questions.count(&session) == 0 { self.ask_to_terminal(); }
            }
        }
        true
    }
    /// "Send": the answers of the set as one text into the session. Claude Code takes it in its input box as a paste the
    /// session makes (`Paste`, the path of the window's other texts), and Enter sends it once the session says it went in
    /// (`ask_pasted`); a refusal is the session's reason in a toast, the set and its draft stay. Any other program (a
    /// shell, Codex) gets it as a paste at its prompt through the terminal, with nothing pressed, and the set is done.
    fn ask_send(&mut self, k: usize, cx: &mut Cx) -> bool {
        let Some(session) = self.questions.shown.clone() else { return false };
        let Some(shown) = self.questions.list(&session).get(k).filter(|s| s.sending.is_none()) else { return false };
        let (id, text) = (shown.set.id.clone(), store::answer_text(&shown.set, &shown.draft()));
        self.questions.save(&session);
        let row = self.model.sessions.iter().find(|r| r.terminal.as_deref() == Some(session.as_str()));
        let name = row.map_or(session.clone(), |r| r.name.clone());
        if row.is_some_and(|r| r.claude.is_some()) {
            match self.paste_to(&session, &name, text, false) {
                Ok(ask) => if let Some(shown) = self.questions.shown_mut(&session, k) { shown.sending = Some(ask); },
                Err(why) => self.toast_error(why, cx),
            }
            return true;
        }
        let pasted = self.pane.as_ref().is_some_and(|o| o.session == session)
            && self.with_pane(cx, |pane, cx| pane.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text(text) }, cx)).is_some();
        if !pasted { self.toast_error(format!("Not sent: the terminal of {name} is not shown"), cx); return true; }
        self.questions.finish(&session, &id);
        if self.questions.count(&session) == 0 { self.ask_to_terminal(); }
        true
    }
    /// The session's answer to a paste: the set it carried is done when it went in (Enter sends it in Claude Code's box),
    /// and waits as it was when it was refused (`paste_answered` says why).
    pub(super) fn ask_pasted(&mut self, session: &str, answer: &rustam_proto::Pasted, cx: &mut Cx) {
        let Some(k) = self.questions.list(session).iter().position(|s| s.sending == Some(answer.id)) else { return };
        if answer.refused.is_some() {
            if let Some(shown) = self.questions.shown_mut(session, k) { shown.sending = None; }
            self.rebuild(cx);
            return;
        }
        if self.pane.as_ref().is_some_and(|o| o.session == session) { self.with_pane(cx, |pane, cx| pane.press_enter(cx)); }
        let id = self.questions.list(session)[k].set.id.clone();
        self.questions.finish(session, &id);
        if self.questions.shown.as_deref() == Some(session) && self.questions.count(session) == 0 { self.ask_to_terminal(); }
        self.rebuild(cx);
    }
    /// The session's unit went: its sets go with its folder.
    pub(super) fn ask_session_gone(&mut self, session: &str) { self.questions.forget(session); }
    /// The live units at the start: the folders of the others go.
    pub(super) fn ask_live(&mut self, live: &[String]) {
        let Some(root) = self.questions.root.clone() else { return };
        for session in store::sessions(&root).into_iter().filter(|s| !live.contains(s)) { self.questions.forget(&session); }
    }
    /// The window leaves: every changed draft is written.
    pub(super) fn ask_flush(&mut self) { self.questions.save_all(); }
    /// A click on the panel or its button. `None`: not the panel's key.
    pub(super) fn ask_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        if key == button_key() || key == close_key() { return Some(self.ask_toggle()); }
        let session = self.questions.shown.clone()?;
        let spot = self.questions.spot_of(&session, key)?;
        Some(self.ask_activate(spot, cx))
    }
    /// The divider of the panel taken, moved, let go (`apply`): the panel is as wide as the pointer makes it, within what
    /// the work area leaves; the width is written when the drag ends.
    pub(super) fn ask_drag_start(&mut self, key: Key, x: i32) -> bool {
        if key != divider_key() { return false; }
        self.questions.drag = Some((self.state.shown_ask(), x));
        true
    }
    pub(super) fn ask_drag_move(&mut self, x: i32) -> bool {
        let Some((start, down)) = self.questions.drag else { return false };
        let dx = (x - down) as f32 * 120.0 / self.state.scale120.max(1) as f32;
        let width = (start - dx).clamp(MIN_WIDTH, self.state.widest_ask().max(MIN_WIDTH));
        if width == self.state.ask_width { return false; }
        self.state.ask_width = width;
        true
    }
    pub(super) fn ask_drag_end(&mut self) -> bool { self.questions.drag.take().is_some() }
    /// The panel's own input: the left button in a field (its caret, its selection), the keys and the text of the place
    /// with the keyboard. A press elsewhere in the window takes the keyboard from the panel. True when it was taken.
    pub(super) fn ask_event(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        let Some(session) = self.questions.shown.clone().filter(|_| self.state.ask_open) else { return false };
        let held = self.questions.focus.and_then(|spot| match spot { Spot::Field(k, q) => Some((k, q)), _ => None })
            .filter(|(k, q)| self.questions.list(&session).get(*k).and_then(|s| s.cards.get(*q)).is_some_and(|c| c.field.pointer.held()));
        if self.voice_event(&session, ev, cx) { return true; }
        match ev {
            InputEvent::PointerButton { x, y, button: 0x110..=0x112, pressed: true } => {
                let p = self.point(*x, *y);
                let hits = rustam_tree::hit(&self.laid, p);
                if !hits.contains(&panel_key()) {
                    if self.questions.focus.is_some() { self.ask_focus(None); self.rebuild(cx); }
                    return false;
                }
                self.focus_term = false;
                let Some((k, q)) = self.questions.field_in(&session, &hits) else { return false };
                self.ask_focus(Some(Spot::Field(k, q)));
                let id = self.questions.list(&session)[k].set.id.clone();
                let (now, shift, scale) = (cx.now(), self.fields.shift(), self.state.scale120);
                if let InputEvent::PointerButton { button: 0x110, .. } = ev && let Some(card) = self.questions.card_mut(&session, k, q) {
                    card.field.press(&self.root, &self.laid, field_key(&id, q), p, (*x, *y), now, shift, scale, cx);
                }
                self.rebuild(cx);
                false
            }
            InputEvent::PointerMove { x, y } if held.is_some() => {
                let (k, q) = held.unwrap_or_default();
                let id = self.questions.list(&session)[k].set.id.clone();
                let (p, scale) = (self.point(*x, *y), self.state.scale120);
                let moved = self.questions.card_mut(&session, k, q).is_some_and(|card| card.field.drag(&self.root, &self.laid, field_key(&id, q), p, scale, cx));
                if moved { self.rebuild(cx); }
                true
            }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if held.is_some() => {
                let (k, q) = held.unwrap_or_default();
                if let Some(text) = self.questions.card_mut(&session, k, q).and_then(|card| card.field.release()) { cx.copy(Board::Primary, text); }
                false
            }
            InputEvent::Key { keysym, unshifted, mods, text, pressed: true, .. } if self.ask_keys() => {
                let Some(spot) = self.questions.focus else { return false };
                let enter = matches!(keysym, 0xff0d | 0xff8d);
                if enter && mods.ctrl { self.ask_send(spot.set(), cx); self.rebuild(cx); return true; }
                match *keysym {
                    0xff09 | 0xfe20 if !mods.ctrl && !mods.alt => {
                        let spots = self.questions.spots(&session);
                        let back = *keysym == 0xfe20 || mods.shift;
                        let at = spots.iter().position(|s| *s == spot).unwrap_or(0) as i64;
                        let next = (at + if back { -1 } else { 1 }).rem_euclid(spots.len().max(1) as i64) as usize;
                        self.ask_focus(spots.get(next).copied());
                        self.rebuild(cx);
                        return true;
                    }
                    0xff1b => { self.ask_to_terminal(); self.rebuild(cx); return true; }
                    _ => {}
                }
                if let Spot::Field(k, q) = spot {
                    let Some(card) = self.questions.card_mut(&session, k, q) else { return false };
                    if !card.field.key(*keysym, *unshifted, *mods, text.as_deref(), cx) { return false; }
                    if let Some(shown) = self.questions.shown_mut(&session, k) { shown.dirty = true; }
                    self.rebuild(cx);
                    return true;
                }
                // A mark, the details, a button: Space and Enter press it; the other keys stay in the panel.
                if (*keysym == 0x20 || enter) && !mods.ctrl && !mods.alt { self.ask_activate(spot, cx); self.rebuild(cx); }
                true
            }
            InputEvent::Pasted { content, .. } if self.ask_keys() => {
                let Some(Spot::Field(k, q)) = self.questions.focus else { return true };
                if let Pasted::Text(t) = content && let Some(card) = self.questions.card_mut(&session, k, q) { card.field.paste(t); }
                if let Some(shown) = self.questions.shown_mut(&session, k) { shown.dirty = true; }
                self.rebuild(cx);
                true
            }
            InputEvent::Preedit { text, cursor } if self.ask_keys() => {
                let Some(Spot::Field(k, q)) = self.questions.focus else { return true };
                if let Some(card) = self.questions.card_mut(&session, k, q) {
                    if text.is_empty() { card.field.editor.clear_preedit(); } else { card.field.editor.set_preedit(text, cursor.map(|c| c.0)); }
                }
                self.rebuild(cx);
                true
            }
            InputEvent::Commit(t) if self.ask_keys() => {
                let Some(Spot::Field(k, q)) = self.questions.focus else { return true };
                if let Some(card) = self.questions.card_mut(&session, k, q) { card.field.editor.commit_preedit(t); }
                if let Some(shown) = self.questions.shown_mut(&session, k) { shown.dirty = true; }
                self.rebuild(cx);
                true
            }
            _ => false,
        }
    }
    /// A step of `--script`.
    pub(super) fn script_ask(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let done = match step {
            Step::Toggle => self.ask_toggle(),
            Step::Details(k, q) => self.ask_activate(Spot::Details(k, q), cx),
            Step::Choose(k, q, o) => self.ask_activate(Spot::Choice(k, q, o), cx),
            Step::Type(k, q, text) => {
                let Some(session) = self.questions.shown.clone() else { return (0, 0) };
                self.ask_focus(Some(Spot::Field(k, q)));
                let Some(card) = self.questions.card_mut(&session, k, q) else { return (0, 0) };
                card.field.editor.insert(&text);
                if let Some(shown) = self.questions.shown_mut(&session, k) { shown.dirty = true; }
                true
            }
            Step::Send(k) => self.ask_send(k, cx),
            Step::Dismiss(k) => self.ask_activate(Spot::Dismiss(k), cx),
        };
        if !done { return (0, 0); }
        self.rebuild(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;
    use rustam_data::ask::{Input, Question};
    use rustam_proto::frame::Message;
    use super::super::foreign::tests::{Rig, click, rig};
    use super::super::model::SessionRow;
    use super::super::view::{ViewState, session_key};
    use crate::app::Content;
    use crate::wl::input::Modifiers;

    type Sent = Rc<RefCell<Vec<(String, String)>>>;
    fn q(short: &str, options: &[&str], multi: bool) -> Question {
        Question { short: short.into(), details: None, options: options.iter().map(|s| s.to_string()).collect(), multi }
    }
    fn input() -> Input {
        Input { title: Some("Plan".into()), questions: vec![
            Question { details: Some("Line one\nline two".into()), ..q("Which way?", &["Left", "Right"], false) },
            q("What to keep?", &["A", "B", "C"], true),
            q("Anything else?", &[], false),
        ] }
    }
    /// The rig's window with an ask root of its own, session 1 ("s1", Claude Code) shown, a second live session "s4" (a
    /// shell: no conversation) in the column, and the pastes the window asks of the sessions recorded.
    fn window(name: &str) -> (Rig, PathBuf, Sent) {
        let mut r = rig(name);
        let root = r.scratch.join("ask");
        std::fs::create_dir_all(&root).unwrap();
        r.ui.questions.set_root(Some(root.clone()));
        let mut model = r.ui.model.clone();
        let shell = SessionRow { id: 4, name: "shell".into(), terminal: Some("s4".into()), claude: None, ..model.sessions[0].clone() };
        model.sessions.push(shell);
        r.ui.apply_model(model, &mut r.cx);
        let sent = Sent::default();
        let log = sent.clone();
        r.ui.link.hooks.send = Some(Box::new(move |session, message| {
            if let Message::Paste(p) = message { log.borrow_mut().push((session.to_owned(), p.text)); }
            Ok(())
        }));
        click(&mut r, session_key(1));
        (r, root, sent)
    }
    /// `rustam-ctl ask` wrote a set and the watch said so.
    fn ask(r: &mut Rig, root: &std::path::Path, session: &str, input: &Input) -> String {
        let id = store::write_set(root, session, input, SystemTime::now()).unwrap();
        r.ui.questions.inbox.borrow_mut().push(AskChange::Session(session.into()));
        r.ui.take_questions(&mut r.cx);
        id
    }
    fn toast(r: &mut Rig) -> Option<String> {
        while r.ui.toasts.waiting() > 0 { r.ui.toasts.dismiss(std::time::Instant::now()); }
        r.ui.toasts.current().map(|(t, _)| t.to_owned())
    }
    fn key(r: &mut Rig, keysym: u32, text: Option<&str>, mods: Modifiers) {
        for pressed in [true, false] {
            r.ui.event(InputEvent::Key { raw: 27, keysym, unshifted: keysym, base: keysym, keypad: false, text: if pressed { text.map(str::to_string) } else { None }, mods, pressed, repeat: false }, &mut r.cx);
        }
    }
    fn files(root: &std::path::Path, session: &str) -> usize { std::fs::read_dir(root.join(session)).map_or(0, |d| d.count()) }

    #[test]
    fn a_set_for_the_shown_session_opens_the_panel_and_marks_its_row_and_one_for_another_tells_in_a_toast() {
        let (mut r, root, _) = window("ask-open");
        assert!(r.ui.laid.get(panel_key()).is_none() && r.ui.laid.get(button_key()).is_none(), "nothing asked: no panel, no button");
        let id = ask(&mut r, &root, "s1", &input());
        assert!(r.ui.laid.get(panel_key()).is_some(), "the panel opens by itself");
        assert!(r.ui.laid.get(button_key()).is_some());
        assert!(r.ui.laid.get(session_key(1).child_text("ask")).is_some(), "the row of the session is marked");
        assert!(r.ui.laid.get(field_key(&id, 2)).is_some() && r.ui.laid.get(option_key(&id, 1, 2)).is_some());
        assert!(toast(&mut r).is_none(), "the shown session's set needs no toast");
        ask(&mut r, &root, "s4", &Input { title: None, questions: vec![q("Go?", &[], false), q("Now?", &[], false)] });
        assert_eq!(toast(&mut r).as_deref(), Some("2 questions from shell"));
        assert!(r.ui.laid.get(session_key(4).child_text("ask")).is_some(), "the other row is marked too");
        // The toast's button shows that session, with its panel open.
        assert!(r.ui.toast_button(&mut r.cx));
        assert_eq!(r.ui.state.selected_session, Some(4));
        assert!(r.ui.laid.get(panel_key()).is_some());
    }

    #[test]
    fn the_button_closes_and_opens_the_panel_and_a_closed_panel_stays_closed_on_coming_back() {
        let (mut r, root, _) = window("ask-toggle");
        ask(&mut r, &root, "s1", &input());
        click(&mut r, button_key());
        assert!(r.ui.laid.get(panel_key()).is_none() && r.ui.laid.get(button_key()).is_some(), "closed, the button stays");
        assert!(r.ui.focus_term, "the keyboard goes back to the terminal");
        click(&mut r, session_key(4));
        click(&mut r, session_key(1));
        assert!(r.ui.laid.get(panel_key()).is_none(), "closed for these sets");
        // A new set is one the owner has not closed it for.
        ask(&mut r, &root, "s1", &Input { title: None, questions: vec![q("More?", &[], false)] });
        assert!(r.ui.laid.get(panel_key()).is_some());
        click(&mut r, button_key());
        click(&mut r, button_key());
        assert!(r.ui.laid.get(panel_key()).is_some());
    }

    #[test]
    fn marks_and_texts_are_kept_in_the_draft_and_come_back_after_a_restart() {
        let (mut r, root, _) = window("ask-draft");
        let id = ask(&mut r, &root, "s1", &input());
        click(&mut r, option_key(&id, 0, 1));
        click(&mut r, option_key(&id, 0, 0));
        click(&mut r, option_key(&id, 1, 0));
        click(&mut r, option_key(&id, 1, 2));
        r.ui.run_script(super::super::ScriptAction::Ask(Step::Type(0, 2, "first\nsecond".into())), &mut r.cx);
        // Leaving the field writes the draft.
        click(&mut r, option_key(&id, 1, 2));
        click(&mut r, option_key(&id, 1, 2));
        let draft = store::read_draft(&root, "s1", &id);
        assert_eq!(draft.answers[0].chosen, vec![0], "one choice: the second press took the place of the first");
        assert_eq!(draft.answers[1].chosen, vec![0, 2], "several in a multi question");
        assert_eq!(draft.answers[2].text, "first\nsecond");
        // Another window reads the set with its draft.
        let mut again = Questions::default();
        again.set_root(Some(root.clone()));
        again.reread_all();
        assert_eq!(again.list("s1")[0].draft(), draft);
    }

    #[test]
    fn send_pastes_the_answers_into_claude_code_and_a_refusal_keeps_the_set() {
        let (mut r, root, sent) = window("ask-send");
        let id = ask(&mut r, &root, "s1", &input());
        click(&mut r, option_key(&id, 0, 1));
        r.ui.run_script(super::super::ScriptAction::Ask(Step::Type(0, 2, "see the log".into())), &mut r.cx);
        click(&mut r, send_key(&id));
        let text = sent.borrow().last().cloned().expect("a paste was asked");
        assert_eq!(text.0, "s1");
        assert_eq!(text.1, "Answers to your questions: Plan\n\n1. Which way?\n   Chosen: Right\n\n2. What to keep?\n   (no answer)\n\n3. Anything else?\n   see the log");
        let ask_id = r.ui.questions.list("s1")[0].sending.expect("waits for the session's answer");
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: ask_id, refused: Some("Claude Code is not at its input box".into()) }), &mut r.cx);
        assert_eq!(toast(&mut r).as_deref(), Some("Claude Code is not at its input box"));
        assert_eq!(r.ui.questions.count("s1"), 3, "the set stays");
        assert!(files(&root, "s1") >= 1);
        click(&mut r, send_key(&id));
        let ask_id = r.ui.questions.list("s1")[0].sending.unwrap();
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: ask_id, refused: None }), &mut r.cx);
        assert_eq!(r.ui.questions.count("s1"), 0);
        assert_eq!(files(&root, "s1"), 0, "both files went");
        assert!(r.ui.laid.get(panel_key()).is_none() && r.ui.laid.get(button_key()).is_none());
        assert!(r.ui.focus_term, "the keyboard is the terminal's again");
    }

    #[test]
    fn keys_walk_the_panel_mark_with_space_send_with_ctrl_enter_and_esc_gives_the_terminal_back() {
        let (mut r, root, sent) = window("ask-keys");
        let id = ask(&mut r, &root, "s1", &input());
        click(&mut r, field_key(&id, 0));
        assert!(r.ui.ask_keys() && !r.ui.focus_term, "a click in a field gives it the keyboard");
        key(&mut r, 0x61, Some("a"), Modifiers::default());
        key(&mut r, 0xff0d, None, Modifiers::default());
        key(&mut r, 0x62, Some("b"), Modifiers::default());
        assert_eq!(r.ui.questions.list("s1")[0].cards[0].field.text(), "a\nb", "Enter is a new line in the field");
        key(&mut r, 0xff09, None, Modifiers::default());
        assert_eq!(r.ui.questions.focus, Some(Spot::Choice(0, 1, 0)));
        key(&mut r, 0x20, Some(" "), Modifiers::default());
        assert!(r.ui.questions.list("s1")[0].cards[1].chosen[0]);
        key(&mut r, 0xfe20, None, Modifiers { shift: true, ..Modifiers::default() });
        assert_eq!(r.ui.questions.focus, Some(Spot::Field(0, 0)));
        key(&mut r, 0xff1b, None, Modifiers::default());
        assert!(r.ui.focus_term && !r.ui.ask_keys());
        assert!(r.ui.laid.get(panel_key()).is_some(), "Esc leaves the panel open");
        click(&mut r, option_key(&id, 0, 0));
        key(&mut r, 0xff0d, None, Modifiers { ctrl: true, ..Modifiers::default() });
        assert_eq!(sent.borrow().len(), 1, "Ctrl+Enter sends");
    }

    #[test]
    fn the_input_method_shows_its_text_at_the_caret_in_the_middle_of_a_field_and_puts_the_result_there() {
        let (mut r, root, _) = window("ask-ime");
        let id = ask(&mut r, &root, "s1", &input());
        click(&mut r, field_key(&id, 2));
        r.ui.run_script(super::super::ScriptAction::Ask(Step::Type(0, 2, "one two".into())), &mut r.cx);
        for _ in 0..3 { key(&mut r, 0xff51, None, Modifiers::default()); }
        r.ui.event(InputEvent::Preedit { text: "при".into(), cursor: None }, &mut r.cx);
        assert!(r.ui.laid.get(super::super::lines::text_key(field_key(&id, 2))).is_some());
        let card = &r.ui.questions.list("s1")[0].cards[2];
        assert_eq!(card.field.editor.preedit().map(|(t, _)| t), Some("при"), "the preview is the field's");
        assert_eq!(card.field.text(), "one two", "and not yet its text");
        r.ui.event(InputEvent::Commit("привет ".into()), &mut r.cx);
        let card = &r.ui.questions.list("s1")[0].cards[2];
        assert_eq!(card.field.text(), "one привет two");
        assert!(card.field.editor.preedit().is_none());
    }

    #[test]
    fn a_shell_gets_the_answers_as_a_paste_with_nothing_pressed_and_dismiss_drops_a_set() {
        let (mut r, root, sent) = window("ask-shell");
        click(&mut r, session_key(4));
        let id = ask(&mut r, &root, "s4", &Input { title: None, questions: vec![q("Go?", &[], false)] });
        let second = ask(&mut r, &root, "s4", &Input { title: None, questions: vec![q("And?", &[], false)] });
        click(&mut r, send_key(&id));
        assert!(sent.borrow().is_empty(), "no paste is asked of the session");
        assert_eq!(r.ui.questions.count("s4"), 1, "the first set is done");
        click(&mut r, dismiss_key(&second));
        assert_eq!(r.ui.questions.count("s4"), 0);
        assert_eq!(files(&root, "s4"), 0);
    }

    #[test]
    fn a_session_that_went_takes_its_folder_and_the_start_forgets_the_folders_of_sessions_not_running() {
        let (mut r, root, _) = window("ask-gone");
        ask(&mut r, &root, "s1", &input());
        store::write_set(&root, "old", &input(), SystemTime::now()).unwrap();
        r.ui.ask_live(&["s1".to_owned()]);
        assert!(!root.join("old").exists() && root.join("s1").exists());
        r.ui.ask_session_gone("s1");
        assert!(!root.join("s1").exists());
        assert_eq!(r.ui.questions.count("s1"), 0);
    }

    #[test]
    fn the_panel_gives_way_before_the_work_area_goes_under_its_least() {
        let mut state = ViewState { ask_open: true, ask_width: WIDTH, ..ViewState::default() };
        assert_eq!(state.shown_ask(), WIDTH, "a wide window: the whole width");
        state.viewport.w = 1150;
        let work = |s: &ViewState| s.work_width_px() as f32;
        assert!(state.shown_ask() < WIDTH && state.shown_ask() >= MIN_WIDTH, "{}", state.shown_ask());
        assert!(work(&state) >= WORK_LEAST - 1.0, "the work area keeps the bar's least: {}", work(&state));
        state.viewport.w = 900;
        assert_eq!(state.shown_ask(), MIN_WIDTH, "the panel at its least, the columns give");
        assert!(work(&state) >= WORK_LEAST - 1.0, "narrower: the columns give too ({})", work(&state));
        state.viewport.w = 650;
        assert!(work(&state) >= WORK_LEAST - 1.0, "narrower still: the panel gives below its least ({})", work(&state));
        state.ask_open = false;
        assert_eq!(state.shown_ask(), 0.0);
    }

    #[test]
    fn the_script_steps_are_read() {
        assert_eq!(parse_step("ask-toggle"), Some(Ok(Step::Toggle)));
        assert_eq!(parse_step("ask-choose 0 1 2"), Some(Ok(Step::Choose(0, 1, 2))));
        assert_eq!(parse_step("ask-type 0 2 one\\ntwo"), Some(Ok(Step::Type(0, 2, "one\ntwo".into()))));
        assert_eq!(parse_step("ask-details 1 0"), Some(Ok(Step::Details(1, 0))));
        assert_eq!(parse_step("ask-send 0"), Some(Ok(Step::Send(0))));
        assert_eq!(parse_step("ask-dismiss 0"), Some(Ok(Step::Dismiss(0))));
        assert!(matches!(parse_step("ask-choose 0"), Some(Err(_))));
        assert_eq!(parse_step("quick-open"), None);
    }

    fn space(r: &mut Rig, pressed: bool, repeat: bool) {
        r.ui.event(InputEvent::Key { raw: 57, keysym: 0x20, unshifted: 0x20, base: 0x20, keypad: false, text: pressed.then(|| " ".to_string()), mods: Modifiers::default(), pressed, repeat }, &mut r.cx);
    }
    fn down(r: &mut Rig, keysym: u32, text: &str) {
        r.ui.event(InputEvent::Key { raw: 30, keysym, unshifted: keysym, base: keysym, keypad: false, text: Some(text.to_string()), mods: Modifiers::default(), pressed: true, repeat: false }, &mut r.cx);
    }
    fn said(r: &mut Rig, event: rustam_voice::Event) {
        r.ui.questions.voice.push(event, false);
        r.ui.take_voice(&mut r.cx);
    }
    fn field(r: &Rig) -> &LinesField { &r.ui.questions.list("s1")[0].cards[2].field }

    #[test]
    fn a_tap_of_space_types_a_space_and_fast_typing_keeps_its_order() {
        let (mut r, root, _) = window("ask-voice-tap");
        let id = ask(&mut r, &root, "s1", &input());
        let log = r.ui.questions.voice.fake();
        click(&mut r, field_key(&id, 2));
        key(&mut r, 0x61, Some("a"), Modifiers::default());
        space(&mut r, true, false);
        assert_eq!(field(&r).text(), "a", "nothing is typed while it is not known whether the key is held");
        space(&mut r, false, false);
        assert_eq!(field(&r).text(), "a ", "released before it repeated: a space");
        // The next letter goes down before Space comes up.
        space(&mut r, true, false);
        down(&mut r, 0x62, "b");
        space(&mut r, false, false);
        assert_eq!(field(&r).text(), "a  b", "the space is typed before the letter, and once");
        assert!(log.borrow().is_empty(), "no hold was started");
    }

    #[test]
    fn space_held_in_a_field_dictates_at_the_caret_with_spaces_around_the_words() {
        let (mut r, root, _) = window("ask-voice-hold");
        let id = ask(&mut r, &root, "s1", &input());
        let log = r.ui.questions.voice.fake();
        click(&mut r, field_key(&id, 2));
        r.ui.run_script(super::super::ScriptAction::Ask(Step::Type(0, 2, "one two".into())), &mut r.cx);
        for _ in 0..4 { key(&mut r, 0xff51, None, Modifiers::default()); }
        space(&mut r, true, false);
        space(&mut r, true, true);
        assert_eq!(log.borrow().len(), 1, "the first repeat starts the hold");
        assert!(log.borrow()[0].starts_with("start"));
        assert_eq!(field(&r).editor.preedit().map(|(t, _)| t), Some("…"), "the field shows it is listening");
        space(&mut r, true, true);
        down(&mut r, 0x62, "b");
        assert_eq!(log.borrow().len(), 1, "more repeats and other keys change nothing while it is held");
        said(&mut r, rustam_voice::Event::Interim("привет".into()));
        assert_eq!(field(&r).editor.preedit().map(|(t, _)| t), Some(" привет"), "what is heard is the preview, parted from the word before");
        assert_eq!(field(&r).text(), "one two");
        space(&mut r, false, false);
        assert_eq!(log.borrow().last().map(String::as_str), Some("release"));
        said(&mut r, rustam_voice::Event::Done(Some("привет мир".into())));
        assert_eq!(field(&r).text(), "one привет мир two", "the words stand where the key was held");
        assert_eq!(field(&r).editor.preedit(), None);
        key(&mut r, 0x21, Some("!"), Modifiers::default());
        assert_eq!(field(&r).text(), "one привет мир! two", "the caret is after the words");
        assert!(r.ui.questions.list("s1")[0].dirty, "the draft has changed");
        assert_eq!(log.borrow().last().map(String::as_str), Some("drop"), "the finished hold is let go");
        // A hold that hears nothing leaves the field as it was.
        space(&mut r, true, false);
        space(&mut r, true, true);
        space(&mut r, false, false);
        said(&mut r, rustam_voice::Event::Done(None));
        assert_eq!(field(&r).text(), "one привет мир! two");
        assert_eq!(field(&r).editor.preedit(), None);
    }

    #[test]
    fn esc_or_leaving_the_field_discards_a_hold_and_an_error_is_said_with_what_was_heard_kept() {
        let (mut r, root, _) = window("ask-voice-cancel");
        let id = ask(&mut r, &root, "s1", &input());
        let log = r.ui.questions.voice.fake();
        click(&mut r, field_key(&id, 2));
        space(&mut r, true, false);
        space(&mut r, true, true);
        said(&mut r, rustam_voice::Event::Interim("heard".into()));
        key(&mut r, 0xff1b, None, Modifiers::default());
        assert_eq!(log.borrow().last().map(String::as_str), Some("drop"), "Esc discards the hold");
        assert_eq!((field(&r).text(), field(&r).editor.preedit()), (String::new(), None));
        assert!(r.ui.ask_keys(), "and the field keeps the keyboard");
        r.ui.questions.voice.push(rustam_voice::Event::Done(Some("late".into())), false);
        r.ui.take_voice(&mut r.cx);
        assert_eq!(field(&r).text(), "", "a discarded hold's late text is not inserted");
        space(&mut r, false, false);
        assert_eq!(field(&r).text(), "", "and the key's release types nothing");

        space(&mut r, true, false);
        space(&mut r, true, true);
        click(&mut r, field_key(&id, 0));
        assert_eq!(log.borrow().last().map(String::as_str), Some("drop"), "the keyboard going to another field discards the hold");
        assert_eq!(field(&r).editor.preedit(), None);

        click(&mut r, field_key(&id, 2));
        space(&mut r, true, false);
        space(&mut r, true, true);
        r.ui.questions.voice.push(rustam_voice::Event::Done(Some("old".into())), true);
        r.ui.take_voice(&mut r.cx);
        assert_eq!(field(&r).text(), "", "an earlier hold's event is not this hold's");
        said(&mut r, rustam_voice::Event::Failed { message: "Voice stream error: gone".into(), salvaged: Some("kept words".into()) });
        assert_eq!(field(&r).text(), "kept words", "what was recognised before the error is inserted");
        assert_eq!(toast(&mut r).as_deref(), Some("Voice stream error: gone"));
        // The window loses the keyboard while the key is held: that is its release.
        space(&mut r, true, false);
        space(&mut r, true, true);
        r.ui.event(InputEvent::KeyboardFocus(false), &mut r.cx);
        assert_eq!(log.borrow().last().map(String::as_str), Some("release"));
    }
}
