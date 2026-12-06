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
//! - the owner's own cards (his points and questions to the session, sent together as one message): `Questions.own`
//!   while the window runs, and the file `own.cards.json` in the session's folder, written by the window alone at the
//!   same events as the drafts (and when a card is removed); none, no file. Each card has a lasting number, never its
//!   place in the list;
//! - whether the panel shows for a session is derived, never stored on disk: while the session has a set the owner has
//!   not closed the panel for (`Questions.closed`), or he opened it with its button and has not closed it
//!   (`Questions.opened`, the window's memory only). A new set is one he has not closed it for, so it opens the panel;
//! - what has the keyboard in the panel: `Questions.focus`, which counts only while the terminal does not have it
//!   (`Ui::ask_keys`); a click in the terminal gives the keyboard back to it, a click in the panel takes it.
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::path::PathBuf;
use std::rc::Rc;
use calloop::LoopHandle;
use rustam_data::ask::{self as store, Answer, AskChange, AskSet, AskWatch, Draft, End, Fate};
use rustam_tree::{Align, Behave, Cursor, Edges, Fills, Flex, Justify, Key, Kind, Leaf, Node, ScrollAxis, ScrollSpec, Stroke};
use super::{Holder, Ui};
use super::lines::LinesField;
use super::widgets::{fill, fixed, icon_button, panel, text, text_button};
use crate::app::{Board, Content, Cx, Pasted};
use crate::i18n::{tr, tr_key, trf};
use crate::wl::Win;
use crate::wl::input::InputEvent;

mod kept;
mod picture;
mod voice;
pub(in crate::ui) use kept::reader_conversation;
pub(in crate::ui) use voice::Target as VoiceTarget;

/// The panel's width when the owner has not set one (logical points), and the least it is made.
pub const WIDTH: f32 = 380.0;
pub const MIN_WIDTH: f32 = 240.0;
const PAD: f32 = 10.0;
const CARD_PAD: f32 = 10.0;
/// The room under a set's foot, over the gap between sets: the next set's heading stands apart from this set's pair.
const SET_GAP: f32 = 16.0;
const SIZE: f32 = 13.0;
const HINT: &str = tr_key("Your answer or comment");
const OWN_HINT: &str = tr_key("Your point or question");

pub fn panel_key() -> Key { Key::from_text("ask-panel") }
pub fn divider_key() -> Key { Key::from_text("ask-divider") }
pub fn button_key() -> Key { Key::from_text("ask-button") }
fn close_key() -> Key { Key::from_text("ask-close") }
pub fn scroll_key() -> Key { Key::from_text("ask-scroll") }
fn set_key(id: &str) -> Key { Key::from_text("ask-set").child_text(id) }
fn question_key(id: &str, q: usize) -> Key { set_key(id).child_number(q as u64) }
fn details_key(id: &str, q: usize) -> Key { question_key(id, q).child_text("details") }
fn option_key(id: &str, q: usize, o: usize) -> Key { question_key(id, q).child_text("option").child_number(o as u64) }
/// The strip of a question's pictures (`gallery::strip`); thumbnail i is `images_key(id, q).child_number(i)`.
fn images_key(id: &str, q: usize) -> Key { question_key(id, q).child_text("images") }
pub fn field_key(id: &str, q: usize) -> Key { question_key(id, q).child_text("field") }
/// «Send all» and «Dismiss all» under a set (in a set with one question left, «Send» and «Dismiss» of the same look).
fn send_key(id: &str) -> Key { set_key(id).child_text("send") }
fn dismiss_key(id: &str) -> Key { set_key(id).child_text("dismiss") }
/// «Send» and «Dismiss» of one question, in its card.
fn send_one_key(id: &str, q: usize) -> Key { question_key(id, q).child_text("send") }
fn dismiss_one_key(id: &str, q: usize) -> Key { question_key(id, q).child_text("dismiss") }
/// The line that asks before «Dismiss all» drops the set, and its two buttons.
fn confirm_key(id: &str) -> Key { set_key(id).child_text("confirm") }
fn confirm_yes_key(id: &str) -> Key { confirm_key(id).child_text("yes") }
fn confirm_no_key(id: &str) -> Key { confirm_key(id).child_text("no") }
fn own_key() -> Key { Key::from_text("ask-own") }
fn own_card_key(n: u64) -> Key { own_key().child_text("card").child_number(n) }
pub fn own_field_key(n: u64) -> Key { own_card_key(n).child_text("field") }
fn own_remove_key(n: u64) -> Key { own_card_key(n).child_text("remove") }
fn own_add_key() -> Key { own_key().child_text("add") }
fn own_send_key() -> Key { own_key().child_text("send") }

/// One of the owner's own cards: its lasting number (removing another card does not change it) and its field.
struct OwnCard { n: u64, field: LinesField }
/// The owner's own cards of a session, whether they changed since their file was written, the number of their own paste
/// while the session has not answered it, and the cards a paste on its way carries (`carried`: each card's number and the
/// text that went; their own «Send» or a set's «Send all»). Taken, only those go: a card added or changed meanwhile stays.
#[derive(Default)]
struct Own { cards: Vec<OwnCard>, next: u64, dirty: bool, sending: Option<u64>, carried: Vec<(u64, String)> }
impl Own {
    fn new(texts: &[String]) -> Self {
        let cards = texts.iter().zip(0..).map(|(t, n)| OwnCard { n, field: LinesField::new(t) }).collect();
        Self { cards, next: texts.len() as u64, dirty: false, sending: None, carried: Vec::new() }
    }
    fn texts(&self) -> Vec<String> { self.cards.iter().map(|c| c.field.text()).collect() }
    /// Each card's number and its text as it is now: what a paste that starts now carries.
    fn snapshot(&self) -> Vec<(u64, String)> { self.cards.iter().map(|c| (c.n, c.field.text())).collect() }
    /// A new empty card at the end; its number.
    fn add(&mut self) -> u64 {
        let n = self.next;
        self.next += 1;
        self.cards.push(OwnCard { n, field: LinesField::new("") });
        self.dirty = true;
        n
    }
    /// Card `n` goes; the place it had.
    fn remove(&mut self, n: u64) -> Option<usize> {
        let at = self.cards.iter().position(|c| c.n == n)?;
        self.cards.remove(at);
        self.dirty = true;
        Some(at)
    }
    fn field(&self, n: u64) -> Option<&LinesField> { self.cards.iter().find(|c| c.n == n).map(|c| &c.field) }
    fn field_mut(&mut self, n: u64) -> Option<&mut LinesField> { self.cards.iter_mut().find(|c| c.n == n).map(|c| &mut c.field) }
}

/// One question as the owner answers it: the marks of its options, the field, whether its details are shown, and whether
/// it is done (sent or dismissed by itself; it stays in the set's file, so the others keep their numbers).
struct Card { chosen: Vec<bool>, field: LinesField, details: bool, end: Option<End> }
impl Card {
    /// Done by itself: its end is known (sent or dismissed).
    fn done(&self) -> bool { self.end.is_some() }
}
/// What a paste of a set carries: the answers to all the questions left, or to question `q` alone.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Part { All, One(usize) }
/// A set in the panel: the set as its file has it, the owner's answers, whether they changed since the draft was written,
/// and the number of the paste that carries them (and what it carries) while the session has not answered it;
/// `with_cards`: that paste carries the owner's own cards too (the last set's «Send all»), and they are done with the set.
struct Shown { set: AskSet, cards: Vec<Card>, dirty: bool, sending: Option<(u64, Part)>, with_cards: bool }
impl Shown {
    fn new(set: AskSet, draft: Draft) -> Self {
        let cards = set.questions.iter().enumerate().map(|(k, q)| {
            let answer = draft.answers.get(k).cloned().unwrap_or_default();
            let mut chosen = vec![false; q.options.len()];
            for i in answer.chosen { if let Some(on) = chosen.get_mut(i) { *on = true; } }
            // One choice: the first mark of the file holds.
            if !q.multi && let Some(first) = chosen.iter().position(|on| *on) { for (i, on) in chosen.iter_mut().enumerate() { *on = i == first; } }
            let end = draft.done.contains(&k).then(|| draft.ends.get(&k).copied().unwrap_or(End { fate: Fate::Sent, at: None }));
            Card { chosen, field: LinesField::new(&answer.text), details: false, end }
        }).collect();
        Self { set, cards, dirty: false, sending: None, with_cards: false }
    }
    fn draft(&self) -> Draft {
        Draft {
            answers: self.cards.iter().map(|c| Answer { chosen: c.chosen.iter().enumerate().filter(|(_, on)| **on).map(|(i, _)| i).collect(), text: c.field.text() }).collect(),
            done: self.cards.iter().enumerate().filter(|(_, c)| c.done()).map(|(q, _)| q).collect(),
            ends: self.cards.iter().enumerate().filter_map(|(q, c)| Some((q, c.end?))).collect(),
        }
    }
    /// The places of the questions not done yet.
    fn left(&self) -> impl Iterator<Item = usize> + '_ { self.cards.iter().enumerate().filter(|(_, c)| !c.done()).map(|(q, _)| q) }
    fn left_count(&self) -> usize { self.cards.iter().filter(|c| !c.done()).count() }
    /// Question `q` is open: in the set and not done.
    fn is_left(&self, q: usize) -> bool { self.cards.get(q).is_some_and(|c| !c.done()) }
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

/// What has the keyboard in the panel: (set, question[, option]) by their places in the shown session's list; the
/// owner's own cards by their lasting numbers.
/// `Send`/`Dismiss`: «Send all»/«Dismiss all» of a set; `SendOne`/`DismissOne`: the buttons of one question;
/// `DismissYes`/`DismissNo`: the buttons of the line that asks before «Dismiss all».
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Spot { Details(usize, usize), Choice(usize, usize, usize), Field(usize, usize), SendOne(usize, usize), DismissOne(usize, usize), Send(usize), Dismiss(usize), DismissYes(usize), DismissNo(usize), Own(u64), OwnRemove(u64), OwnAdd, OwnSend }
impl Spot {
    /// The set of a place of the sets; none for the owner's own cards.
    fn set(self) -> Option<usize> {
        match self {
            Spot::Details(s, _) | Spot::Choice(s, _, _) | Spot::Field(s, _) | Spot::SendOne(s, _) | Spot::DismissOne(s, _) | Spot::Send(s) | Spot::Dismiss(s) | Spot::DismissYes(s) | Spot::DismissNo(s) => Some(s),
            Spot::Own(_) | Spot::OwnRemove(_) | Spot::OwnAdd | Spot::OwnSend => None,
        }
    }
    /// A text field: an answer's, or one of the owner's own cards.
    fn is_field(self) -> bool { matches!(self, Spot::Field(..) | Spot::Own(_)) }
}

#[derive(Default)]
pub struct Questions {
    /// `<state>/rustam/ask`; none in the sample and in tests that do not give one: no sets then.
    root: Option<PathBuf>,
    /// The sets of each session, in the order of their ids (time).
    sets: BTreeMap<String, Vec<Shown>>,
    /// (session, set id) the owner closed the panel for.
    closed: BTreeSet<(String, String)>,
    /// The sessions the owner opened the panel for with its button and has not closed it for since.
    opened: BTreeSet<String>,
    /// The owner's own cards of each session read so far (from its file when first shown).
    own: BTreeMap<String, Own>,
    /// The session whose sets the panel showed at the last rebuild: its drafts are written when another one is shown.
    shown: Option<String>,
    inbox: Rc<RefCell<Vec<AskChange>>>,
    watch: Option<AskWatch<'static, Win>>,
    /// (session, set id) whose «Dismiss all» was pressed and waits for «Dismiss all» or «Cancel» of the line under it; the
    /// window's memory only. Any other press in the panel, closing it, or the set going ends the asking.
    confirm: Option<(String, String)>,
    /// The divider in the hand: the panel's width and the pointer's x when it was taken.
    drag: Option<(f32, i32)>,
    /// Dictation into the answer fields (Space held in a field).
    voice: voice::Voice,
    /// Pictures pasted into the fields, being saved.
    pictures: picture::Pictures,
    /// The panel stands right of the terminal at this layout (`Ui::ask_prepare`); else the reports may stand there.
    pub(super) showing: bool,
    /// The history of the sets that are over (`store::history_root` beside `root`), and the window's copy of it: read once
    /// when the window joins its loop, then changed by the window alone, file and copy together (`keep`, `kept.rs`).
    history: Option<PathBuf>,
    kept: Vec<store::KeptSet>,
    /// The readers whose «History» is unfolded (their keys, `kept::reader_key`).
    kept_open: BTreeSet<String>,
}
impl Questions {
    /// A dictation is running into one of the panel's fields.
    pub(super) fn dictating(&self) -> bool { self.voice.is_running() }
    #[cfg(test)]
    pub(super) fn pretend_dictating(&mut self) { self.voice.pretend_running(); }
    /// A field that takes dictation as drawn: with the level line while Space is held in it (`Voice::with_meter`).
    pub(super) fn voice_meter(&self, session: &str, target: &VoiceTarget, field: Node) -> Node { self.voice.with_meter(session, target, field) }
    /// The dictation button of a field, and «×» while a hold speaks into it (`Voice::buttons`).
    pub(super) fn voice_buttons(&self, session: &str, target: &VoiceTarget) -> Vec<Node> { self.voice.buttons(session, target) }
    /// The ask root; the history beside it is read here, once (the window is its only writer after this).
    pub fn set_root(&mut self, root: Option<PathBuf>) {
        self.history = root.as_deref().map(store::history_root);
        let (kept, bad) = self.history.as_deref().map(store::read_kept).unwrap_or_default();
        for line in bad { eprintln!("rustam: questions: history: skipped {line}"); }
        self.kept = kept;
        self.root = root;
    }
    /// The session whose terminal the work area showed at the last layout: the one the right panel is for.
    pub(super) fn shown_session(&self) -> Option<&str> { self.shown.as_deref() }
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
                    let draft = store::read_draft(&root, session, &set.id);
                    let shown = Shown::new(set, draft);
                    // Every question done one by one, the set is over (a window that left before it removed the files).
                    if shown.left_count() == 0 {
                        let (set, draft) = (shown.set.clone(), shown.draft());
                        self.keep(&set, &draft, End { fate: Fate::Sent, at: None });
                        if let Err(e) = store::remove_set(&root, session, &shown.set.id) { eprintln!("rustam: questions: remove {session}/{}: {e}", shown.set.id); }
                        continue;
                    }
                    news.push(shown.set.id.clone());
                    list.push(shown);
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
        // A session with no folder has no set the owner could have closed the panel for (the memory of the run before).
        self.closed.retain(|(s, _)| names.contains(s));
        names.into_iter().map(|s| { let news = self.reread(&s); (s, news) }).collect()
    }
    /// The sets the owner closed the panel for, by session, as the window's state file keeps them.
    fn closed_by_session(&self) -> BTreeMap<String, Vec<String>> {
        let mut out: BTreeMap<String, Vec<String>> = BTreeMap::new();
        for (session, id) in &self.closed { out.entry(session.clone()).or_default().push(id.clone()); }
        out
    }
    /// The window started: the sets the owner closed the panel for in the run before (the first read of the sets drops the
    /// ones that are gone).
    pub(super) fn restore_closed(&mut self, saved: &BTreeMap<String, Vec<String>>) {
        self.closed.extend(saved.iter().flat_map(|(session, ids)| ids.iter().map(|id| (session.clone(), id.clone()))));
    }
    fn list(&self, session: &str) -> &[Shown] { self.sets.get(session).map_or(&[], Vec::as_slice) }
    /// The number of questions the session's sets hold and that are not done.
    pub fn count(&self, session: &str) -> usize { self.list(session).iter().map(Shown::left_count).sum() }
    /// The set at place `k` shows the line that asks before «Dismiss all»: it was pressed, and two questions or more are left.
    fn confirming(&self, session: &str, k: usize) -> bool {
        let Some((s, id)) = &self.confirm else { return false };
        s == session && self.list(session).get(k).is_some_and(|shown| shown.set.id == *id && shown.left_count() > 1)
    }
    /// The panel shows for the session: it has a set the owner did not close the panel for, or he opened it himself.
    pub fn open_for(&self, session: &str) -> bool {
        self.opened.contains(session) || self.list(session).iter().any(|s| !self.closed.contains(&(session.to_owned(), s.set.id.clone())))
    }
    /// The panel's button: closed for every set the session has now, or open again (and held open by the owner).
    fn toggle(&mut self, session: &str) {
        let ids: Vec<(String, String)> = self.list(session).iter().map(|s| (session.to_owned(), s.set.id.clone())).collect();
        if self.open_for(session) {
            self.save(session);
            self.closed.extend(ids);
            self.opened.remove(session);
            if self.confirm.as_ref().is_some_and(|(s, _)| s == session) { self.confirm = None; }
        } else {
            for id in ids { self.closed.remove(&id); }
            self.opened.insert(session.to_owned());
        }
    }
    /// The owner's own cards of the session, read from their file the first time.
    fn own_mut(&mut self, session: &str) -> &mut Own {
        let root = self.root.clone();
        self.own.entry(session.to_owned()).or_insert_with(|| Own::new(&root.map(|r| store::read_cards(&r, session)).unwrap_or_default()))
    }
    fn own_cards(&self, session: &str) -> &[OwnCard] { self.own.get(session).map_or(&[], |o| o.cards.as_slice()) }
    /// The drafts of the session's sets that changed, and its own cards when they did, go to their files.
    fn save(&mut self, session: &str) {
        let Some(root) = self.root.clone() else { return };
        for shown in self.sets.get_mut(session).into_iter().flatten().filter(|s| s.dirty) {
            match store::write_draft(&root, session, &shown.set.id, &shown.draft()) {
                Ok(()) => shown.dirty = false,
                Err(e) => eprintln!("rustam: questions: draft of {session}/{}: {e}", shown.set.id),
            }
        }
        if let Some(own) = self.own.get_mut(session).filter(|o| o.dirty) {
            match store::write_cards(&root, session, &own.texts()) {
                Ok(()) => own.dirty = false,
                Err(e) => eprintln!("rustam: questions: own cards of {session}: {e}"),
            }
        }
    }
    fn save_all(&mut self) {
        let names: BTreeSet<String> = self.sets.keys().chain(self.own.keys()).cloned().collect();
        for s in names { self.save(&s); }
    }
    /// The set is over (sent and taken, or dismissed; `left`: what became of the questions not done by themselves): it is
    /// kept in the history with the owner's answers (`keep`), then both its files go.
    fn finish(&mut self, session: &str, id: &str, left: End) {
        if let Some(shown) = self.list(session).iter().find(|s| s.set.id == id) { let (set, draft) = (shown.set.clone(), shown.draft()); self.keep(&set, &draft, left); }
        if let Some(root) = &self.root && let Err(e) = store::remove_set(root, session, id) { eprintln!("rustam: questions: remove {session}/{id}: {e}"); }
        if let Some(list) = self.sets.get_mut(session) { list.retain(|s| s.set.id != id); if list.is_empty() { self.sets.remove(session); } }
        self.closed.remove(&(session.to_owned(), id.to_owned()));
        if self.confirm.as_ref().is_some_and(|(s, c)| s == session && c == id) { self.confirm = None; }
    }
    /// A set that is over goes into the history (`ask/kept.rs`): on disk, and in the window's copy of it, which is the
    /// history's only writer.
    fn keep(&mut self, set: &AskSet, draft: &Draft, left: End) {
        let Some(history) = self.history.clone() else { return };
        let kept = store::Kept::of(set, draft, left);
        match store::write_kept(&history, &set.session, &set.id, &kept, store::HISTORY_KEEP) {
            Ok(gone) => {
                self.kept.retain(|k| !(k.session == set.session && k.id == set.id) && !gone.iter().any(|(s, i)| *s == k.session && *i == k.id));
                if !gone.iter().any(|(s, i)| *s == set.session && *i == set.id) { self.kept.push(store::KeptSet { session: set.session.clone(), id: set.id.clone(), kept }); }
            }
            Err(e) => eprintln!("rustam: questions: keep {}/{}: {e}", set.session, set.id),
        }
    }
    /// Question `q` of the set is done by itself (`end`: sent and taken, or dismissed): the draft says so and is written.
    /// The last question of the set done, the set is over (`finish`). True when the set is over.
    fn close_question(&mut self, session: &str, id: &str, q: usize, end: End) -> bool {
        let Some(shown) = self.sets.get_mut(session).and_then(|l| l.iter_mut().find(|s| s.set.id == id)) else { return false };
        let Some(card) = shown.cards.get_mut(q) else { return false };
        card.end = Some(end);
        shown.dirty = true;
        if shown.left_count() == 0 { self.finish(session, id, end); return true; }
        self.save(session);
        false
    }
    /// The session's unit is gone: the sets it left unanswered go into the history as such (with the owner's answers so
    /// far, which the reader of their conversation shows), then its folder goes with what is in it.
    fn forget(&mut self, session: &str) {
        self.save(session);
        if let Some(root) = self.root.clone() {
            for set in store::read_sets(&root, session).0 {
                let draft = store::read_draft(&root, session, &set.id);
                self.keep(&set, &draft, End { fate: Fate::Open, at: None });
            }
        }
        if let Some(root) = &self.root && let Err(e) = store::remove_session(root, session) { eprintln!("rustam: questions: remove {session}: {e}"); }
        self.sets.remove(session);
        self.own.remove(session);
        self.opened.remove(session);
        self.closed.retain(|(s, _)| s != session);
        if self.confirm.as_ref().is_some_and(|(s, _)| s == session) { self.confirm = None; }
    }
    /// The places of the panel in the order Tab walks them, for the session's sets.
    fn spots(&self, session: &str) -> Vec<Spot> {
        let mut out = Vec::new();
        let last = self.list(session).len().checked_sub(1);
        let cards = self.own_cards(session);
        for (k, shown) in self.list(session).iter().enumerate() {
            // Each question its own buttons only while it is not the set's last one (`panel`).
            let several = shown.left_count() > 1;
            for q in shown.left() {
                let question = &shown.set.questions[q];
                if question.details.as_deref().is_some_and(|d| !d.trim().is_empty()) { out.push(Spot::Details(k, q)); }
                out.extend((0..question.options.len()).map(|o| Spot::Choice(k, q, o)));
                out.push(Spot::Field(k, q));
                if several { out.push(Spot::SendOne(k, q)); out.push(Spot::DismissOne(k, q)); }
            }
            // The owner's cards stand in the last set, between its questions and its foot.
            if Some(k) == last { self.own_spots(session, &mut out); }
            if self.confirming(session, k) {
                out.push(Spot::DismissYes(k));
                out.push(Spot::DismissNo(k));
            } else {
                out.push(Spot::Send(k));
                out.push(Spot::Dismiss(k));
            }
        }
        if last.is_none() {
            self.own_spots(session, &mut out);
            if !cards.is_empty() { out.push(Spot::OwnSend); }
        }
        out
    }
    /// The places of the owner's cards: each card and its «×», then «+».
    fn own_spots(&self, session: &str, out: &mut Vec<Spot>) {
        for card in self.own_cards(session) { out.push(Spot::Own(card.n)); out.push(Spot::OwnRemove(card.n)); }
        out.push(Spot::OwnAdd);
    }
    /// The «Send all» of set `k` carries the owner's cards: it is the session's last set and they have text.
    fn carries_cards(&self, session: &str, k: usize) -> bool {
        // Cards already on their way (`Own::carried`) do not go a second time with another set.
        k + 1 == self.list(session).len() && self.own.get(session).is_some_and(|o| o.carried.is_empty() && !store::own_text(&o.texts()).is_empty())
    }
    fn card_mut(&mut self, session: &str, k: usize, q: usize) -> Option<&mut Card> { self.sets.get_mut(session)?.get_mut(k)?.cards.get_mut(q) }
    fn shown_mut(&mut self, session: &str, k: usize) -> Option<&mut Shown> { self.sets.get_mut(session)?.get_mut(k) }
    /// The text field at a place: an answer's or an own card's.
    fn field(&self, session: &str, spot: Spot) -> Option<&LinesField> {
        match spot {
            Spot::Field(k, q) => self.list(session).get(k)?.cards.get(q).map(|c| &c.field),
            Spot::Own(n) => self.own.get(session)?.field(n),
            _ => None,
        }
    }
    fn field_mut(&mut self, session: &str, spot: Spot) -> Option<&mut LinesField> {
        match spot {
            Spot::Field(k, q) => self.card_mut(session, k, q).map(|c| &mut c.field),
            Spot::Own(n) => self.own.get_mut(session)?.field_mut(n),
            _ => None,
        }
    }
    /// The key of the text field at a place.
    fn field_key_of(&self, session: &str, spot: Spot) -> Option<Key> {
        match spot {
            Spot::Field(k, q) => self.list(session).get(k).map(|s| field_key(&s.set.id, q)),
            Spot::Own(n) => Some(own_field_key(n)),
            _ => None,
        }
    }
    /// The draft the field at a place belongs to has changed.
    fn touch(&mut self, session: &str, spot: Spot) {
        match spot {
            Spot::Field(k, _) => if let Some(shown) = self.shown_mut(session, k) { shown.dirty = true; },
            Spot::Own(_) => if let Some(own) = self.own.get_mut(session) { own.dirty = true; },
            _ => {}
        }
    }
    /// The text field of the session's panel under these keys of a hit.
    fn field_in(&self, session: &str, hits: &[Key]) -> Option<Spot> {
        let answer = self.list(session).iter().enumerate().find_map(|(k, s)| (0..s.cards.len()).find(|q| hits.contains(&field_key(&s.set.id, *q))).map(|q| Spot::Field(k, q)));
        answer.or_else(|| self.own_cards(session).iter().find(|c| hits.contains(&own_field_key(c.n))).map(|c| Spot::Own(c.n)))
    }
    /// The node of a place: what is scrolled into view when the place takes the keyboard.
    fn spot_key(&self, session: &str, spot: Spot) -> Option<Key> {
        let id = |k: usize| self.list(session).get(k).map(|s| s.set.id.clone());
        Some(match spot {
            Spot::Details(k, q) => details_key(&id(k)?, q),
            Spot::Choice(k, q, o) => option_key(&id(k)?, q, o),
            Spot::Field(k, q) => field_key(&id(k)?, q),
            Spot::SendOne(k, q) => send_one_key(&id(k)?, q),
            Spot::DismissOne(k, q) => dismiss_one_key(&id(k)?, q),
            Spot::Send(k) => send_key(&id(k)?),
            Spot::Dismiss(k) => dismiss_key(&id(k)?),
            Spot::DismissYes(k) => confirm_yes_key(&id(k)?),
            Spot::DismissNo(k) => confirm_no_key(&id(k)?),
            Spot::Own(n) => own_field_key(n),
            Spot::OwnRemove(n) => own_remove_key(n),
            Spot::OwnAdd => own_add_key(),
            Spot::OwnSend => own_send_key(),
        })
    }
    /// What a key of the panel stands for.
    /// The pictures of the question whose thumbnail `key` is, and which of them it is.
    fn image_at(&self, session: &str, key: Key) -> Option<(Vec<PathBuf>, usize)> {
        self.list(session).iter().find_map(|shown| shown.set.questions.iter().enumerate().find_map(|(q, question)| {
            let at = super::gallery::hit(images_key(&shown.set.id, q), key, question.images.len())?;
            Some((question.images.iter().map(PathBuf::from).collect(), at))
        }))
    }
    fn spot_of(&self, session: &str, key: Key) -> Option<Spot> {
        if key == own_add_key() { return Some(Spot::OwnAdd); }
        if key == own_send_key() { return Some(Spot::OwnSend); }
        for card in self.own_cards(session) {
            if key == own_field_key(card.n) { return Some(Spot::Own(card.n)); }
            if key == own_remove_key(card.n) { return Some(Spot::OwnRemove(card.n)); }
        }
        for (k, s) in self.list(session).iter().enumerate() {
            let id = &s.set.id;
            if key == send_key(id) { return Some(Spot::Send(k)); }
            if key == dismiss_key(id) { return Some(Spot::Dismiss(k)); }
            if key == confirm_yes_key(id) { return Some(Spot::DismissYes(k)); }
            if key == confirm_no_key(id) { return Some(Spot::DismissNo(k)); }
            for (q, question) in s.set.questions.iter().enumerate() {
                if key == send_one_key(id, q) { return Some(Spot::SendOne(k, q)); }
                if key == dismiss_one_key(id, q) { return Some(Spot::DismissOne(k, q)); }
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
fn ring(node: &mut Node, on: bool) { if on { node.style.stroke = Some(Stroke { color: rustam_style::Role::Accent.color(), width: 2.0 }); } }
fn click_row(key: Key) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill();
    n.flex = Flex { gap: 6.0, align: Align::Start, ..Flex::default() };
    n.style.padding = Edges { left: 4.0, top: 3.0, right: 4.0, bottom: 3.0 };
    n.style.radius = 4.0;
    n.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, ..Behave::default() };
    n
}
/// The button over the terminal: the number of the shown session's questions, when it has any; it opens and closes the
/// panel.
/// The width of the panel's text buttons (Send, Dismiss): 110 where the panel has room, less in a panel narrower than its
/// least (over the work area of a narrow window, `fold.rs`), so no button goes past its edge.
fn button_w() -> rustam_tree::AxisRule { rustam_tree::AxisRule { rule: rustam_tree::SizeRule::Fill(1), min: None, max: Some(110.0) } }
/// The ground of the set's «Dismiss all» and «Cancel», brighter than a question's «Dismiss».
fn plain_fill() -> Fills {
    Fills { normal: rustam_style::Role::AskDismissAll.color(), hover: Some(rustam_style::Role::AskDismissAllHover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None }
}
/// A button of the set's foot: a step taller and wider than a question's, its label a step bigger and bold.
fn big_button(key: Key, label: &str, fills: Fills) -> Node {
    let mut n = text_button(key, label);
    n.size.w = rustam_tree::AxisRule { rule: rustam_tree::SizeRule::Fill(1), min: None, max: Some(140.0) };
    n.size.h = fixed(38.0);
    n.style.fill = Some(fills);
    if let Some(label) = n.children.first_mut() && let Kind::Leaf(Leaf::Text(spec)) = &mut label.kind { for s in &mut spec.spans { s.size = 14.0; s.weight = 600; s.color = rustam_style::Role::TextOnStrong.color(); } }
    n
}
pub fn button(count: usize, open: bool) -> Node {
    let label = if count == 0 { tr("Questions").into_owned() } else { trf("Questions {0}", &[&count]) };
    let mut n = super::widgets::bar_chip(button_key(), &label);
    // On exactly while the panel shows the questions; the count is the button's own mark of them.
    n.style.fill = Some(super::widgets::toggle_fill(open));
    n.behave.tooltip = Some(if open { tr("Hide the questions") } else { tr("Show the questions") }.into_owned());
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
    n.style.fill = Some(Fills { normal: rustam_style::Role::Accent.color(), hover: None, pressed: None, disabled: None, selected: None });
    n.children.push(text(key.child_text("ask-count"), format!("?{count}"), rustam_style::Role::TextOnAccent.color(), 11.0, false));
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
    fn panel(&self, session: &str, width: f32, focus: Option<Spot>, gallery: &super::gallery::Gallery) -> Node {
        let mut head = Node::new(Key::from_text("ask-head"), Kind::Row);
        head.size.w = fill(); head.size.h = fixed(40.0);
        head.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
        // The close button's box ends where the cards' own "×" boxes end, and its glyph is in the middle of it.
        head.style.padding = Edges { left: PAD + 2.0, top: 0.0, right: PAD + CARD_PAD, bottom: 0.0 };
        head.children.push(text(Key::from_text("ask-title"), tr("Questions"), rustam_style::Role::Text.color(), 14.0, true));
        let mut close = icon_button(close_key(), "×");
        close.size.w = fixed(28.0); close.size.h = fixed(28.0); close.flex.justify = Justify::Center;
        close.behave.tooltip = Some(tr("Hide the questions").into_owned());
        head.children.push(close);
        let mut content = Node::new(Key::from_text("ask-content"), Kind::Col);
        content.size.w = fill();
        content.flex.gap = 10.0;
        content.style.padding = Edges { left: PAD, top: 0.0, right: PAD, bottom: PAD };
        for (k, shown) in self.list(session).iter().enumerate() {
            let id = &shown.set.id;
            let mut block = Node::new(set_key(id), Kind::Col);
            block.size.w = fill(); block.flex.gap = 8.0;
            if let Some(title) = shown.set.title.as_deref().filter(|t| !t.trim().is_empty()) { block.children.push(wrapped(set_key(id).child_text("title"), title, rustam_style::Role::Accent.color(), 14.0)); }
            let several = shown.left_count() > 1;
            for (q, question) in shown.set.questions.iter().enumerate() {
                // Each set is numbered from 1, as its answer is (a second set showed 4 and 5 and was answered as 1 and 2);
                // a question done by itself is not shown, and the others keep their numbers.
                let number = q + 1;
                let card = &shown.cards[q];
                if card.done() { continue; }
                let mut node = Node::new(question_key(id, q), Kind::Col);
                node.size.w = fill(); node.flex.gap = 6.0;
                node.style.padding = Edges { left: CARD_PAD, top: CARD_PAD, right: CARD_PAD, bottom: CARD_PAD };
                node.style.radius = 6.0;
                node.style.fill = Some(Fills { normal: rustam_style::Role::Choice.color(), hover: None, pressed: None, disabled: None, selected: None });
                node.children.push(wrapped(question_key(id, q).child_text("short"), format!("{number}. {}", question.short), rustam_style::Role::Text.color(), SIZE));
                if !question.images.is_empty() { node.children.push(super::gallery::strip(images_key(id, q), &question.images.iter().map(PathBuf::from).collect::<Vec<_>>(), gallery)); }
                if let Some(details) = question.details.as_deref().filter(|d| !d.trim().is_empty()) {
                    let mut toggle = click_row(details_key(id, q));
                    toggle.flex.align = Align::Center;
                    toggle.children.push(super::widgets::fold_chevron(details_key(id, q).child_text("chevron"), card.details, 12.0, rustam_style::Role::Accent.color()));
                    toggle.children.push(text(details_key(id, q).child_text("label"), tr("Details"), rustam_style::Role::Accent.color(), 12.0, false));
                    ring(&mut toggle, focus == Some(Spot::Details(k, q)));
                    node.children.push(toggle);
                    if card.details { node.children.push(wrapped(details_key(id, q).child_text("text"), details, rustam_style::Role::TextMuted.color(), 12.0)); }
                }
                for (o, option) in question.options.iter().enumerate() {
                    let mut row = click_row(option_key(id, q, o));
                    let glyph = match (question.multi, card.chosen[o]) { (true, true) => "☑", (true, false) => "☐", (false, true) => "●", (false, false) => "○" };
                    let mut mark = text(option_key(id, q, o).child_text("mark"), glyph, rustam_style::Role::Accent.color(), 14.0, false);
                    mark.size.w = fixed(16.0);
                    row.children.push(mark);
                    row.children.push(wrapped(option_key(id, q, o).child_text("label"), option, rustam_style::Role::Text.color(), SIZE));
                    ring(&mut row, focus == Some(Spot::Choice(k, q, o)));
                    node.children.push(row);
                }
                let field = card.field.node(field_key(id, q), focus == Some(Spot::Field(k, q)), &tr(HINT), SIZE);
                let target = voice::Target::Answer { set: id.clone(), question: q };
                node.children.push(self.voice.with_meter(session, &target, field));
                node.children.push(self.voice.button_row(session, &target));
                // The question's own pair, while it is not the set's last one: the pair under the set is then its only one.
                if several {
                    let sending = shown.sending.map(|(_, part)| part) == Some(Part::One(q));
                    let mut send = text_button(send_one_key(id, q), &if sending { tr("Sending…") } else { tr("Send") });
                    send.size.w = button_w(); send.size.h = fixed(32.0);
                    send.behave.tooltip = Some(tr("Send the answer to this question only").into_owned());
                    send.style.fill = Some(Fills { normal: rustam_style::Role::AskSend.color(), hover: Some(rustam_style::Role::ChosenHover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
                    ring(&mut send, focus == Some(Spot::SendOne(k, q)));
                    let mut dismiss = text_button(dismiss_one_key(id, q), &tr("Dismiss"));
                    dismiss.size.w = button_w(); dismiss.size.h = fixed(32.0);
                    dismiss.behave.tooltip = Some(tr("Drop this question only, without an answer").into_owned());
                    dismiss.style.fill = Some(Fills { normal: rustam_style::Role::Button.color(), hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
                    ring(&mut dismiss, focus == Some(Spot::DismissOne(k, q)));
                    let mut buttons = Node::new(question_key(id, q).child_text("buttons"), Kind::Row);
                    buttons.size.w = fill(); buttons.flex.gap = 8.0;
                    // While a paste of the set waits for the session, nothing of the set is sent or dropped.
                    let busy = shown.sending.is_some();
                    buttons.children.push(if busy { super::view::dimmed(send) } else { send });
                    buttons.children.push(if busy { super::view::dimmed(dismiss) } else { dismiss });
                    node.children.push(buttons);
                }
                block.children.push(node);
            }
            // The owner's own cards stand in the last set, over its foot: its «Send all» takes them along.
            if k + 1 == self.list(session).len() { block.children.push(self.own_section(session, focus)); }
            block.children.push(self.set_foot(session, k, shown, focus));
            content.children.push(block);
        }
        if self.list(session).is_empty() { content.children.push(self.own_section(session, focus)); }
        let mut scroll = Node::new(scroll_key(), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
        scroll.size.w = fill(); scroll.size.h = fill();
        scroll.children.push(content);
        panel(panel_key(), Some(width), vec![head, scroll])
    }
    /// The foot of a set, under its last card past a line: «Send all» and «Dismiss all» (one question left: «Send» and
    /// «Dismiss»), a step bigger and brighter than a question's own pair, so they cannot be taken for the last question's.
    /// Pressed, «Dismiss all» gives way to the line that asks before the set goes.
    fn set_foot(&self, session: &str, k: usize, shown: &Shown, focus: Option<Spot>) -> Node {
        let id = &shown.set.id;
        let left = shown.left_count();
        let mut foot = Node::new(set_key(id).child_text("foot"), Kind::Col);
        foot.size.w = fill(); foot.flex.gap = 10.0;
        // The room under the pair is wider than the room over it, so the pair reads as its set's and not the next one's.
        foot.style.padding.top = 6.0; foot.style.padding.bottom = SET_GAP;
        let mut line = Node::new(set_key(id).child_text("line"), Kind::Row);
        line.size.w = fill(); line.size.h = fixed(1.0);
        line.style.fill = Some(Fills { normal: rustam_style::Role::Edge.color(), hover: None, pressed: None, disabled: None, selected: None });
        foot.children.push(line);
        let mut buttons = Node::new(set_key(id).child_text("buttons"), Kind::Row);
        buttons.size.w = fill(); buttons.flex = Flex { gap: 8.0, align: Align::Center, ..Flex::default() };
        if self.confirming(session, k) {
            let mut confirm = Node::new(confirm_key(id), Kind::Col);
            confirm.size.w = fill(); confirm.flex.gap = 8.0;
            confirm.children.push(wrapped(confirm_key(id).child_text("text"), trf("Dismiss all {0} questions?", &[&left]), rustam_style::Role::Text.color(), SIZE));
            let mut yes = big_button(confirm_yes_key(id), &tr("Dismiss all"), Fills { normal: rustam_style::Role::DangerButton.color(), hover: Some(rustam_style::Role::DangerButtonHover.color()), pressed: Some(rustam_style::Role::DangerButtonPressed.color()), disabled: None, selected: None });
            yes.behave.tooltip = Some(trf("Drop all {0} questions of this set without an answer", &[&left]));
            ring(&mut yes, focus == Some(Spot::DismissYes(k)));
            let mut no = big_button(confirm_no_key(id), &tr("Cancel"), plain_fill());
            no.behave.tooltip = Some(tr("Keep the questions").into_owned());
            ring(&mut no, focus == Some(Spot::DismissNo(k)));
            buttons.children.push(yes);
            buttons.children.push(no);
            confirm.children.push(buttons);
            foot.children.push(confirm);
            return foot;
        }
        let all = left > 1;
        let sending = shown.sending.map(|(_, part)| part) == Some(Part::All);
        let label = match (sending, all) { (true, _) => tr("Sending…"), (false, true) => tr("Send all"), (false, false) => tr("Send") };
        let mut send = big_button(send_key(id), &label, Fills { normal: rustam_style::Role::AskSendAll.color(), hover: Some(rustam_style::Role::AskSendAllHover.color()), pressed: Some(rustam_style::Role::AskSend.color()), disabled: None, selected: None });
        // The last set's button takes the owner's cards along when they have text.
        let cards = self.carries_cards(session, k);
        send.behave.tooltip = Some(match (all, cards) {
            (true, false) => trf("Send the answers to all {0} questions of this set (Ctrl+Enter)", &[&left]),
            (true, true) => trf("Send the answers to all {0} questions of this set and your cards (Ctrl+Enter)", &[&left]),
            (false, false) => tr("Send the answer to the session (Ctrl+Enter)").into_owned(),
            (false, true) => tr("Send the answer and your cards to the session (Ctrl+Enter)").into_owned(),
        });
        ring(&mut send, focus == Some(Spot::Send(k)));
        let mut dismiss = big_button(dismiss_key(id), &if all { tr("Dismiss all") } else { tr("Dismiss") }, plain_fill());
        dismiss.behave.tooltip = Some(if all { trf("Drop all {0} questions of this set without an answer", &[&left]) } else { tr("Drop this question without an answer").into_owned() });
        ring(&mut dismiss, focus == Some(Spot::Dismiss(k)));
        let busy = shown.sending.is_some();
        buttons.children.push(if busy { super::view::dimmed(send) } else { send });
        buttons.children.push(if busy { super::view::dimmed(dismiss) } else { dismiss });
        foot.children.push(buttons);
        foot
    }
    /// The owner's own cards: each its number, its field and «×»; then «+» and, with a card and no set, «Send». With a set
    /// they stand in the last one, over its foot, and its «Send all» sends them.
    fn own_section(&self, session: &str, focus: Option<Spot>) -> Node {
        let own = self.own.get(session);
        let cards = self.own_cards(session);
        let mut section = Node::new(own_key(), Kind::Col);
        section.size.w = fill(); section.flex.gap = 8.0;
        if !self.list(session).is_empty() { section.children.push(text(own_key().child_text("title"), tr("Your points"), rustam_style::Role::TextMuted.color(), 12.0, true)); }
        for (i, card) in cards.iter().enumerate() {
            let n = card.n;
            let mut node = Node::new(own_card_key(n), Kind::Col);
            node.size.w = fill(); node.flex.gap = 4.0;
            node.style.padding = Edges { left: CARD_PAD, top: 4.0, right: CARD_PAD, bottom: CARD_PAD };
            node.style.radius = 6.0;
            node.style.fill = Some(Fills { normal: rustam_style::Role::Choice.color(), hover: None, pressed: None, disabled: None, selected: None });
            let mut top = Node::new(own_card_key(n).child_text("top"), Kind::Row);
            top.size.w = fill(); top.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
            let mut number = text(own_card_key(n).child_text("number"), format!("{}.", i + 1), rustam_style::Role::TextMuted.color(), SIZE, false);
            number.size.w = fill();
            top.children.push(number);
            let mut remove = icon_button(own_remove_key(n), "×");
            remove.size.w = fixed(28.0); remove.size.h = fixed(28.0); remove.flex.justify = Justify::Center;
            remove.behave.tooltip = Some(tr("Remove").into_owned());
            ring(&mut remove, focus == Some(Spot::OwnRemove(n)));
            top.children.push(remove);
            node.children.push(top);
            let field = card.field.node(own_field_key(n), focus == Some(Spot::Own(n)), &tr(OWN_HINT), SIZE);
            node.children.push(self.voice.with_meter(session, &voice::Target::Own(n), field));
            node.children.push(self.voice.button_row(session, &voice::Target::Own(n)));
            section.children.push(node);
        }
        let mut buttons = Node::new(own_key().child_text("buttons"), Kind::Row);
        buttons.size.w = fill(); buttons.flex = Flex { gap: 8.0, align: Align::Center, ..Flex::default() };
        let mut add = icon_button(own_add_key(), "+");
        add.size.w = fixed(40.0); add.size.h = fixed(32.0); add.flex.justify = Justify::Center;
        add.behave.tooltip = Some(tr("Add a card").into_owned());
        add.style.fill = Some(Fills { normal: rustam_style::Role::Choice.color(), hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
        if let Some(label) = add.children.first_mut() && let Kind::Leaf(Leaf::Text(spec)) = &mut label.kind { for s in &mut spec.spans { s.size = 18.0; } }
        ring(&mut add, focus == Some(Spot::OwnAdd));
        buttons.children.push(add);
        if !cards.is_empty() && self.list(session).is_empty() {
            let sending = own.is_some_and(|o| o.sending.is_some());
            let mut send = text_button(own_send_key(), &if sending { tr("Sending…") } else { tr("Send") });
            send.size.w = button_w(); send.size.h = fixed(32.0);
            send.behave.tooltip = Some(tr("Send your cards to the session as one message (Ctrl+Enter)").into_owned());
            send.style.fill = Some(Fills { normal: rustam_style::Role::AskSend.color(), hover: Some(rustam_style::Role::ChosenHover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
            ring(&mut send, focus == Some(Spot::OwnSend));
            buttons.children.push(if sending { super::view::dimmed(send) } else { send });
        }
        section.children.push(buttons);
        section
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
    /// `ask-send S`, `ask-dismiss S`: «Send all» and «Dismiss all» of set S («Dismiss all» of two questions or more
    /// shows the line that asks first).
    Send(usize),
    Dismiss(usize),
    /// `ask-send-one S Q`, `ask-dismiss-one S Q`: «Send» and «Dismiss» in the card of question Q (its place in the set).
    SendOne(usize, usize),
    DismissOne(usize, usize),
    /// `ask-dismiss-yes S`, `ask-dismiss-no S`: «Dismiss all» and «Cancel» of the line that asks before set S goes.
    DismissYes(usize),
    DismissNo(usize),
    /// `ask-own-add`: «+» under the owner's own cards.
    OwnAdd,
    /// `ask-own-type N TEXT`: the owner's card N (its place, from 0) takes the keyboard and TEXT is typed at its caret.
    OwnType(usize, String),
    /// `ask-own-remove N`: «×» of the owner's card N.
    OwnRemove(usize),
    /// `ask-own-send`: «Send» of the owner's cards.
    OwnSend,
    /// `ask-image S Q I`: a click on picture I of question Q of set S (the viewer opens on that question's pictures).
    Image(usize, usize, usize),
    /// `ask-voice-hold N`: the owner's card N takes the keyboard and Space is held in it, with no microphone and no
    /// connection: what the hold hears comes from `ask-voice-heard`.
    VoiceHold(usize),
    /// `ask-voice-heard LEVEL [TEXT]`: the running hold hears sound of LEVEL (0..1) and, with TEXT, has recognised it.
    VoiceHeard(f32, Option<String>),
    /// `ask-voice-inert`: the holds that follow open no microphone and no connection (what they hear comes from `ask-voice-heard`).
    VoiceInert,
    /// `ask-mic S Q`, `ask-own-mic N`: a press on the dictation button of question Q of set S, or of the owner's card N.
    Mic(usize, usize),
    OwnMic(usize),
    /// `ask-mic-discard S Q`, `ask-own-mic-discard N`: a press on the «×» beside it.
    MicDiscard(usize, usize),
    OwnMicDiscard(usize),
    /// `ask-show PATH`: the set of the JSON file comes for the shown session, as `rustam-ctl ask` gives it.
    Show(PathBuf),
    /// `ask-history`: «History» of the reader's panel of questions folds or unfolds.
    History,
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
        "ask-history" => Ok(Step::History),
        "ask-details" => numbers(2).map(|n| Step::Details(n[0], n[1])),
        "ask-choose" => numbers(3).map(|n| Step::Choose(n[0], n[1], n[2])),
        "ask-send" => numbers(1).map(|n| Step::Send(n[0])),
        "ask-dismiss" => numbers(1).map(|n| Step::Dismiss(n[0])),
        "ask-send-one" => numbers(2).map(|n| Step::SendOne(n[0], n[1])),
        "ask-dismiss-one" => numbers(2).map(|n| Step::DismissOne(n[0], n[1])),
        "ask-dismiss-yes" => numbers(1).map(|n| Step::DismissYes(n[0])),
        "ask-dismiss-no" => numbers(1).map(|n| Step::DismissNo(n[0])),
        "ask-own-add" => Ok(Step::OwnAdd),
        "ask-own-remove" => numbers(1).map(|n| Step::OwnRemove(n[0])),
        "ask-own-send" => Ok(Step::OwnSend),
        "ask-show" if !rest.is_empty() => Ok(Step::Show(PathBuf::from(rest))),
        "ask-show" => Err("ask-show: PATH expected".into()),
        "ask-image" => numbers(3).map(|n| Step::Image(n[0], n[1], n[2])),
        "ask-voice-hold" => numbers(1).map(|n| Step::VoiceHold(n[0])),
        "ask-voice-inert" => Ok(Step::VoiceInert),
        "ask-mic" => numbers(2).map(|n| Step::Mic(n[0], n[1])),
        "ask-own-mic" => numbers(1).map(|n| Step::OwnMic(n[0])),
        "ask-mic-discard" => numbers(2).map(|n| Step::MicDiscard(n[0], n[1])),
        "ask-own-mic-discard" => numbers(1).map(|n| Step::OwnMicDiscard(n[0])),
        "ask-voice-heard" => {
            let (level, text) = rest.split_once(' ').map_or((rest, None), |(l, t)| (l, Some(t.to_owned())));
            level.parse::<f32>().map(|l| Step::VoiceHeard(l, text)).map_err(|_| "ask-voice-heard: LEVEL [TEXT] expected".to_owned())
        }
        "ask-own-type" => match rest.split_once(' ').and_then(|(n, t)| Some((n.parse().ok()?, t))) {
            Some((n, t)) => Ok(Step::OwnType(n, t.replace("\\n", "\n"))),
            None => Err("ask-own-type: N TEXT expected".into()),
        },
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
    /// The rustam session shown: a live tab's, or the one whose program ended and whose last screen the tab holds (its
    /// reports stay; `report.rs`).
    /// In the reader of a saved conversation: the reader's own key (`kept::reader_key`), whatever session ran it.
    fn ask_session(&self) -> Option<String> { super::view::selected_terminal(&self.model, &self.state).or_else(|| self.ended_session()).map(str::to_owned).or_else(|| self.reader_panel_key()) }
    /// The pictures of the questions the open panel shows (thumbnails under each `short`), for the gallery's prepare.
    pub(super) fn ask_images(&self) -> Vec<PathBuf> {
        if self.shown_reader().is_some() { return if self.state.ask_open && self.questions.showing { self.kept_images() } else { Vec::new() }; }
        let Some(session) = self.questions.shown.as_deref().filter(|_| self.state.ask_open) else { return Vec::new() };
        self.questions.list(session).iter().flat_map(|s| s.left().map(|q| &s.set.questions[q])).flat_map(|q| q.images.iter().map(PathBuf::from)).collect()
    }
    /// Where the sets are (`<state>/rustam/ask`, from `main`); without it the window has no questions.
    pub fn set_ask_root(&mut self, root: Option<PathBuf>) { self.questions.set_root(root); }
    /// The panel has the keyboard: a place of it is chosen and nothing else holds the keys.
    pub(super) fn ask_keys(&self) -> bool { self.ask_spot().is_some() && self.questions.showing && self.dialog.is_none() }
    /// Join the loop: the root is made, watched, and read once.
    pub(super) fn ask_attach(&mut self, handle: &LoopHandle<'static, Win>) {
        self.questions.voice.attach(handle);
        self.questions.pictures.attach(handle);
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
            let count: usize = self.questions.list(&session).iter().filter(|s| ids.contains(&s.set.id)).map(Shown::left_count).sum();
            let name = super::permission::name_of(&self.model, &session);
            let what = if count == 1 { trf("1 question from {0}", &[&name]) } else { trf("{0} questions from {1}", &[&count, &name]) };
            // One notice of the lane (`notices.rs`): its «Show» goes to the session, in whatever project it is.
            self.notice(super::notices::News::Questions, &session, what);
        }
        self.rebuild(cx);
    }
    /// Before each layout: the view's copy of what the panel shows (the counts of the rows, whether the panel stands), the
    /// drafts of the session that is no longer shown written, and the fields measured for the panel's width.
    pub(super) fn ask_prepare(&mut self, cx: &mut Cx) {
        // The owner's closing of the panel survives a restart: the file follows `Questions.closed` (a write that changes
        // nothing is no write).
        let closed = self.questions.closed_by_session();
        self.write(|w| w.ask_closed = closed);
        self.state.asks = self.questions.sets.keys().map(|s| (s.clone(), self.questions.count(s))).collect();
        self.report_links();
        self.kept_origins();
        let session = self.ask_session();
        if session != self.questions.shown {
            // The place with the keyboard was the old session's: the keyboard goes to the window's nodes.
            if self.ask_spot().is_some() { self.rest_keys(); }
            if let Some(old) = self.questions.shown.take() { self.questions.save(&old); }
            self.voice_cancel();
            self.questions.shown = session.clone();
        }
        let open = session.as_deref().is_some_and(|s| self.questions.open_for(s));
        self.questions.showing = open;
        // The reports stand in the same place when the questions do not (`report.rs`).
        self.report_prepare(session.as_deref());
        // So does the chat when neither does (`chat.rs`).
        self.chat_prepare(session.as_deref());
        self.state.ask_open = open || self.reports.showing || self.chat.showing;
        // The owner's own asking for a panel holds while that session's panel is open: closed by whatever way, it is
        // forgotten, so a panel that opens by itself later gives way as before (`ViewState::room`).
        let insisted = std::mem::take(&mut self.state.ask_insisted);
        self.state.ask_insisted = insisted.into_iter().filter(|s| self.right_panel(s).is_some()).collect();
        self.state.ask_insist = self.state.ask_open && session.as_deref().is_some_and(|s| self.state.ask_insisted.contains(s));
        self.right_least(session.as_deref(), cx);
        self.column_least(cx);
        self.fold_prepare();
        // An open panel stands only where the window has room for it (`ViewState::room`); without room it is not shown
        // and its reports are not read, the owner's open kept, so it stands again when the window is wide enough.
        let stands = self.state.ask_stands();
        self.questions.showing = open && stands;
        // A panel that does not stand holds no keyboard: its place gives it to the window's nodes (as a hidden GTK widget
        // loses the focus), so no key goes to a place that is not on screen.
        if !self.questions.showing && self.ask_spot().is_some() { self.rest_keys(); }
        self.reports.showing &= stands;
        if let Some(s) = self.report_session().filter(|_| self.reports.showing).map(str::to_owned) { self.reports.mark_read(&s); }
        self.chat.showing &= stands;
        self.chat_frame(cx);
        // The reader's panel has no field to measure (`kept.rs`).
        let Some(session) = session.filter(|s| open && stands && reader_conversation(s).is_none()) else { return };
        self.questions.own_mut(&session);
        let scale = self.state.scale120;
        let inner = self.state.shown_ask() - 2.0 * PAD - 2.0 * CARD_PAD - 2.0 * super::lines::PAD_X;
        let width = rustam_tree::logical_px(inner.max(20.0), scale);
        let measure = |s: &str, st: &crate::panel_render::text::TextStyle| cx.measure_text(s, st);
        let scroll = &mut self.state.tree.scroll;
        for shown in self.questions.sets.get_mut(&session).into_iter().flatten() {
            for (q, card) in shown.cards.iter_mut().enumerate().filter(|(_, c)| !c.done()) { card.field.fit(field_key(&shown.set.id, q), width, scale, SIZE, scroll, measure); }
        }
        for card in self.questions.own.get_mut(&session).into_iter().flat_map(|o| o.cards.iter_mut()) {
            card.field.fit(own_field_key(card.n), width, scale, SIZE, scroll, measure);
        }
    }
    /// The panel and the button over the terminal, for the view: the button stands for every live session shown.
    pub(super) fn ask_parts(&self) -> (Option<Node>, Option<Node>) {
        let Some(session) = self.questions.shown.as_deref() else { return (None, None) };
        // The reader's questions: read only, and its button only while its conversation has a set (`kept.rs`).
        if reader_conversation(session).is_some() {
            return (self.questions.showing.then(|| self.kept_panel(self.state.shown_ask())).flatten(), self.kept_button());
        }
        let count = self.questions.count(session);
        let open = self.questions.showing;
        let focus = self.ask_spot().filter(|_| self.ask_keys());
        (open.then(|| self.questions.panel(session, self.state.shown_ask(), focus, &self.gallery)), Some(button(count, open)))
    }
    /// The input method's box at the caret of the field that has the keyboard.
    pub(super) fn ask_ime(&mut self, cx: &mut Cx) {
        if !self.ask_keys() { return; }
        let (Some(spot), Some(session)) = (self.ask_spot(), self.questions.shown.clone()) else { return };
        let Some(key) = self.questions.field_key_of(&session, spot) else { return };
        let Some(field) = self.questions.field(&session, spot) else { return };
        if let Some(area) = field.ime_area(&self.root, &self.laid, key, self.state.scale120, cx) { cx.ime(Some(area)); }
    }
    /// The place with the keyboard moves to `spot`; leaving a field writes the drafts.
    /// The change itself is the window's one (`Ui::give_keys`, `keyboard.rs`), which calls `ask_left` / `ask_entered`.
    fn ask_focus(&mut self, spot: Option<Spot>) {
        match spot {
            Some(spot) => self.give_keys(Holder::Questions(spot)),
            None => if self.ask_spot().is_some() { self.rest_keys(); },
        }
    }
    /// The panel's place `spot` lost the keyboard (`Ui::give_keys`): a field left writes the drafts; a dictation into the
    /// place ends.
    pub(super) fn ask_left(&mut self, spot: Spot) {
        if matches!(spot, Spot::Field(..)) && let Some(s) = self.questions.shown.clone() { self.questions.save(&s); }
        self.voice_cancel();
    }
    /// A place of the panel took the keyboard from elsewhere: a dictation held over from before ends.
    pub(super) fn ask_entered(&mut self) { self.voice_cancel(); }
    /// The keyboard goes back to the terminal (Esc, the panel closed, the last set gone); the panel stays as it is.
    fn ask_to_terminal(&mut self) {
        self.ask_focus(None);
        self.give_keys(Holder::Terminal);
    }
    /// The button: the panel closes, or opens; opened with nothing in it, it gives the owner his first card to write in.
    fn ask_toggle(&mut self, cx: &mut Cx) -> bool {
        let Some(session) = self.questions.shown.clone() else { return false };
        let was_open = self.questions.open_for(&session);
        // Open where the window had no room for it (it opened by itself): the click is the owner's asking, it stands.
        if was_open && !self.questions.showing { self.ask_insist(&session); return true; }
        self.questions.toggle(&session);
        if was_open { self.ask_to_terminal(); return true; }
        // Opened, the questions take the place of the reports and the chat.
        self.report_close(&session);
        self.chat_close(&session);
        self.ask_insist(&session);
        // The reader's panel is read only: no card of the owner's own.
        if reader_conversation(&session).is_none() && self.questions.count(&session) == 0 && self.questions.own_mut(&session).cards.is_empty() { self.own_add(cx); }
        true
    }
    /// The owner asked for the session's right panel himself: it stands in any window (`ViewState::room`).
    pub(super) fn ask_insist(&mut self, session: &str) {
        self.state.ask_insisted.insert(session.to_owned());
        if self.questions.shown.as_deref() == Some(session) { self.state.ask_insist = true; }
    }
    /// The owner takes back a column the right panel folded (its «›», a drag, the search): his asking for the shown
    /// session's panel is forgotten, and the panel gives way as one that opened by itself.
    pub(super) fn ask_yield(&mut self) {
        if let Some(session) = self.questions.shown.as_deref() { self.state.ask_insisted.remove(session); }
        self.state.ask_insist = false;
    }
    /// «Show» of a toast about a session's questions or reports: its tab, and its panel standing as asked for by the owner.
    pub(super) fn show_panel(&mut self, session: &str, cx: &mut Cx) -> (usize, u64) {
        if self.right_panel(session).is_some() { self.state.ask_insisted.insert(session.to_owned()); }
        self.show_terminal(session, cx)
    }
    /// The reports' button opens them: the questions close for the session's sets as with their own button.
    pub(super) fn ask_close_for_reports(&mut self, session: &str) {
        if !self.questions.open_for(session) { return; }
        self.questions.toggle(session);
        if self.questions.shown.as_deref() == Some(session) { self.ask_to_terminal(); }
    }
    /// A test's set came: the watch's word for it.
    #[cfg(test)]
    pub(super) fn questions_changed(&mut self, session: &str, cx: &mut Cx) {
        self.questions.inbox.borrow_mut().push(AskChange::Session(session.into()));
        self.take_questions(cx);
    }
    /// «+»: a new empty card at the end of the owner's own ones takes the keyboard and is scrolled into view.
    fn own_add(&mut self, cx: &mut Cx) {
        let Some(session) = self.questions.shown.clone() else { return };
        let n = self.questions.own_mut(&session).add();
        self.ask_focus(Some(Spot::Own(n)));
        self.rebuild(cx);
        let (Some(view), Some(card)) = (self.laid.get(scroll_key()), self.laid.get(own_card_key(n))) else { return };
        let offset = self.state.tree.scroll.get(&scroll_key()).copied().unwrap_or_default().y;
        // The card with «+» and «Send» under it, so that the next card is one press away too.
        let end = self.laid.get(own_key().child_text("buttons")).map_or(card.rect.y + card.rect.h, |b| b.rect.y + b.rect.h);
        let top = card.rect.y - view.inner.y + offset;
        let wanted = super::view::in_view(offset, view.inner.h, top, end - view.inner.y + offset);
        if wanted == offset { return; }
        self.state.tree.scroll.insert(scroll_key(), rustam_tree::Offset { x: 0, y: wanted });
        self.rebuild(cx);
    }
    /// Tab or a click moved the keyboard: the panel scrolls so that the place which has it is in view, by the window's one
    /// way of following the focus in a scrolled page (`rustam_tree::reveal`, as Settings does in `dialog_reveal`).
    fn ask_scroll_to_focus(&mut self, cx: &mut Cx) {
        let (Some(session), Some(spot)) = (self.questions.shown.clone(), self.ask_spot()) else { return };
        let Some(key) = self.questions.spot_key(&session, spot) else { return };
        if rustam_tree::reveal(&self.laid, &mut self.state.tree.scroll, key) { self.rebuild(cx); }
    }
    /// «×»: card `n` goes with a hold speaking into it. The keyboard stays where it is, unless it was on that card: then
    /// it goes to the card that took its place, the one before, or «+».
    fn own_remove(&mut self, n: u64) {
        let Some(session) = self.questions.shown.clone() else { return };
        self.voice_card_gone(&session, n);
        let Some(at) = self.questions.own_mut(&session).remove(n) else { return };
        if matches!(self.ask_spot(), Some(Spot::Own(m) | Spot::OwnRemove(m)) if m == n) {
            let cards = self.questions.own_cards(&session);
            let next = cards.get(at).or_else(|| at.checked_sub(1).and_then(|p| cards.get(p))).map_or(Spot::OwnAdd, |c| Spot::Own(c.n));
            self.give_keys(Holder::Questions(next));
        }
        self.questions.save(&session);
    }
    /// «Send» of the owner's cards: the ones with text as one message (`store::own_text`), the way the answers go
    /// (`ask_send`); all empty, nothing goes. Taken, the cards are gone and the keyboard is the terminal's again.
    fn own_send(&mut self, cx: &mut Cx) -> bool {
        let Some(session) = self.questions.shown.clone() else { return false };
        let own = self.questions.own_mut(&session);
        if own.sending.is_some() || !own.carried.is_empty() { return false; }
        let text = store::own_text(&own.texts());
        if text.is_empty() { return false; }
        own.carried = own.snapshot();
        self.questions.save(&session);
        let row = self.model.sessions.iter().find(|r| r.terminal.as_deref() == Some(session.as_str()));
        let name = row.map_or(session.clone(), |r| r.name.clone());
        if row.is_some_and(|r| r.claude.is_some()) {
            match self.paste_to(&session, &name, text, false) {
                Ok(ask) => self.questions.own_mut(&session).sending = Some(ask),
                Err(why) => { self.questions.own_mut(&session).carried.clear(); self.toast_error(why, cx); }
            }
            return true;
        }
        let pasted = self.pane.as_ref().is_some_and(|o| o.session == session)
            && self.with_pane(cx, |pane, cx| pane.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text(text) }, cx)).is_some();
        if !pasted { self.questions.own_mut(&session).carried.clear(); self.toast_error(trf("Not sent: the terminal of {0} is not shown", &[&name]), cx); return true; }
        self.own_done(&session);
        true
    }
    /// The lasting number of the shown session's own card at place `i`.
    fn own_number(&self, i: usize) -> Option<u64> { self.questions.own_cards(self.questions.shown.as_deref()?).get(i).map(|c| c.n) }
    /// The session took the owner's cards: the ones the paste carried go (a card added or changed since it went stays, its
    /// text not sent), with the file when none is left; the panel stays as it is.
    fn own_done(&mut self, session: &str) {
        let own = self.questions.own_mut(session);
        let carried = std::mem::take(&mut own.carried);
        own.cards.retain(|c| !carried.iter().any(|(n, text)| *n == c.n && *text == c.field.text()));
        own.sending = None;
        own.dirty = true;
        self.questions.save(session);
        if self.questions.shown.as_deref() == Some(session) { self.ask_to_terminal(); }
    }
    /// Press or toggle the place: a mark, the details, Send, Dismiss; a field takes the keyboard.
    fn ask_activate(&mut self, spot: Spot, cx: &mut Cx) -> bool {
        let Some(session) = self.questions.shown.clone() else { return false };
        // Any press but the asking line's own two (and «Dismiss all» pressed again) ends the asking: «Dismiss all» is pressed
        // anew when it is meant.
        if !matches!(spot, Spot::Dismiss(_) | Spot::DismissYes(_) | Spot::DismissNo(_)) { self.questions.confirm = None; }
        // While a paste of the set waits for the session, none of its questions is dropped: the answer may be going in.
        if let Spot::DismissOne(k, _) | Spot::Dismiss(k) | Spot::DismissYes(k) = spot
            && self.questions.list(&session).get(k).is_some_and(|s| s.sending.is_some()) { return false; }
        match spot {
            Spot::Choice(k, q, o) => {
                self.ask_focus(Some(spot));
                if let Some(shown) = self.questions.shown_mut(&session, k) { shown.choose(q, o); }
                self.questions.save(&session);
            }
            Spot::Details(k, q) => { self.ask_focus(Some(spot)); if let Some(card) = self.questions.card_mut(&session, k, q) { card.details = !card.details; } }
            Spot::Field(..) | Spot::Own(_) => self.ask_focus(Some(spot)),
            Spot::OwnRemove(n) => self.own_remove(n),
            Spot::OwnAdd => self.own_add(cx),
            Spot::OwnSend => return self.own_send(cx),
            Spot::Send(k) => return self.ask_send(k, Part::All, cx),
            Spot::SendOne(k, q) => return self.ask_send(k, Part::One(q), cx),
            Spot::DismissOne(k, q) => {
                let Some(id) = self.questions.list(&session).get(k).filter(|s| s.is_left(q)).map(|s| s.set.id.clone()) else { return false };
                self.ask_part_done(&session, &id, Part::One(q), Fate::Dismissed);
            }
            // «Dismiss all» of two questions or more asks first, in the line that takes its place; the keyboard on it goes
            // to «Cancel», so a second press of Space or Enter drops nothing.
            Spot::Dismiss(k) => {
                let Some(shown) = self.questions.list(&session).get(k) else { return false };
                let id = shown.set.id.clone();
                if shown.left_count() > 1 && !self.questions.confirming(&session, k) {
                    self.questions.confirm = Some((session.clone(), id));
                    if self.ask_spot() == Some(Spot::Dismiss(k)) { self.give_keys(Holder::Questions(Spot::DismissNo(k))); }
                    return true;
                }
                self.ask_part_done(&session, &id, Part::All, Fate::Dismissed);
            }
            Spot::DismissYes(k) => {
                if !self.questions.confirming(&session, k) { return false; }
                let Some(id) = self.questions.list(&session).get(k).map(|s| s.set.id.clone()) else { return false };
                self.ask_part_done(&session, &id, Part::All, Fate::Dismissed);
            }
            Spot::DismissNo(k) => {
                self.questions.confirm = None;
                if matches!(self.ask_spot(), Some(Spot::DismissYes(_) | Spot::DismissNo(_))) { self.give_keys(Holder::Questions(Spot::Dismiss(k))); }
            }
        }
        true
    }
    /// What a paste (`fate` sent) or a dismiss took is done: the set (`All`), or one question of it, ending now. The places
    /// of the panel that went give the keyboard up; the last question of the session gone, it is the terminal's again.
    fn ask_part_done(&mut self, session: &str, id: &str, part: Part, fate: Fate) {
        let end = End::at(fate, std::time::SystemTime::now());
        let over = match part {
            Part::All => { self.questions.finish(session, id, end); true }
            Part::One(q) => self.questions.close_question(session, id, q, end),
        };
        // A set gone renumbers the places of the panel; a question gone takes only its own.
        if over { self.ask_places_gone(session); }
        else if self.questions.shown.as_deref() == Some(session) && self.ask_spot().is_some_and(|spot| !self.questions.spots(session).contains(&spot)) { self.rest_keys(); }
        if self.questions.shown.as_deref() == Some(session) && self.questions.count(session) == 0 { self.ask_to_terminal(); }
    }
    /// "Send": the answers of the set as one text into the session. Claude Code takes it in its input box as a paste the
    /// session makes (`Paste`, the path of the window's other texts), and Enter sends it once the session says it went in
    /// (`ask_pasted`); a refusal is the session's reason in a toast, the set and its draft stay. Any other program (a
    /// shell, Codex) gets it as a paste at its prompt through the terminal, with nothing pressed, and the set is done.
    /// `part`: the answers to all the questions left («Send all»), or to question `q` alone (its own «Send»: the set's
    /// heading and that question under its number, `store::question_text`); taken, that question alone is done and the
    /// others stay. One paste of a set at a time.
    fn ask_send(&mut self, k: usize, part: Part, cx: &mut Cx) -> bool {
        let Some(session) = self.questions.shown.clone() else { return false };
        let Some(shown) = self.questions.list(&session).get(k).filter(|s| s.sending.is_none()) else { return false };
        let text = match part {
            Part::All => store::answer_text(&shown.set, &shown.draft()),
            Part::One(q) if shown.is_left(q) => store::question_text(&shown.set, &shown.draft(), q),
            Part::One(_) => return false,
        };
        let id = shown.set.id.clone();
        // The last set's «Send all» is one message with the owner's cards (`store::answers_with_cards`), and they are done with it.
        let with_cards = part == Part::All && self.questions.carries_cards(&session, k);
        let text = if with_cards {
            let own = self.questions.own_mut(&session);
            own.carried = own.snapshot();
            store::answers_with_cards(&text, &own.texts())
        } else { text };
        self.questions.save(&session);
        let row = self.model.sessions.iter().find(|r| r.terminal.as_deref() == Some(session.as_str()));
        let name = row.map_or(session.clone(), |r| r.name.clone());
        if row.is_some_and(|r| r.claude.is_some()) {
            match self.paste_to(&session, &name, text, false) {
                Ok(ask) => if let Some(shown) = self.questions.shown_mut(&session, k) { shown.sending = Some((ask, part)); shown.with_cards = with_cards; },
                Err(why) => { self.questions.own_mut(&session).carried.clear(); self.toast_error(why, cx); }
            }
            return true;
        }
        let pasted = self.pane.as_ref().is_some_and(|o| o.session == session)
            && self.with_pane(cx, |pane, cx| pane.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text(text) }, cx)).is_some();
        if !pasted { self.questions.own_mut(&session).carried.clear(); self.toast_error(trf("Not sent: the terminal of {0} is not shown", &[&name]), cx); return true; }
        self.ask_part_done(&session, &id, part, Fate::Sent);
        if with_cards { self.own_done(&session); }
        true
    }
    /// The session's answer to a paste: the set it carried is done when it went in (Enter sends it in Claude Code's box),
    /// and waits as it was when it was refused (`paste_answered` says why).
    pub(super) fn ask_pasted(&mut self, session: &str, answer: &rustam_proto::Pasted, cx: &mut Cx) {
        if self.questions.own.get(session).is_some_and(|o| o.sending == Some(answer.id)) {
            if answer.refused.is_some() {
                let own = self.questions.own_mut(session);
                own.sending = None;
                own.carried.clear();
            } else {
                if self.pane.as_ref().is_some_and(|o| o.session == session) { self.with_pane(cx, |pane, cx| pane.press_enter(cx)); }
                self.own_done(session);
            }
            self.rebuild(cx);
            return;
        }
        let Some(k) = self.questions.list(session).iter().position(|s| s.sending.is_some_and(|(id, _)| id == answer.id)) else { return };
        let Some(shown) = self.questions.shown_mut(session, k) else { return };
        let Some((_, part)) = shown.sending.take() else { return };
        let with_cards = std::mem::take(&mut shown.with_cards);
        if answer.refused.is_some() {
            if with_cards { self.questions.own_mut(session).carried.clear(); }
            self.rebuild(cx);
            return;
        }
        if self.pane.as_ref().is_some_and(|o| o.session == session) { self.with_pane(cx, |pane, cx| pane.press_enter(cx)); }
        let id = self.questions.list(session)[k].set.id.clone();
        self.ask_part_done(session, &id, part, Fate::Sent);
        if with_cards { self.own_done(session); }
        self.rebuild(cx);
    }
    /// The session's unit went: its sets go with its folder.
    pub(super) fn ask_session_gone(&mut self, session: &str) { self.questions.forget(session); self.ask_places_gone(session); }
    /// A set of the shown session, or all of them, went: the places of the panel are numbered anew, so the place that had
    /// the keyboard no longer stands and the keyboard goes to the window's nodes.
    fn ask_places_gone(&mut self, session: &str) {
        if self.questions.shown.as_deref() == Some(session) && self.ask_spot().is_some() { self.rest_keys(); }
    }
    /// The live units at the start: the folders of the others go.
    pub(super) fn ask_live(&mut self, live: &[String]) {
        let Some(root) = self.questions.root.clone() else { return };
        for session in store::sessions(&root).into_iter().filter(|s| !live.contains(s)) { self.questions.forget(&session); self.ask_places_gone(&session); }
    }
    /// The window leaves: every changed draft is written.
    pub(super) fn ask_flush(&mut self) { self.questions.save_all(); }
    /// The pictures of the shown question whose thumbnail `key` is, and which of them it is (`gallery.rs`).
    pub(super) fn ask_image_at(&self, key: Key) -> Option<(Vec<PathBuf>, usize)> {
        let session = self.questions.shown.as_deref()?;
        self.questions.image_at(session, key)
    }
    /// A click on the panel or its button. `None`: not the panel's key.
    pub(super) fn ask_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        if let Some(done) = self.report_click(key, cx) { return Some(done); }
        if let Some(done) = self.chat_click(key, cx) { return Some(done); }
        if key == button_key() || key == close_key() { return Some(self.ask_toggle(cx)); }
        if let Some(done) = self.kept_click(key, cx) { return Some(done); }
        let session = self.questions.shown.clone()?;
        if let Some(done) = self.mic_click(&session, key, cx) { return Some(done); }
        if let Some((paths, at)) = self.questions.image_at(&session, key) { self.gallery_open(paths, at, cx); return Some(true); }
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
        let Some(session) = self.questions.shown.clone().filter(|_| self.questions.showing) else { return false };
        let held = self.ask_spot().filter(|spot| self.questions.field(&session, *spot).is_some_and(|f| f.pointer.held()));
        if self.voice_event(&session, ev, cx) { return true; }
        match ev {
            InputEvent::PointerButton { x, y, button: 0x110..=0x112, pressed: true } => {
                let p = self.point(*x, *y);
                let hits = rustam_tree::hit(&self.laid, p);
                if !hits.contains(&panel_key()) {
                    if self.ask_spot().is_some() { self.ask_focus(None); self.rebuild(cx); }
                    return false;
                }
                // Only a field of the panel takes the keyboard (`ask_focus`); a button of it leaves it where it was.
                let Some(spot) = self.questions.field_in(&session, &hits) else { return false };
                let before = self.ask_spot();
                self.ask_focus(Some(spot));
                let (now, shift, scale) = (cx.now(), self.press_kind(), self.state.scale120);
                if let InputEvent::PointerButton { button: 0x110, .. } = ev && let Some(key) = self.questions.field_key_of(&session, spot) && let Some(field) = self.questions.field_mut(&session, spot) {
                    field.press(&self.root, &self.laid, key, p, (*x, *y), now, shift, scale, cx);
                }
                self.rebuild(cx);
                // A field cut by the panel's edge comes whole into view when a click gives it the keyboard, as with Tab.
                if before != Some(spot) { self.ask_scroll_to_focus(cx); }
                false
            }
            InputEvent::PointerMove { x, y } if held.is_some() => {
                let Some(spot) = held else { return true };
                let (p, scale) = (self.point(*x, *y), self.state.scale120);
                let key = self.questions.field_key_of(&session, spot);
                let moved = key.is_some_and(|key| self.questions.field_mut(&session, spot).is_some_and(|field| field.drag(&self.root, &self.laid, key, p, scale, cx)));
                if moved { self.rebuild(cx); }
                true
            }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if held.is_some() => {
                let Some(spot) = held else { return false };
                if let Some(text) = self.questions.field_mut(&session, spot).and_then(|field| field.release()) { cx.copy(Board::Primary, text); }
                false
            }
            InputEvent::Key { keysym, unshifted, mods, text, pressed: true, .. } if self.ask_keys() => {
                let Some(spot) = self.ask_spot() else { return false };
                let enter = matches!(keysym, 0xff0d | 0xff8d);
                if enter && mods.ctrl {
                    // A card's Ctrl+Enter, with sets, is the last set's «Send all»; without sets, the cards' own «Send».
                    match spot.set().or_else(|| self.questions.list(&session).len().checked_sub(1)) { Some(k) => { self.ask_send(k, Part::All, cx); } None => { self.own_send(cx); } }
                    self.rebuild(cx);
                    return true;
                }
                match *keysym {
                    0xff09 | 0xfe20 if !mods.ctrl && !mods.alt => {
                        let spots = self.questions.spots(&session);
                        let back = *keysym == 0xfe20 || mods.shift;
                        let at = spots.iter().position(|s| *s == spot).unwrap_or(0) as i64;
                        let next = (at + if back { -1 } else { 1 }).rem_euclid(spots.len().max(1) as i64) as usize;
                        self.ask_focus(spots.get(next).copied());
                        self.rebuild(cx);
                        self.ask_scroll_to_focus(cx);
                        return true;
                    }
                    0xff1b => { self.ask_to_terminal(); self.rebuild(cx); return true; }
                    _ => {}
                }
                if spot.is_field() {
                    let Some(field) = self.questions.field_mut(&session, spot) else { return false };
                    if !field.key(*keysym, *unshifted, *mods, text.as_deref(), cx) { return false; }
                    self.questions.touch(&session, spot);
                    self.rebuild(cx);
                    return true;
                }
                // A mark, the details, a button: Space and Enter press it; the other keys stay in the panel.
                if (*keysym == 0x20 || enter) && !mods.ctrl && !mods.alt { self.ask_activate(spot, cx); self.rebuild(cx); }
                true
            }
            InputEvent::Pasted { board, content } if self.ask_keys() => {
                let Some(spot) = self.ask_spot().filter(|s| s.is_field()) else { return true };
                if self.ask_paste_other(&session, spot, *board, content, cx) { return true; }
                if let Pasted::Text(t) = content && let Some(field) = self.questions.field_mut(&session, spot) { field.paste(t); }
                self.questions.touch(&session, spot);
                self.rebuild(cx);
                true
            }
            InputEvent::Preedit { text, cursor } if self.ask_keys() => {
                let Some(spot) = self.ask_spot().filter(|s| s.is_field()) else { return true };
                if let Some(field) = self.questions.field_mut(&session, spot) {
                    if text.is_empty() { field.editor.clear_preedit(); } else { field.editor.set_preedit(text, cursor.map(|c| c.0)); }
                }
                self.rebuild(cx);
                true
            }
            InputEvent::Commit(t) if self.ask_keys() => {
                let Some(spot) = self.ask_spot().filter(|s| s.is_field()) else { return true };
                if let Some(field) = self.questions.field_mut(&session, spot) { field.editor.commit_preedit(t); }
                self.questions.touch(&session, spot);
                self.rebuild(cx);
                true
            }
            _ => false,
        }
    }
    /// A step of `--script`.
    pub(super) fn script_ask(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let done = match step {
            Step::Toggle => self.ask_toggle(cx),
            Step::OwnAdd => self.ask_activate(Spot::OwnAdd, cx),
            Step::OwnSend => self.ask_activate(Spot::OwnSend, cx),
            Step::OwnRemove(i) => match self.own_number(i) { Some(n) => self.ask_activate(Spot::OwnRemove(n), cx), None => false },
            Step::OwnType(i, text) => {
                let (Some(session), Some(n)) = (self.questions.shown.clone(), self.own_number(i)) else { return (0, 0) };
                self.ask_focus(Some(Spot::Own(n)));
                if let Some(field) = self.questions.field_mut(&session, Spot::Own(n)) { field.editor.insert(&text); }
                self.questions.touch(&session, Spot::Own(n));
                true
            }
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
            Step::Send(k) => self.ask_activate(Spot::Send(k), cx),
            Step::Dismiss(k) => self.ask_activate(Spot::Dismiss(k), cx),
            Step::SendOne(k, q) => self.ask_activate(Spot::SendOne(k, q), cx),
            Step::DismissOne(k, q) => self.ask_activate(Spot::DismissOne(k, q), cx),
            Step::DismissYes(k) => self.ask_activate(Spot::DismissYes(k), cx),
            Step::DismissNo(k) => self.ask_activate(Spot::DismissNo(k), cx),
            Step::History => self.kept_click(kept::band_key(), cx).unwrap_or(false),
            Step::Show(path) => {
                let (Some(root), Some(session)) = (self.questions.root.clone(), self.questions.shown.clone()) else { return (0, 0) };
                match std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| store::parse_input(&b)).and_then(|input| store::write_set(&root, &session, &input, std::time::SystemTime::now()).map_err(|e| e.to_string())) {
                    Ok(_) => { self.questions.inbox.borrow_mut().push(AskChange::Session(session)); self.take_questions(cx); true }
                    Err(e) => { eprintln!("rustam: script: ask-show {}: {e}", path.display()); false }
                }
            }
            Step::Image(k, q, i) => {
                let Some(session) = self.questions.shown.clone() else { return (0, 0) };
                let Some(key) = self.questions.list(&session).get(k).map(|s| images_key(&s.set.id, q).child_number(i as u64)) else { return (0, 0) };
                return if self.ask_click(key, cx).is_some() { self.rebuild(cx) } else { (0, 0) };
            }
            Step::VoiceHold(i) => {
                let (Some(session), Some(n)) = (self.questions.shown.clone(), self.own_number(i)) else { return (0, 0) };
                self.ask_focus(Some(Spot::Own(n)));
                self.voice_hold_inert(&session, voice::Target::Own(n), cx);
                true
            }
            Step::VoiceInert => { self.questions.voice.inert(); true }
            Step::Mic(k, q) => self.script_mic(self.questions.target_of_answer(k, q), false, cx),
            Step::MicDiscard(k, q) => self.script_mic(self.questions.target_of_answer(k, q), true, cx),
            Step::OwnMic(i) => self.script_mic(self.own_number(i).map(voice::Target::Own), false, cx),
            Step::OwnMicDiscard(i) => self.script_mic(self.own_number(i).map(voice::Target::Own), true, cx),
            Step::VoiceHeard(level, text) => {
                self.questions.voice.heard(rustam_voice::Event::Level(level));
                if let Some(text) = text { self.questions.voice.heard(rustam_voice::Event::Interim(text)); }
                self.take_voice(cx);
                true
            }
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
        Question { short: short.into(), details: None, options: options.iter().map(|s| s.to_string()).collect(), multi, images: Vec::new() }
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
    fn pictures_under_a_question_open_the_viewer_which_steps_and_closes() {
        use super::super::gallery::{self, tests::png, viewer_key};
        let (mut r, root, _) = window("ask-images");
        let good = png(&r.scratch, "shot.png", 300, 150);
        let missing = r.scratch.join("gone.png");
        let images = vec![good.to_string_lossy().into_owned(), missing.to_string_lossy().into_owned()];
        let id = ask(&mut r, &root, "s1", &Input { title: None, questions: vec![Question { images, ..q("Look?", &[], false) }] });
        let strip = images_key(&id, 0);
        let (short, row) = (r.ui.laid.get(question_key(&id, 0).child_text("short")).unwrap().rect, r.ui.laid.get(strip).expect("the strip is laid").rect);
        assert!(row.y >= short.bottom(), "the strip is under the question");
        assert!(r.ui.laid.get(strip.child_number(0)).is_some() && r.ui.laid.get(strip.child_number(1)).is_some(), "two thumbnails");
        assert!(r.ui.laid.get(strip.child_number(2)).is_none());
        let thumb = r.ui.laid.get(strip.child_number(0)).unwrap().rect;
        assert!(thumb.w <= 160 && thumb.h <= 120);
        assert!(r.ui.gallery.pixmap(gallery::thumb_id(&good)).is_some(), "the thumbnail's pixels are made");
        assert!(r.ui.laid.get(strip.child_number(1).child_text("plate")).is_some(), "the missing file shows its plate");
        click(&mut r, strip.child_number(1));
        assert_eq!(r.ui.gallery.position(), Some((1, 2)), "the viewer opens at the clicked picture");
        let window = rustam_tree::RectPx { x: 0, y: 0, w: r.ui.state.viewport.w, h: r.ui.state.viewport.h };
        assert_eq!(r.ui.laid.get(viewer_key()).map(|v| v.rect), Some(window), "over the whole window, the Questions panel too");
        key(&mut r, 0xff53, None, Modifiers::default());
        assert_eq!(r.ui.gallery.position(), Some((1, 2)), "Right stops at the end");
        key(&mut r, 0xff51, None, Modifiers::default());
        assert_eq!(r.ui.gallery.position(), Some((0, 2)), "Left goes back");
        key(&mut r, 0xff1b, None, Modifiers::default());
        assert!(!r.ui.gallery_is_open() && r.ui.laid.get(viewer_key()).is_none(), "Esc closes");
        r.ui.script_ask(Step::Image(0, 0, 0), &mut r.cx);
        assert_eq!(r.ui.gallery.position(), Some((0, 2)));
        click(&mut r, viewer_key());
        assert!(!r.ui.gallery_is_open(), "a click closes");
    }

    #[test]
    fn a_set_for_the_shown_session_opens_the_panel_and_marks_its_row_and_one_for_another_tells_in_the_lane() {
        let (mut r, root, _) = window("ask-open");
        assert!(r.ui.laid.get(panel_key()).is_none() && r.ui.laid.get(button_key()).is_some(), "nothing asked: no panel, the button stands");
        let id = ask(&mut r, &root, "s1", &input());
        assert!(r.ui.laid.get(panel_key()).is_some(), "the panel opens by itself");
        assert!(r.ui.laid.get(button_key()).is_some());
        assert!(r.ui.laid.get(session_key(1).child_text("ask")).is_some(), "the row of the session is marked");
        assert!(r.ui.laid.get(field_key(&id, 2)).is_some() && r.ui.laid.get(option_key(&id, 1, 2)).is_some());
        assert_eq!(r.ui.notices.len(), 0, "the shown session's set needs no notice");
        ask(&mut r, &root, "s4", &Input { title: None, questions: vec![q("Go?", &[], false), q("Now?", &[], false)] });
        assert!(toast(&mut r).is_none(), "no toast: the lane tells it");
        assert_eq!(r.ui.notices.words(), ["2 questions from «shell» in p"]);
        assert!(r.ui.laid.get(session_key(4).child_text("ask")).is_some(), "the other row is marked too");
        // The notice's «Show» shows that session, with its panel open, and the notice goes.
        let show = super::super::notices::show_key(r.ui.notices.newest().unwrap().order);
        click(&mut r, show);
        assert_eq!(r.ui.state.selected_session, Some(4));
        assert!(r.ui.laid.get(panel_key()).is_some());
        assert!(r.ui.laid.get(super::super::notices::strip_key()).is_none() && r.ui.notices.len() == 0);
    }
    /// The owner's case (26.11): the set comes from a session of ANOTHER project than the shown one. «Show» of its notice in
    /// the lane (3.12: the toast moved there), clicked with the pointer as in the live window, goes to that project and
    /// that tab, and the panel stands with the set.
    #[test]
    fn show_on_the_notice_of_a_session_in_another_project_goes_to_its_project_and_tab_with_the_panel_open() {
        use super::super::notices::strip_key;
        use super::super::model::ProjectRow;
        let (mut r, root, _) = window("ask-show-other");
        let mut model = r.ui.model.clone();
        model.projects.push(ProjectRow { id: 1, name: "other".into(), ..model.projects[0].clone() });
        model.sessions.push(SessionRow { id: 5, project_id: 1, name: "far".into(), terminal: Some("s5".into()), claude: None, ..model.sessions[0].clone() });
        r.ui.apply_model(model, &mut r.cx);
        assert_eq!((r.ui.state.selected_project, r.ui.state.selected_session), (0, Some(1)));
        let id = ask(&mut r, &root, "s5", &Input { title: None, questions: vec![q("Go?", &[], false)] });
        assert_eq!(r.ui.notices.words(), ["1 question from «far» in other"]);
        let show = super::super::notices::show_key(r.ui.notices.newest().expect("a notice").order);
        r.ui.rebuild(&mut r.cx);
        // The notice is the lane's strip, the window's head, above the terminal: it covers nothing.
        let (strip, lane) = (r.ui.laid.get(strip_key()).expect("the grey strip").rect, r.ui.laid.get(super::super::permission::lane_key()).unwrap().rect);
        assert_eq!(strip, lane, "the strip fills the lane");
        let term = r.ui.laid.get(super::super::TERM_VIEW).expect("the tab's terminal is shown").rect;
        assert!(strip.bottom() <= term.y, "{strip:?} above {term:?}");
        let button = r.ui.laid.get(show).expect("the button is laid out").rect;
        r.ui.event(InputEvent::PointerMove { x: f64::from(button.x + button.w / 2), y: f64::from(button.y + button.h / 2) }, &mut r.cx);
        assert_eq!(r.ui.state.tree.hover, Some(show), "the button lights up under the pointer");
        click(&mut r, show);
        assert_eq!(r.ui.notices.len(), 0, "the notice went");
        assert_eq!((r.ui.state.selected_project, r.ui.state.selected_session), (1, Some(5)), "its project and its tab are shown");
        assert!(r.ui.laid.get(session_key(5)).is_some(), "its row is in the column");
        assert!(r.ui.laid.get(panel_key()).is_some() && r.ui.laid.get(field_key(&id, 0)).is_some(), "the panel stands with the set");
    }

    #[test]
    fn the_button_closes_and_opens_the_panel_and_a_closed_panel_stays_closed_on_coming_back() {
        let (mut r, root, _) = window("ask-toggle");
        ask(&mut r, &root, "s1", &input());
        click(&mut r, button_key());
        assert!(r.ui.laid.get(panel_key()).is_none() && r.ui.laid.get(button_key()).is_some(), "closed, the button stays");
        assert!(r.ui.term_keys(), "the keyboard goes back to the terminal");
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

    /// RU-106 (3): the sets the owner closed the panel for are in the window's state file; a window that starts again reads
    /// them, so the panel stays closed for those sets, opens for a new one, and a reopened panel is forgotten in the file.
    #[test]
    fn a_panel_closed_by_the_owner_stays_closed_after_a_restart() {
        let (mut r, root, _) = window("ask-closed-restart");
        let file = r.scratch.join("window.json");
        let id = ask(&mut r, &root, "s1", &input());
        let restart = |root: &PathBuf, file: &PathBuf| {
            let mut next = Ui::new(super::super::model::Model::sample(), std::sync::Arc::default(), std::sync::Arc::default(), Vec::new());
            next.set_ask_root(Some(root.clone()));
            next.open_state(file.clone());
            next.questions.reread_all();
            next
        };
        r.ui.flush_state();
        assert!(restart(&root, &file).questions.open_for("s1"), "not closed: the panel opens for its set");
        click(&mut r, button_key());
        r.ui.flush_state();
        let saved = rustam_state::Store::open(file.clone()).0.state().ask_closed.clone();
        assert_eq!(saved.get("s1"), Some(&vec![id.clone()]), "the file says which set");
        let mut next = restart(&root, &file);
        assert!(!next.questions.open_for("s1"), "closed for that set before the restart: closed after it");
        let new = Input { title: None, questions: vec![q("More?", &[], false)] };
        store::write_set(&root, "s1", &new, SystemTime::now() + std::time::Duration::from_secs(5)).unwrap();
        next.questions.reread("s1");
        assert!(next.questions.open_for("s1"), "a set that came after is one the owner has not closed it for");
        click(&mut r, button_key());
        r.ui.flush_state();
        assert!(rustam_state::Store::open(file).0.state().ask_closed.is_empty(), "opened again: nothing is kept");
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
        let ask_id = r.ui.questions.list("s1")[0].sending.map(|(id, _)| id).expect("waits for the session's answer");
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: ask_id, refused: Some("Claude Code is not at its input box".into()) }), &mut r.cx);
        assert_eq!(toast(&mut r).as_deref(), Some("Claude Code is not at its input box"));
        assert_eq!(r.ui.questions.count("s1"), 3, "the set stays");
        assert!(files(&root, "s1") >= 1);
        click(&mut r, send_key(&id));
        let ask_id = r.ui.questions.list("s1")[0].sending.unwrap().0;
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: ask_id, refused: None }), &mut r.cx);
        assert_eq!(r.ui.questions.count("s1"), 0);
        assert_eq!(files(&root, "s1"), 0, "both files went");
        assert!(r.ui.laid.get(panel_key()).is_none() && r.ui.laid.get(button_key()).is_some(), "the panel the set opened goes with it");
        assert!(r.ui.term_keys(), "the keyboard is the terminal's again");
    }

    /// The panel's places, the terminal and the window's nodes hand the keyboard over with exactly one of them holding it:
    /// a click in a field, Tab, Esc, a click in the terminal, a click on a list, the panel's button closing it.
    #[test]
    fn the_panel_and_the_terminal_hand_the_keyboard_over_with_exactly_one_holding_it() {
        use crate::ui::{Holder, Keyboard, keyboard::tests::one_holder};
        let (mut r, root, _) = window("ask-one-holder");
        let id = ask(&mut r, &root, "s1", &input());
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Terminal), "the chosen row's terminal");
        click(&mut r, field_key(&id, 0));
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Questions(Spot::Field(0, 0))), "a click in a field");
        key(&mut r, 0xff09, None, Modifiers::default());
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Questions(Spot::SendOne(0, 0))), "Tab walks the panel");
        key(&mut r, 0xff1b, None, Modifiers::default());
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Terminal), "Esc: the terminal");
        click(&mut r, field_key(&id, 0));
        click(&mut r, crate::ui::view::TERM_VIEW);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Terminal), "a click in the terminal takes it from the field");
        click(&mut r, field_key(&id, 0));
        click(&mut r, crate::ui::view::project_key(0));
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Terminal), "a click on the project list: the field gives it up and the shown tab has it");
        click(&mut r, field_key(&id, 0));
        click(&mut r, button_key());
        assert!(r.ui.laid.get(panel_key()).is_none(), "the button closed the panel");
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Terminal), "closed, the keyboard is the terminal's");
        // a window too narrow for the panel: its place holds the keyboard no more
        let (mut r, root, _) = window("ask-one-holder-narrow");
        let id = ask(&mut r, &root, "s1", &input());
        click(&mut r, field_key(&id, 0));
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Questions(Spot::Field(0, 0))));
        // as in `without_room_the_open_panel_does_not_stand…`: the bar's least and 760 px leave no room for the panel
        r.ui.state.bar_least = 500.0;
        r.ui.state.viewport.w = 760;
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(panel_key()).is_none(), "the panel does not stand: {:?}", r.ui.state.room());
        assert_eq!(r.ui.keys, Holder::Terminal, "the place that is not on screen gave the keyboard up to the shown tab");
    }
    #[test]
    fn keys_walk_the_panel_mark_with_space_send_with_ctrl_enter_and_esc_gives_the_terminal_back() {
        let (mut r, root, sent) = window("ask-keys");
        let id = ask(&mut r, &root, "s1", &input());
        click(&mut r, field_key(&id, 0));
        assert!(r.ui.ask_keys() && !r.ui.term_keys(), "a click in a field gives it the keyboard");
        key(&mut r, 0x61, Some("a"), Modifiers::default());
        key(&mut r, 0xff0d, None, Modifiers::default());
        key(&mut r, 0x62, Some("b"), Modifiers::default());
        assert_eq!(r.ui.questions.list("s1")[0].cards[0].field.text(), "a\nb", "Enter is a new line in the field");
        for _ in 0..3 { key(&mut r, 0xff09, None, Modifiers::default()); }
        assert_eq!(r.ui.ask_spot(), Some(Spot::Choice(0, 1, 0)), "past the question's own Send and Dismiss");
        key(&mut r, 0x20, Some(" "), Modifiers::default());
        assert!(r.ui.questions.list("s1")[0].cards[1].chosen[0]);
        for _ in 0..3 { key(&mut r, 0xfe20, None, Modifiers { shift: true, ..Modifiers::default() }); }
        assert_eq!(r.ui.ask_spot(), Some(Spot::Field(0, 0)));
        key(&mut r, 0xff1b, None, Modifiers::default());
        assert!(r.ui.term_keys() && !r.ui.ask_keys());
        assert!(r.ui.laid.get(panel_key()).is_some(), "Esc leaves the panel open");
        click(&mut r, option_key(&id, 0, 0));
        key(&mut r, 0xff0d, None, Modifiers { ctrl: true, ..Modifiers::default() });
        assert_eq!(sent.borrow().len(), 1, "Ctrl+Enter sends");
    }

    /// RU-106 (2), the click: a field whose top edge only shows at the panel's bottom takes the keyboard by a click there,
    /// and the panel scrolls so the field stands whole in view, as Tab brings it (it stayed cut by the edge).
    #[test]
    fn a_field_clicked_at_the_panels_edge_comes_into_view() {
        let (mut r, root, _) = window("ask-click-reveal");
        let many = Input { title: None, questions: (0..14).map(|i| q(&format!("Question {i}?"), &["Yes", "No"], false)).collect() };
        let id = ask(&mut r, &root, "s1", &many);
        let view = r.ui.laid.get(scroll_key()).unwrap().inner;
        let below = (0..14).map(|n| field_key(&id, n)).find(|k| r.ui.laid.get(*k).is_some_and(|i| i.rect.y > view.y + view.h)).expect("a field below the view");
        let field = r.ui.laid.get(below).unwrap().rect;
        r.ui.state.tree.scroll.insert(scroll_key(), rustam_tree::Offset { x: 0, y: field.y - (view.y + view.h - 12) });
        r.ui.rebuild(&mut r.cx);
        let field = r.ui.laid.get(below).unwrap().rect;
        assert!(field.y < view.y + view.h && field.y + field.h > view.y + view.h, "the field is cut by the view's bottom: {field:?} in {view:?}");
        let at = (f64::from(field.x + 30), f64::from(view.y + view.h - 6));
        r.ui.event(InputEvent::PointerMove { x: at.0, y: at.1 }, &mut r.cx);
        for pressed in [true, false] { r.ui.event(InputEvent::PointerButton { x: at.0, y: at.1, button: 0x110, pressed }, &mut r.cx); }
        assert_eq!(r.ui.questions.spot_key("s1", r.ui.ask_spot().expect("the click gave a field the keyboard")), Some(below));
        let field = r.ui.laid.get(below).unwrap().rect;
        assert!(field.y >= view.y && field.y + field.h <= view.y + view.h, "the clicked field stands whole in view: {field:?} in {view:?}");
    }
    #[test]
    fn tab_scrolls_the_panel_to_the_place_that_takes_the_keyboard() {
        let (mut r, root, _) = window("ask-tab-scroll");
        let many = Input { title: None, questions: (0..14).map(|i| q(&format!("Question {i}?"), &["Yes", "No"], false)).collect() };
        let id = ask(&mut r, &root, "s1", &many);
        click(&mut r, field_key(&id, 0));
        let inside = |r: &Rig, key: Key| {
            let (view, item) = (r.ui.laid.get(scroll_key()).unwrap().inner, r.ui.laid.get(key).unwrap().rect);
            item.y >= view.y && item.y + item.h <= view.y + view.h
        };
        // Down to the last question's field: each place Tab gives the keyboard to is in view.
        // Each question: two options, the field, its Send and Dismiss.
        for _ in 0..(13 * 5) {
            key(&mut r, 0xff09, None, Modifiers::default());
            let spot = r.ui.ask_spot().unwrap();
            let k = r.ui.questions.spot_key("s1", spot).unwrap();
            assert!(inside(&r, k), "{spot:?} is in view");
        }
        assert_eq!(r.ui.ask_spot(), Some(Spot::Field(0, 13)));
        assert!(r.ui.state.tree.scroll.get(&scroll_key()).is_some_and(|o| o.y > 0), "the panel scrolled");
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

    fn node(r: &Rig, key: Key) -> Option<&Node> {
        fn find(n: &Node, k: Key) -> Option<&Node> { if n.key == k { return Some(n); } n.children.iter().find_map(|c| find(c, k)) }
        find(&r.ui.root, key)
    }
    /// A button's label and its size.
    fn label(r: &Rig, key: Key) -> Option<(String, f32)> {
        match &node(r, key)?.children.first()?.kind {
            Kind::Leaf(Leaf::Text(spec)) => Some((spec.spans.iter().map(|s| s.text.as_str()).collect(), spec.spans.first()?.size)),
            _ => None,
        }
    }
    fn laid(r: &Rig, key: Key) -> bool { r.ui.laid.get(key).is_some() }
    /// The drawn chevron under `key` (an image leaf with the chevron's source, under the control's own key) and every
    /// text leaf under the control, which must carry no triangle glyph.
    fn chevron_and_texts(r: &Rig, control: Key, chevron_key: Key) -> (Option<super::super::icons::Chevron>, Vec<String>) {
        fn texts(n: &Node, out: &mut Vec<String>) {
            if let Kind::Leaf(Leaf::Text(spec)) = &n.kind { out.push(spec.spans.iter().map(|s| s.text.as_str()).collect()); }
            for c in &n.children { texts(c, out); }
        }
        let kind = match node(r, chevron_key).map(|n| &n.kind) { Some(Kind::Leaf(Leaf::Image(spec))) => super::super::icons::Chevron::of(&spec.source), _ => None };
        let mut out = Vec::new();
        texts(node(r, control).expect("the control is in the tree"), &mut out);
        assert!(out.iter().all(|t| !t.contains(['▸', '▾', '▴', '◂', '▼', '▶', '▲', '◀'])), "a triangle glyph in {out:?}");
        (kind, out)
    }
    fn accept(r: &mut Rig, session: &str) {
        let id = r.ui.questions.list(session)[0].sending.map(|(id, _)| id).expect("waits for the session's answer");
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted(session.into(), rustam_proto::Pasted { id, refused: None }), &mut r.cx);
    }

    /// Critic 5 (C12): while a paste of a set waits for the session, its «Dismiss» buttons are dimmed and pressing them, or
    /// their script steps, drops nothing; the answer refused, they work again.
    #[test]
    fn nothing_of_a_set_is_dismissed_while_its_paste_waits_for_the_session() {
        let (mut r, root, _sent) = window("ask-dismiss-busy");
        let id = ask(&mut r, &root, "s1", &input());
        click(&mut r, send_key(&id));
        assert!(r.ui.questions.list("s1")[0].sending.is_some());
        let disabled = |r: &Rig, key: Key| node(r, key).is_some_and(|n| n.behave.disabled);
        assert!(disabled(&r, dismiss_key(&id)) && disabled(&r, dismiss_one_key(&id, 0)), "the dismiss buttons are dimmed");
        for step in [Step::DismissOne(0, 0), Step::Dismiss(0), Step::Dismiss(0), Step::DismissYes(0)] {
            r.ui.run_script(super::super::ScriptAction::Ask(step), &mut r.cx);
        }
        assert_eq!(r.ui.questions.count("s1"), 3, "no question went while the paste waits");
        let ask_id = r.ui.questions.list("s1")[0].sending.unwrap().0;
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: ask_id, refused: Some("busy".into()) }), &mut r.cx);
        assert!(!disabled(&r, dismiss_key(&id)), "refused, the set can be dismissed again");
        click(&mut r, dismiss_one_key(&id, 0));
        assert_eq!(r.ui.questions.count("s1"), 2);
    }
    /// Critic 5 (C11): the pair under a set stands nearer to its own set than to the heading of the next one.
    #[test]
    fn the_pair_under_a_set_stands_apart_from_the_next_sets_heading() {
        let (mut r, root, _sent) = window("ask-set-gap");
        let first = ask(&mut r, &root, "s1", &input());
        let second = ask(&mut r, &root, "s1", &input());
        let rect = |r: &Rig, key: Key| r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect;
        let line = rect(&r, set_key(&first).child_text("line"));
        let send = rect(&r, send_key(&first));
        let next = rect(&r, set_key(&second).child_text("title"));
        let over = send.y - (line.y + line.h);
        let under = next.y - (send.y + send.h);
        assert!(under >= over + 12, "the room under the pair ({under}) is clearly wider than over it ({over})");
    }
    /// The owner's word (3.12): «Send» of one question sends the answer to it alone, under the set's heading and its own
    /// number; taken, that question goes and the others stay, with their numbers. «Send all» then sends the rest.
    #[test]
    fn send_of_one_question_pastes_its_answer_alone_and_only_that_question_goes() {
        let (mut r, root, sent) = window("ask-send-one");
        let id = ask(&mut r, &root, "s1", &input());
        click(&mut r, option_key(&id, 0, 1));
        r.ui.run_script(super::super::ScriptAction::Ask(Step::Type(0, 2, "see the log".into())), &mut r.cx);
        click(&mut r, send_one_key(&id, 2));
        assert_eq!(sent.borrow().last().cloned(), Some(("s1".to_owned(), "Answers to your questions: Plan\n\n3. Anything else?\n   see the log".to_owned())));
        assert_eq!(r.ui.questions.list("s1")[0].sending.map(|(_, part)| part), Some(Part::One(2)));
        assert_eq!(label(&r, send_one_key(&id, 2)).map(|l| l.0).as_deref(), Some("Sending…"), "the pressed one says it is sending");
        assert_eq!(label(&r, send_key(&id)).map(|l| l.0).as_deref(), Some("Send all"));
        // A refusal keeps all three.
        let ask_id = r.ui.questions.list("s1")[0].sending.unwrap().0;
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: ask_id, refused: Some("busy".into()) }), &mut r.cx);
        assert_eq!(r.ui.questions.count("s1"), 3);
        click(&mut r, send_one_key(&id, 2));
        accept(&mut r, "s1");
        assert_eq!(r.ui.questions.count("s1"), 2, "only that question went");
        assert!(!laid(&r, question_key(&id, 2)) && laid(&r, question_key(&id, 0)) && laid(&r, question_key(&id, 1)), "the others stay");
        assert!(laid(&r, panel_key()), "the panel stays");
        let short = |r: &Rig, q: usize| node(r, question_key(&id, q).child_text("short")).and_then(|n| match &n.kind { Kind::Leaf(Leaf::Text(s)) => Some(s.spans[0].text.clone()), _ => None });
        assert_eq!(short(&r, 1).as_deref(), Some("2. What to keep?"), "the others keep their numbers");
        // A second set of the session is numbered from 1, as its answer is (critic 5, third pass: it showed 4 and 5).
        let second = ask(&mut r, &root, "s1", &Input { title: None, questions: vec![q("Where?", &[], false), q("When?", &[], false)] });
        let short_of = |r: &Rig, q: usize| node(r, question_key(&second, q).child_text("short")).and_then(|n| match &n.kind { Kind::Leaf(Leaf::Text(s)) => Some(s.spans[0].text.clone()), _ => None });
        assert_eq!((short_of(&r, 0).as_deref(), short_of(&r, 1).as_deref()), (Some("1. Where?"), Some("2. When?")));
        click(&mut r, dismiss_one_key(&second, 0));
        assert_eq!(short_of(&r, 1).as_deref(), Some("2. When?"), "its number stays when the first went");
        click(&mut r, dismiss_key(&second));
        assert_eq!(r.ui.questions.count("s1"), 2, "the second set is gone, the first keeps its two");
        assert_eq!(store::read_draft(&root, "s1", &id).done, vec![2], "the draft says which went");
        assert_eq!(files(&root, "s1"), 2, "the set's file stays, with its draft");
        assert_eq!(r.ui.questions.count("s1"), 2);
        click(&mut r, send_key(&id));
        assert_eq!(sent.borrow().last().map(|s| s.1.clone()).as_deref(), Some("Answers to your questions: Plan\n\n1. Which way?\n   Chosen: Right\n\n2. What to keep?\n   (no answer)"), "«Send all» sends the rest");
        accept(&mut r, "s1");
        assert_eq!((r.ui.questions.count("s1"), files(&root, "s1")), (0, 0), "all gone: both files go");
        // A shell takes one question's answer at once.
        click(&mut r, session_key(4));
        let id = ask(&mut r, &root, "s4", &Input { title: None, questions: vec![q("Go?", &[], false), q("Now?", &[], false)] });
        let before = sent.borrow().len();
        click(&mut r, send_one_key(&id, 0));
        assert_eq!(sent.borrow().len(), before, "no paste is asked of the session");
        assert_eq!(r.ui.questions.count("s4"), 1);
    }

    /// «Dismiss» of one question drops it alone, without asking; a window that starts again does not show it; the last
    /// question left has the set's pair only, which drops the set without asking.
    #[test]
    fn dismiss_of_one_question_drops_it_alone_and_the_last_one_left_has_one_pair() {
        let (mut r, root, sent) = window("ask-dismiss-one");
        let id = ask(&mut r, &root, "s1", &input());
        click(&mut r, dismiss_one_key(&id, 1));
        assert_eq!(r.ui.questions.count("s1"), 2, "one went");
        assert!(r.ui.questions.confirm.is_none() && !laid(&r, confirm_key(&id)), "nothing is asked");
        assert!(!laid(&r, question_key(&id, 1)) && laid(&r, question_key(&id, 0)) && laid(&r, question_key(&id, 2)));
        assert!(sent.borrow().is_empty());
        let mut again = Questions::default();
        again.set_root(Some(root.clone()));
        again.reread_all();
        assert_eq!(again.count("s1"), 2, "a new window does not show it");
        click(&mut r, dismiss_one_key(&id, 0));
        assert_eq!(r.ui.questions.count("s1"), 1);
        assert!(!laid(&r, send_one_key(&id, 2)) && !laid(&r, dismiss_one_key(&id, 2)), "the last question has no pair of its own");
        assert_eq!(label(&r, send_key(&id)).map(|l| l.0).as_deref(), Some("Send"));
        assert_eq!(label(&r, dismiss_key(&id)).map(|l| l.0).as_deref(), Some("Dismiss"));
        click(&mut r, dismiss_key(&id));
        assert_eq!((r.ui.questions.count("s1"), files(&root, "s1")), (0, 0), "one question: no asking, the set goes");
        // A set whose every question was done one by one, its files left behind, is over when it is read.
        let left = store::write_set(&root, "s1", &input(), SystemTime::now()).unwrap();
        store::write_draft(&root, "s1", &left, &Draft { answers: Vec::new(), done: vec![0, 1, 2], ..Draft::default() }).unwrap();
        let mut again = Questions::default();
        again.set_root(Some(root.clone()));
        again.reread_all();
        assert_eq!((again.count("s1"), files(&root, "s1")), (0, 0));
    }

    /// «Dismiss all» of two questions or more asks in a line of the panel; «Cancel», another press or the keyboard's
    /// second press keeps the set; «Dismiss all» of the line drops it.
    #[test]
    fn dismiss_all_asks_first_in_the_panel_and_only_its_yes_drops_the_set() {
        let (mut r, root, _) = window("ask-dismiss-all");
        let id = ask(&mut r, &root, "s1", &input());
        assert_eq!(label(&r, dismiss_key(&id)).map(|l| l.0).as_deref(), Some("Dismiss all"));
        click(&mut r, dismiss_key(&id));
        assert_eq!(r.ui.questions.count("s1"), 3, "nothing went yet");
        let text = node(&r, confirm_key(&id).child_text("text")).and_then(|n| match &n.kind { Kind::Leaf(Leaf::Text(s)) => Some(s.spans[0].text.clone()), _ => None });
        assert_eq!(text.as_deref(), Some("Dismiss all 3 questions?"));
        assert!(laid(&r, confirm_yes_key(&id)) && laid(&r, confirm_no_key(&id)) && !laid(&r, dismiss_key(&id)) && !laid(&r, send_key(&id)));
        assert_eq!(label(&r, confirm_yes_key(&id)).map(|l| l.0).as_deref(), Some("Dismiss all"));
        assert_eq!(label(&r, confirm_no_key(&id)).map(|l| l.0).as_deref(), Some("Cancel"));
        click(&mut r, confirm_no_key(&id));
        assert!(laid(&r, dismiss_key(&id)) && !laid(&r, confirm_key(&id)) && r.ui.questions.count("s1") == 3, "Cancel keeps the set");
        click(&mut r, dismiss_key(&id));
        click(&mut r, option_key(&id, 0, 0));
        assert!(!laid(&r, confirm_key(&id)), "another press ends the asking");
        // The keyboard: Space on «Dismiss all» asks and moves to «Cancel», so a second Space drops nothing.
        click(&mut r, field_key(&id, 2));
        for _ in 0..5 { key(&mut r, 0xff09, None, Modifiers::default()); }
        assert_eq!(r.ui.ask_spot(), Some(Spot::Dismiss(0)), "past «+» of the owner's cards, which stand over the foot");
        key(&mut r, 0x20, Some(" "), Modifiers::default());
        assert_eq!(r.ui.ask_spot(), Some(Spot::DismissNo(0)));
        key(&mut r, 0x20, Some(" "), Modifiers::default());
        assert_eq!((r.ui.ask_spot(), r.ui.questions.count("s1")), (Some(Spot::Dismiss(0)), 3), "Cancel: back on «Dismiss all»");
        r.ui.run_script(super::super::ScriptAction::Ask(Step::Dismiss(0)), &mut r.cx);
        assert!(r.ui.run_script(super::super::ScriptAction::Ask(Step::DismissYes(0)), &mut r.cx) != (0, 0));
        assert_eq!((r.ui.questions.count("s1"), files(&root, "s1")), (0, 0), "its yes drops the set");
        assert!(r.ui.term_keys());
    }

    /// The set's pair is apart from the last card and a step bigger and brighter than a question's; a set of one question
    /// has that pair only.
    #[test]
    fn the_sets_pair_stands_apart_bigger_and_brighter_and_a_set_of_one_question_has_only_it() {
        let (mut r, root, _) = window("ask-pairs");
        let id = ask(&mut r, &root, "s1", &input());
        let (one, all) = (r.ui.laid.get(send_one_key(&id, 2)).unwrap().rect, r.ui.laid.get(send_key(&id)).unwrap().rect);
        assert!(all.h > one.h && all.w >= one.w, "bigger: {all:?} against {one:?}");
        assert!(label(&r, send_key(&id)).unwrap().1 > label(&r, send_one_key(&id, 2)).unwrap().1, "a bigger label");
        let ground = |r: &Rig, key: Key| node(r, key).and_then(|n| n.style.fill.as_ref()).map(|f| f.normal).unwrap();
        let light = |c: rustam_tree::Color| u32::from(c.r) + u32::from(c.g) + u32::from(c.b);
        assert!(light(ground(&r, send_key(&id))) > light(ground(&r, send_one_key(&id, 2))), "Send all is brighter");
        assert!(light(ground(&r, dismiss_key(&id))) > light(ground(&r, dismiss_one_key(&id, 2))), "Dismiss all is brighter");
        let card = r.ui.laid.get(question_key(&id, 2)).unwrap().rect;
        assert!(all.y >= card.bottom() + 14, "apart from the last card: {all:?} under {card:?}");
        assert!(laid(&r, set_key(&id).child_text("line")), "past a line");
        assert_eq!(label(&r, send_key(&id)).map(|l| l.0).as_deref(), Some("Send all"));
        let single = ask(&mut r, &root, "s1", &Input { title: None, questions: vec![q("Go?", &["Yes", "No"], false)] });
        assert!(!laid(&r, send_one_key(&single, 0)) && !laid(&r, dismiss_one_key(&single, 0)), "one question: one pair");
        assert_eq!(label(&r, send_key(&single)).map(|l| l.0).as_deref(), Some("Send"));
        assert_eq!(label(&r, dismiss_key(&single)).map(|l| l.0).as_deref(), Some("Dismiss"));
        assert_eq!(r.ui.laid.get(send_key(&single)).unwrap().rect.h, all.h, "in the set's look");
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
        const WORK_LEAST: f32 = 440.0;
        let mut state = ViewState { ask_open: true, ask_width: WIDTH, bar_least: WORK_LEAST, ..ViewState::default() };
        assert_eq!(state.shown_ask(), WIDTH, "a wide window: the whole width");
        state.viewport.w = 1150;
        let work = |s: &ViewState| s.work_width_px() as f32;
        assert!(state.shown_ask() < WIDTH && state.shown_ask() >= MIN_WIDTH, "{}", state.shown_ask());
        assert!(work(&state) >= WORK_LEAST - 1.0, "the work area keeps the bar's least: {}", work(&state));
        state.viewport.w = 900;
        assert_eq!(state.shown_ask(), MIN_WIDTH, "the panel at its least, the columns give");
        assert!(work(&state) >= WORK_LEAST - 1.0, "narrower: the columns give too ({})", work(&state));
        state.viewport.w = 650;
        assert!(!state.ask_stands(), "narrower still: no room for the panel at its least, it does not stand");
        assert!(state.ask_open, "the owner's open is kept");
        assert!(work(&state) >= crate::ui::columns::MIN_WORK - 1.0, "the work area keeps its least without the panel ({})", work(&state));
        state.ask_open = false;
        assert_eq!(state.shown_ask(), 0.0);
    }

    #[test]
    fn without_room_the_open_panel_does_not_stand_its_buttons_stay_and_it_comes_back_and_nothing_is_measured_twice() {
        let (mut r, root, _) = window("ask-no-room");
        ask(&mut r, &root, "s1", &input());
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(divider_key()).is_some(), "a wide window: the panel stands");
        // The bar's least is measured once: a layout that changes nothing of the bar does not measure it again.
        r.ui.state.bar_least = 500.0;
        r.ui.rebuild(&mut r.cx);
        assert_eq!(r.ui.state.bar_least, 500.0, "not measured again");
        // At 760 the columns at their least and the work area at 500 leave no room for the panel at its least.
        r.ui.state.viewport.w = 760;
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(divider_key()).is_none() && r.ui.laid.get(panel_key()).is_none(), "the panel does not stand");
        assert!(r.ui.state.ask_open && r.ui.questions.open_for("s1"), "the owner's open is kept");
        let button = r.ui.laid.get(button_key()).expect("the button stays in the bar");
        assert!(!button.behave.disabled && button.behave.click, "the button is not muted: a click on it makes the panel stand: {:?}", button.behave);
        assert!(r.ui.state.column_least[1] > 0.0, "a narrow window measured the columns' least");
        assert!(r.ui.state.work_width_px() >= 500, "the bar keeps its buttons and their dot: {}", r.ui.state.work_width_px());
        let least = r.ui.state.column_least;
        r.ui.state.column_least = [999.0, 999.0];
        r.ui.rebuild(&mut r.cx);
        assert_eq!(r.ui.state.column_least, [999.0, 999.0], "the same rows are not measured again");
        r.ui.state.column_least = least;
        // Wide again: the panel stands at the owner's width, the columns at theirs.
        r.ui.state.viewport.w = 1405;
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(divider_key()).is_some(), "the panel comes back");
        assert_eq!(r.ui.state.shown_ask(), WIDTH);
        // Another scale changes the bar: it is measured again.
        r.ui.state.scale120 = 240;
        r.ui.rebuild(&mut r.cx);
        assert_ne!(r.ui.state.bar_least, 500.0, "measured at the new scale");
    }

    /// The lead's decision (26.11, w6-cols3): with no right panel open the bar over the terminal is measured too and the
    /// work area keeps it, so at 640 «Questions», «Reports» and «Close» stay whole in the window. The rig's font needs less
    /// than the live one (86 px against 280): the live bar's 280 is set as the measured value, which the cache keeps.
    #[test]
    fn with_the_panel_closed_the_bar_keeps_questions_reports_and_close_whole_in_a_narrow_window() {
        let (mut r, _, _) = window("ask-closed-bar");
        assert!(!r.ui.state.ask_open);
        assert!(r.ui.state.bar_least > 0.0, "the bar is measured with the panel closed");
        r.ui.state.project_width = 300.0;
        r.ui.state.session_width = 250.0;
        r.ui.state.viewport.w = 640;
        r.ui.rebuild(&mut r.cx);
        r.ui.state.bar_least = 280.0;
        r.ui.rebuild(&mut r.cx);
        assert_eq!(r.ui.state.bar_least, 280.0, "the bar did not change: not measured again");
        assert!(r.ui.state.work_width_px() >= 280, "the work area keeps the bar's least: {}", r.ui.state.work_width_px());
        for key in [button_key(), super::super::report::button_key(), super::super::bar::Act::Close.key()] {
            let item = r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} in the bar"));
            assert!(item.clip.intersect(item.rect) == item.rect && item.rect.x + item.rect.w <= r.ui.state.viewport.w, "{key:?} whole in the window: {:?} {:?}", item.rect, item.clip);
        }
        assert_eq!((r.ui.state.project_width, r.ui.state.session_width), (300.0, 250.0), "the owner's widths are kept");
    }

    /// The rig measures text narrower than the window's font (its bar needs 86 px where the live one needs 280): the
    /// columns' least is set as wide as leaves the panel no room at 760 and 640 beside the work area's own least, as the
    /// live window's bar does. The rows are not measured again while they stay the same (`ViewState::measured`).
    fn live_least(r: &mut Rig) {
        r.ui.rebuild(&mut r.cx);
        r.ui.state.column_least = [180.0, 140.0];
        r.ui.rebuild(&mut r.cx);
    }
    fn rail(r: &Rig, key: &str) -> bool {
        r.ui.laid.get(Key::from_text(key)).expect("the column is laid out").rect.w == rustam_tree::logical_px(super::super::columns::RAIL, r.ui.state.scale120)
    }

    /// The lead's decision (26.11, w5-cols2): the owner's click of «Questions» opens the panel in any window. At 760 and
    /// 640 the panel that opened by itself gives way; the click makes it stand, the project column folding to its rail, the
    /// owner's own columns unchanged; closed, the columns come back at his widths.
    #[test]
    fn a_click_of_the_button_makes_the_panel_stand_in_a_narrow_window_the_columns_folding_for_it_and_back_when_closed() {
        for w in [760, 640] {
            let (mut r, root, _) = window(&format!("ask-insist-{w}"));
            r.ui.state.viewport.w = w;
            let id = ask(&mut r, &root, "s1", &input());
            live_least(&mut r);
            let owner = (r.ui.state.projects_column(), r.ui.state.sessions_column());
            assert!(r.ui.laid.get(panel_key()).is_none() && !rail(&r, "projects-panel"), "{w}: opened by itself, the panel gives way and nothing folds");
            click(&mut r, button_key());            assert!(r.ui.laid.get(panel_key()).is_some() && r.ui.laid.get(field_key(&id, 0)).is_some(), "{w}: clicked, the panel stands with the set");
            assert!(rail(&r, "projects-panel"), "{w}: the project column folded for it");
            assert!(r.ui.state.shown_ask() >= MIN_WIDTH, "{w}: {}", r.ui.state.shown_ask());
            assert!(r.ui.state.work_width_px() >= crate::ui::columns::MIN_WORK as i32 - 1, "{w}: {}", r.ui.state.work_width_px());
            assert_eq!((r.ui.state.projects_column(), r.ui.state.sessions_column()), owner, "{w}: the owner's columns are not changed");
            click(&mut r, button_key());
            assert!(r.ui.laid.get(panel_key()).is_none(), "{w}: closed");
            assert!(!rail(&r, "projects-panel") && !rail(&r, "sessions-panel"), "{w}: the columns came back");
            assert_eq!(r.ui.state.shown_columns(), owner, "{w}: at the owner's widths");
            assert!(r.ui.state.ask_insisted.is_empty(), "the asking went with the panel");
        }
    }

    /// «›» on a rail the panel folded takes the column back: the panel gives way as one that opened by itself, its button
    /// stays and a click makes it stand again.
    #[test]
    fn the_fold_button_on_a_rail_the_panel_folded_takes_the_column_back() {
        let (mut r, root, _) = window("ask-insist-fold");
        r.ui.state.viewport.w = 760;
        ask(&mut r, &root, "s1", &input());
        live_least(&mut r);
        click(&mut r, button_key());
        assert!(r.ui.laid.get(panel_key()).is_some() && rail(&r, "projects-panel"));
        click(&mut r, Key::from_text("fold-projects"));
        assert!(r.ui.laid.get(panel_key()).is_none() && !rail(&r, "projects-panel"), "the column is back, the panel gave way");
        assert!(!r.ui.state.project_folded && r.ui.questions.open_for("s1"), "neither the owner's column nor the panel's open changed");
        click(&mut r, button_key());
        assert!(r.ui.laid.get(panel_key()).is_some() && rail(&r, "projects-panel"), "asked again, it stands");
    }

    /// «Show» of a notice in a narrow window: the tab, and its panel standing with the set. The selection changes the rows,
    /// so the rig's own least widths stand: its 560 is the squeeze the live window has at 640.
    #[test]
    fn show_on_a_notice_in_a_narrow_window_makes_the_panel_stand_with_the_set() {
        
        let (mut r, root, _) = window("ask-insist-show");
        r.ui.state.viewport.w = 560;
        r.ui.rebuild(&mut r.cx);
        let id = ask(&mut r, &root, "s4", &Input { title: None, questions: vec![q("Go?", &[], false)] });
        assert_eq!(r.ui.notices.words(), ["1 question from «shell» in p"]);
        r.ui.rebuild(&mut r.cx);
        let show = super::super::notices::show_key(r.ui.notices.newest().expect("a notice").order);
        click(&mut r, show);
        assert_eq!(r.ui.state.selected_session, Some(4), "its tab is shown");
        assert!(r.ui.laid.get(panel_key()).is_some() && r.ui.laid.get(field_key(&id, 0)).is_some(), "the panel stands with the set");
        // Two rails leave it no room beside the work area here: it lies over the work area (`fold.rs`).
        assert!(r.ui.state.room().over, "the panel lies over the work area: {:?}", r.ui.state.room());
        // Without the owner's asking the same window gives the panel no room: a set that opens by itself gives way.
        r.ui.state.ask_insisted.clear();
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(panel_key()).is_none() && !rail(&r, "projects-panel"), "opened by itself, it gives way");
    }

    #[test]
    fn the_script_steps_are_read() {
        assert_eq!(parse_step("ask-toggle"), Some(Ok(Step::Toggle)));
        assert_eq!(parse_step("ask-choose 0 1 2"), Some(Ok(Step::Choose(0, 1, 2))));
        assert_eq!(parse_step("ask-type 0 2 one\\ntwo"), Some(Ok(Step::Type(0, 2, "one\ntwo".into()))));
        assert_eq!(parse_step("ask-details 1 0"), Some(Ok(Step::Details(1, 0))));
        assert_eq!(parse_step("ask-send 0"), Some(Ok(Step::Send(0))));
        assert_eq!(parse_step("ask-dismiss 0"), Some(Ok(Step::Dismiss(0))));
        assert_eq!(parse_step("ask-send-one 0 2"), Some(Ok(Step::SendOne(0, 2))));
        assert_eq!(parse_step("ask-dismiss-one 1 0"), Some(Ok(Step::DismissOne(1, 0))));
        assert_eq!(parse_step("ask-dismiss-yes 0"), Some(Ok(Step::DismissYes(0))));
        assert_eq!(parse_step("ask-dismiss-no 0"), Some(Ok(Step::DismissNo(0))));
        assert!(matches!(parse_step("ask-send-one 0"), Some(Err(_))));
        assert!(matches!(parse_step("ask-choose 0"), Some(Err(_))));
        assert_eq!(parse_step("ask-own-add"), Some(Ok(Step::OwnAdd)));
        assert_eq!(parse_step("ask-own-type 1 первый\\nвторой"), Some(Ok(Step::OwnType(1, "первый\nвторой".into()))));
        assert_eq!(parse_step("ask-own-remove 2"), Some(Ok(Step::OwnRemove(2))));
        assert_eq!(parse_step("ask-own-send"), Some(Ok(Step::OwnSend)));
        assert!(matches!(parse_step("ask-own-type x"), Some(Err(_))));
        assert_eq!(parse_step("ask-voice-hold 1"), Some(Ok(Step::VoiceHold(1))));
        assert_eq!(parse_step("ask-voice-heard 0.5"), Some(Ok(Step::VoiceHeard(0.5, None))));
        assert_eq!(parse_step("ask-voice-heard 0.25 привет мир"), Some(Ok(Step::VoiceHeard(0.25, Some("привет мир".into())))));
        assert!(matches!(parse_step("ask-voice-heard loud"), Some(Err(_))));
        assert_eq!(parse_step("quick-open"), None);
    }

    fn own(r: &Rig, session: &str) -> Vec<(u64, String)> { r.ui.questions.own_cards(session).iter().map(|c| (c.n, c.field.text())).collect() }
    fn step(r: &mut Rig, step: Step) { r.ui.run_script(super::super::ScriptAction::Ask(step), &mut r.cx); }
    fn own_type(r: &mut Rig, i: usize, text: &str) { r.ui.run_script(super::super::ScriptAction::Ask(Step::OwnType(i, text.into())), &mut r.cx); }
    fn texts(r: &Rig, session: &str) -> Vec<String> { own(r, session).into_iter().map(|(_, t)| t).collect() }

    #[test]
    fn the_button_stands_without_questions_and_opens_the_panel_with_a_first_card_to_write_in() {
        let (mut r, _root, _) = window("ask-own-open");
        let label = |n: Option<Node>| n.and_then(|n| n.children.into_iter().next()).and_then(|l| match l.kind { Kind::Leaf(Leaf::Text(spec)) => Some(spec.spans.into_iter().map(|s| s.text).collect::<String>()), _ => None });
        assert!(r.ui.laid.get(button_key()).is_some() && r.ui.laid.get(panel_key()).is_none());
        assert_eq!(label(r.ui.ask_parts().1).as_deref(), Some("Questions"), "no number without questions");
        assert_eq!(label(Some(button(3, false))).as_deref(), Some("Questions 3"));
        click(&mut r, button_key());
        assert!(r.ui.laid.get(panel_key()).is_some(), "the button opens the panel without questions");
        let cards = own(&r, "s1");
        assert_eq!(cards.len(), 1, "an empty panel gives the first card by itself");
        assert_eq!(r.ui.ask_spot(), Some(Spot::Own(cards[0].0)));
        assert!(r.ui.ask_keys() && !r.ui.term_keys(), "with the keyboard in it");
        assert!(r.ui.laid.get(own_field_key(cards[0].0)).is_some() && r.ui.laid.get(own_add_key()).is_some() && r.ui.laid.get(own_send_key()).is_some());
        assert!(r.ui.laid.get(session_key(1).child_text("ask")).is_none(), "the row's mark is only for Claude's questions");
        key(&mut r, 0x61, Some("a"), Modifiers::default());
        assert_eq!(texts(&r, "s1"), ["a"]);
        click(&mut r, button_key());
        assert!(r.ui.laid.get(panel_key()).is_none() && r.ui.term_keys(), "and closes it");
        click(&mut r, session_key(4));
        click(&mut r, session_key(1));
        assert!(r.ui.laid.get(panel_key()).is_none(), "closed stays closed");
        click(&mut r, button_key());
        assert_eq!(texts(&r, "s1"), ["a"], "the card is kept, and no second one comes by itself");
        // Opened by the owner, it stays open after the last set of Claude goes.
        let root = r.ui.questions.root.clone().unwrap();
        let id = ask(&mut r, &root, "s1", &Input { title: None, questions: vec![q("Go?", &[], false)] });
        click(&mut r, dismiss_key(&id));
        assert!(r.ui.laid.get(panel_key()).is_some());
        click(&mut r, close_key());
        assert!(r.ui.laid.get(panel_key()).is_none());
    }

    #[test]
    fn plus_adds_a_card_with_the_keyboard_in_view_and_the_cross_removes_that_one() {
        let (mut r, _root, _) = window("ask-own-cards");
        click(&mut r, button_key());
        own_type(&mut r, 0, "one");
        click(&mut r, own_add_key());
        let second = own(&r, "s1")[1].0;
        assert_eq!(r.ui.ask_spot(), Some(Spot::Own(second)), "the new card takes the keyboard");
        key(&mut r, 0x62, Some("b"), Modifiers::default());
        click(&mut r, own_add_key());
        own_type(&mut r, 2, "three");
        assert_eq!(texts(&r, "s1"), ["one", "b", "three"]);
        let third = own(&r, "s1")[2].0;
        click(&mut r, own_remove_key(second));
        assert_eq!(texts(&r, "s1"), ["one", "three"], "the card of that cross goes");
        assert_eq!(r.ui.ask_spot(), Some(Spot::Own(third)), "the keyboard stays where it was");
        click(&mut r, own_remove_key(third));
        let first = own(&r, "s1")[0].0;
        assert_eq!(r.ui.ask_spot(), Some(Spot::Own(first)), "its own card gone, the keyboard goes to the one before");
        // Many cards: the new one is scrolled into view.
        for _ in 0..14 { click(&mut r, own_add_key()); }
        let last = own(&r, "s1").last().unwrap().0;
        let view = r.ui.laid.get(scroll_key()).unwrap().inner;
        let card = r.ui.laid.get(own_card_key(last)).unwrap().rect;
        let add = r.ui.laid.get(own_add_key()).unwrap().rect;
        assert!(r.ui.state.tree.scroll.get(&scroll_key()).is_some_and(|o| o.y > 0), "the panel scrolled");
        assert!(card.y >= view.y && add.y + add.h <= view.y + view.h, "the new card and «+» under it are in view: {card:?} {add:?} in {view:?}");
    }

    #[test]
    fn send_pastes_the_cards_as_one_message_a_refusal_keeps_them_and_taken_they_go() {
        let (mut r, root, sent) = window("ask-own-send");
        click(&mut r, button_key());
        own_type(&mut r, 0, "only\nsecond line");
        click(&mut r, own_send_key());
        assert_eq!(sent.borrow().last().cloned(), Some(("s1".to_owned(), "only\nsecond line".to_owned())), "one card: its text as it is");
        let id = r.ui.questions.own["s1"].sending.expect("waits for the session's answer");
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id, refused: Some("Claude Code is not at its input box".into()) }), &mut r.cx);
        assert_eq!(toast(&mut r).as_deref(), Some("Claude Code is not at its input box"));
        assert_eq!(texts(&r, "s1"), ["only\nsecond line"], "the cards stay");
        click(&mut r, own_add_key());
        click(&mut r, own_add_key());
        own_type(&mut r, 2, "третий пункт");
        key(&mut r, 0xff0d, None, Modifiers { ctrl: true, ..Modifiers::default() });
        // Ctrl is let go, as the compositor says it: a later click is a plain click (a Ctrl+click on a session row ticks it).
        r.ui.event(InputEvent::Modifiers(Modifiers::default()), &mut r.cx);
        assert_eq!(sent.borrow().len(), 2, "Ctrl+Enter in a card sends them");
        assert_eq!(sent.borrow()[1].1, "1. only\n   second line\n\n2. третий пункт", "several: a numbered list, the empty card left out");
        let id = r.ui.questions.own["s1"].sending.unwrap();
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id, refused: None }), &mut r.cx);
        assert!(own(&r, "s1").is_empty(), "taken: the cards go");
        assert!(store::read_cards(&root, "s1").is_empty() && !root.join("s1").join("own.cards.json").exists());
        assert!(r.ui.laid.get(panel_key()).is_some() && r.ui.laid.get(own_send_key()).is_none(), "the panel stays, its section empty");
        assert!(r.ui.term_keys(), "the keyboard is the terminal's again");
        // Nothing written: Send sends nothing.
        click(&mut r, own_add_key());
        click(&mut r, own_send_key());
        assert_eq!(sent.borrow().len(), 2);
        // A shell gets the cards as a paste at its prompt, and they are done.
        click(&mut r, session_key(4));
        click(&mut r, button_key());
        own_type(&mut r, 0, "echo hi");
        click(&mut r, own_send_key());
        assert_eq!(sent.borrow().len(), 2, "no paste is asked of the session");
        assert!(own(&r, "s4").is_empty());
    }

    #[test]
    fn the_cards_are_kept_on_closing_on_another_session_and_after_a_restart() {
        let (mut r, root, _) = window("ask-own-draft");
        click(&mut r, button_key());
        own_type(&mut r, 0, "первый\nвторой");
        click(&mut r, own_add_key());
        own_type(&mut r, 1, "two");
        click(&mut r, button_key());
        assert_eq!(store::read_cards(&root, "s1"), ["первый\nвторой", "two"], "closing the panel writes them");
        click(&mut r, session_key(4));
        click(&mut r, session_key(1));
        click(&mut r, button_key());
        assert_eq!(texts(&r, "s1"), ["первый\nвторой", "two"]);
        own_type(&mut r, 1, "!");
        click(&mut r, session_key(4));
        assert_eq!(store::read_cards(&root, "s1"), ["первый\nвторой", "two!"], "another session shown writes them");
        let id = ask(&mut r, &root, "s1", &input());
        assert_eq!(store::read_sets(&root, "s1").0.len(), 1, "the cards' file is not a set");
        assert_eq!(r.ui.questions.list("s1").len(), 1);
        let mut again = Questions::default();
        again.set_root(Some(root.clone()));
        again.reread_all();
        assert_eq!(again.list("s1")[0].set.id, id);
        assert_eq!(again.own_mut("s1").texts(), ["первый\nвторой", "two!"], "a new window reads them");
        r.ui.ask_session_gone("s1");
        assert!(!root.join("s1").exists());
    }

    #[test]
    fn tab_walks_the_cards_after_the_sets_and_dictation_goes_to_its_card_whatever_else_is_removed() {
        let (mut r, root, _) = window("ask-own-keys");
        let id = ask(&mut r, &root, "s1", &input());
        click(&mut r, own_add_key());
        click(&mut r, own_add_key());
        let [a, b] = [own(&r, "s1")[0].0, own(&r, "s1")[1].0];
        assert!(r.ui.laid.get(own_key().child_text("title")).is_some(), "the cards stand in Claude's set");
        click(&mut r, field_key(&id, 2));
        let mut walk = Vec::new();
        for _ in 0..9 { key(&mut r, 0xff09, None, Modifiers::default()); walk.push(r.ui.ask_spot()); }
        assert_eq!(walk, [Some(Spot::SendOne(0, 2)), Some(Spot::DismissOne(0, 2)), Some(Spot::Own(a)), Some(Spot::OwnRemove(a)), Some(Spot::Own(b)), Some(Spot::OwnRemove(b)), Some(Spot::OwnAdd), Some(Spot::Send(0)), Some(Spot::Dismiss(0))], "the cards between the last question and the foot");
        key(&mut r, 0xff09, None, Modifiers::default());
        assert_eq!(r.ui.ask_spot(), Some(Spot::Details(0, 0)), "and round to the first place");
        for _ in 0..3 { key(&mut r, 0xfe20, None, Modifiers { shift: true, ..Modifiers::default() }); }
        assert_eq!(r.ui.ask_spot(), Some(Spot::OwnAdd));
        key(&mut r, 0x20, Some(" "), Modifiers::default());
        let c = own(&r, "s1")[2].0;
        assert_eq!(r.ui.ask_spot(), Some(Spot::Own(c)), "Space on «+» presses it");
        // Dictation into card b; card a removed meanwhile does not take the words.
        let log = r.ui.questions.voice.fake();
        click(&mut r, own_field_key(b));
        own_type(&mut r, 1, "x");
        space(&mut r, true, false);
        space(&mut r, true, true);
        said(&mut r, rustam_voice::Event::Interim("привет".into()));
        assert_eq!(r.ui.questions.own["s1"].field(b).unwrap().editor.preedit().map(|(t, _)| t), Some(" привет"));
        click(&mut r, own_remove_key(a));
        assert_eq!(log.borrow().len(), 1, "the hold runs on");
        space(&mut r, false, false);
        said(&mut r, rustam_voice::Event::Done(Some("привет мир".into())));
        assert_eq!(texts(&r, "s1"), ["x привет мир", ""], "the words are in their card");
        assert!(r.ui.questions.own["s1"].dirty);
        // Removing the hold's own card discards the hold.
        space(&mut r, true, false);
        space(&mut r, true, true);
        click(&mut r, own_remove_key(b));
        assert_eq!(log.borrow().last().map(String::as_str), Some("drop"));
        said(&mut r, rustam_voice::Event::Done(Some("late".into())));
        assert_eq!(texts(&r, "s1"), [""]);
    }

    /// The owner's word (6.12): the cards stand in the last set, between its last question and its foot, and have no «Send»
    /// of their own then; with no set they stand alone with it.
    #[test]
    fn the_cards_stand_over_the_last_sets_foot_and_have_their_own_send_only_without_a_set() {
        let (mut r, root, _) = window("ask-own-place");
        let first = ask(&mut r, &root, "s1", &input());
        let second = ask(&mut r, &root, "s1", &input());
        step(&mut r, Step::OwnAdd);
        own_type(&mut r, 0, "mine");
        let rect = |r: &Rig, key: Key| r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect;
        let (own_at, card) = (rect(&r, own_key()), rect(&r, own_card_key(own(&r, "s1")[0].0)));
        let (last_question, line) = (rect(&r, question_key(&second, 2)), rect(&r, set_key(&second).child_text("line")));
        assert!(own_at.y >= last_question.y + last_question.h, "the cards are under the last question: {own_at:?} {last_question:?}");
        assert!(card.y + card.h <= line.y && own_at.y + own_at.h <= line.y, "and over the foot's line: {own_at:?} {line:?}");
        assert!(rect(&r, send_key(&second)).y > own_at.y + own_at.h, "its «Send all» is under them");
        assert!(rect(&r, own_key()).y > rect(&r, send_key(&first)).y, "and they are under the first set's foot, in the second set");
        assert!(r.ui.laid.get(own_send_key()).is_none(), "no «Send» of their own while a set stands");
        assert!(r.ui.laid.get(set_key(&first).child_text("title")).is_some() && r.ui.laid.get(own_key().child_text("title")).is_some());
        // No set left: the cards, «+» and their own «Send».
        for _ in 0..2 {
            step(&mut r, Step::Dismiss(0));
            step(&mut r, Step::DismissYes(0));
        }
        assert_eq!(r.ui.questions.list("s1").len(), 0);
        if r.ui.laid.get(panel_key()).is_none() { click(&mut r, button_key()); }
        assert!(r.ui.laid.get(own_send_key()).is_some() && r.ui.laid.get(own_add_key()).is_some());
        assert_eq!(texts(&r, "s1"), ["mine"]);
    }

    /// The owner's word (6.12): «Send all» of the last set is one message, the answers and then `My points:` with the cards;
    /// taken, the set and the cards go; refused, both stay. A question's own «Send» and another set's «Send all» leave them.
    #[test]
    fn send_all_of_the_last_set_carries_the_cards_and_both_go_when_the_session_takes_it() {
        let (mut r, root, sent) = window("ask-own-with-set");
        let first = ask(&mut r, &root, "s1", &input());
        let second = ask(&mut r, &root, "s1", &input());
        step(&mut r, Step::OwnAdd);
        own_type(&mut r, 0, "my first\nline two");
        step(&mut r, Step::OwnAdd);
        own_type(&mut r, 1, "my second");
        let tip = |r: &Rig, key: Key| node(r, key).and_then(|n| n.behave.tooltip.clone());
        assert!(tip(&r, send_key(&second)).is_some_and(|t| t.contains("your cards")), "the last set's button says it takes the cards");
        assert!(tip(&r, send_key(&first)).is_some_and(|t| !t.contains("your cards")));
        // Another set's «Send all», and a question's own «Send»: no cards.
        step(&mut r, Step::SendOne(1, 2));
        assert!(!sent.borrow().last().unwrap().1.contains("My points"));
        let id = r.ui.questions.list("s1")[1].sending.unwrap().0;
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id, refused: Some("busy".into()) }), &mut r.cx);
        step(&mut r, Step::Send(0));
        let text = sent.borrow().last().unwrap().1.clone();
        assert!(!text.contains("My points") && text.starts_with("Answers to your questions: Plan"), "a set that is not the last takes no cards");
        let id = r.ui.questions.list("s1")[0].sending.unwrap().0;
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id, refused: Some("busy".into()) }), &mut r.cx);
        // The last set's «Send all»: one message.
        let answers = { let shown = &r.ui.questions.list("s1")[1]; store::answer_text(&shown.set, &shown.draft()) };
        step(&mut r, Step::Send(1));
        assert_eq!(sent.borrow().last().unwrap().1, format!("{answers}\n\nMy points:\n\n1. my first\n   line two\n\n2. my second"));
        assert_eq!(sent.borrow().len(), 3);
        // Refused: the set, its draft and the cards stay, and the button works again.
        let id = r.ui.questions.list("s1")[1].sending.unwrap().0;
        assert!(r.ui.questions.list("s1")[1].with_cards, "the paste of the last set carries the cards");
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id, refused: Some("Claude Code is not at its input box".into()) }), &mut r.cx);
        assert_eq!(r.ui.questions.list("s1").len(), 2, "both sets stay");
        assert_eq!(texts(&r, "s1"), ["my first\nline two", "my second"], "and the cards");
        assert!(r.ui.questions.list("s1")[1].sending.is_none() && !r.ui.questions.list("s1")[1].with_cards);
        // Ctrl+Enter in a card is the same «Send all»; taken, the set and the cards are gone.
        let second_card = own(&r, "s1")[1].0;
        click(&mut r, own_field_key(second_card));
        key(&mut r, 0xff0d, None, Modifiers { ctrl: true, ..Modifiers::default() });
        r.ui.event(InputEvent::Modifiers(Modifiers::default()), &mut r.cx);
        assert_eq!(sent.borrow().len(), 4);
        assert!(sent.borrow()[3].1.ends_with("My points:\n\n1. my first\n   line two\n\n2. my second"));
        let id = r.ui.questions.list("s1")[1].sending.unwrap().0;
        r.ui.session_event(rustam_client::sessions::SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id, refused: None }), &mut r.cx);
        assert_eq!(r.ui.questions.list("s1").len(), 1, "the last set is done");
        assert_eq!(r.ui.questions.list("s1")[0].set.id, first);
        assert!(own(&r, "s1").is_empty(), "and the cards with it");
        assert!(store::read_cards(&root, "s1").is_empty() && !root.join("s1").join("own.cards.json").exists());
    }

    /// Empty cards add nothing to the message and are not taken with it; a shell gets the one message as a paste and both are done.
    #[test]
    fn empty_cards_ride_along_with_nothing_and_a_shell_takes_both_at_once() {
        let (mut r, root, sent) = window("ask-own-shell");
        ask(&mut r, &root, "s1", &input());
        step(&mut r, Step::OwnAdd);
        let answers = { let shown = &r.ui.questions.list("s1")[0]; store::answer_text(&shown.set, &shown.draft()) };
        step(&mut r, Step::Send(0));
        assert_eq!(sent.borrow().last().unwrap().1, answers, "an empty card adds nothing");
        assert!(!r.ui.questions.list("s1")[0].with_cards);
        accept(&mut r, "s1");
        assert_eq!(r.ui.questions.list("s1").len(), 0);
        assert_eq!(texts(&r, "s1"), [""], "the empty card is not taken");
        // A shell: the paste goes through the terminal, the set and the cards are done together.
        click(&mut r, session_key(4));
        ask(&mut r, &root, "s4", &input());
        step(&mut r, Step::OwnAdd);
        own_type(&mut r, 0, "echo hi");
        step(&mut r, Step::Send(0));
        assert_eq!(r.ui.questions.list("s4").len() + own(&r, "s4").len(), 0, "the set and the cards are done");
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
    fn a_level_line_follows_the_sound_along_the_field_while_the_key_is_held_and_nothing_moves() {
        let (mut r, root, _) = window("ask-voice-level");
        let id = ask(&mut r, &root, "s1", &input());
        let _log = r.ui.questions.voice.fake();
        click(&mut r, field_key(&id, 2));
        let line = field_key(&id, 2).child_text("voice");
        let before = r.ui.laid.get(field_key(&id, 2)).map(|i| i.rect);
        let send = r.ui.laid.get(send_key(&id)).map(|i| i.rect);
        space(&mut r, true, false);
        space(&mut r, true, true);
        let track = r.ui.laid.get(line.child_text("track")).map(|i| i.rect).expect("the line stands under the text while the key is held");
        assert_eq!(r.ui.laid.get(line.child_text("level")).map(|i| i.rect.w), Some(0), "silence: the line is empty");
        let laid_out = r.ui.stats.counts().1;
        said(&mut r, rustam_voice::Event::Level(0.5));
        let level = r.ui.laid.get(line.child_text("level")).map(|i| i.rect).expect("sound fills the line");
        assert!((level.w - track.w / 2).abs() <= 1, "half the level, half the line: {level:?} of {track:?}");
        // a new level is drawn without a new layout of the window, only the line is marked, and where a layout would put it
        assert_eq!(r.ui.stats.counts().1, laid_out, "the level moved in the laid tree, nothing was laid out");
        let parts = |r: &Rig| ["level", "rest"].map(|k| r.ui.laid.get(line.child_text(k)).map(|i| (i.rect, i.inner)));
        let moved = parts(&r);
        r.ui.rebuild(&mut r.cx);
        assert_eq!(parts(&r), moved, "the same rectangles as the window's layout");
        let field = r.ui.laid.get(field_key(&id, 2)).map(|i| i.rect).unwrap();
        assert!(track.y + track.h <= field.y + field.h && track.y >= field.y + field.h - 8, "along the bottom edge, inside the field: {track:?} {field:?}");
        assert_eq!(Some(field), before, "the field keeps its place and size");
        assert_eq!(r.ui.laid.get(send_key(&id)).map(|i| i.rect), send, "and what is under it does not move");
        said(&mut r, rustam_voice::Event::Level(1.0));
        assert_eq!(r.ui.laid.get(line.child_text("level")).map(|i| i.rect.w), Some(track.w), "full");
        assert_eq!(r.ui.laid.get(line.child_text("rest")).map(|i| i.rect.w), Some(0));
        space(&mut r, false, false);
        assert!(r.ui.laid.get(line).is_none(), "released: the line goes while the service finishes");
        said(&mut r, rustam_voice::Event::Level(0.7));
        assert!(r.ui.laid.get(line).is_none(), "and does not come back");
        said(&mut r, rustam_voice::Event::Done(None));
        assert_eq!(r.ui.laid.get(field_key(&id, 2)).map(|i| i.rect), before);
    }

    #[test]
    fn the_level_is_drawn_in_twelve_steps() {
        assert_eq!([0.0, 0.04, 0.05, 0.5, 0.99, 1.0, 7.0, -1.0].map(super::voice::step), [0, 0, 1, 6, 12, 12, 12, 0]);
    }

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

    fn lit(r: &Rig, target: &voice::Target) -> bool {
        r.ui.questions.voice.buttons("s1", target).first().and_then(|b| b.style.fill.as_ref().map(|f| f.normal == rustam_style::Role::Accent.color())).unwrap_or(false)
    }
    fn tip(r: &Rig, target: &voice::Target) -> Option<String> { r.ui.questions.voice.buttons("s1", target).first().and_then(|b| b.behave.tooltip.clone()) }

    #[test]
    fn the_button_under_a_field_starts_a_hold_and_its_second_press_inserts_the_words() {
        let (mut r, root, _) = window("ask-mic-button");
        let id = ask(&mut r, &root, "s1", &input());
        let log = r.ui.questions.voice.fake();
        let target = voice::Target::Answer { set: id.clone(), question: 2 };
        assert!(!r.ui.ask_keys(), "the keyboard is not in the panel");
        assert_eq!((lit(&r, &target), tip(&r, &target).as_deref()), (false, Some("Dictate (or hold Space)")));
        assert!(r.ui.laid.get(target.mic_key()).is_some() && r.ui.laid.get(target.discard_key()).is_none(), "the button is there at rest, its cross is not");
        click(&mut r, target.mic_key());
        assert_eq!(log.borrow().len(), 1, "a press starts the hold: {:?}", log.borrow());
        assert!(log.borrow()[0].starts_with("start"));
        assert_eq!(r.ui.ask_spot(), Some(Spot::Field(0, 2)), "the keyboard is in the button's field");
        assert_eq!(field(&r).editor.preedit().map(|(t, _)| t), Some("…"), "the field is listening");
        assert_eq!((lit(&r, &target), tip(&r, &target).as_deref()), (true, Some("Stop and insert")), "the button is lit and says what the next press does");
        assert!(r.ui.laid.get(target.discard_key()).is_some(), "the cross is drawn while it listens");
        said(&mut r, rustam_voice::Event::Interim("привет".into()));
        assert_eq!(field(&r).editor.preedit().map(|(t, _)| t), Some("привет"));
        click(&mut r, target.mic_key());
        assert_eq!(log.borrow().last().map(String::as_str), Some("release"), "the second press releases it");
        click(&mut r, target.mic_key());
        assert_eq!(log.borrow().iter().filter(|l| l.starts_with("start")).count(), 1, "a press while the last words are awaited starts nothing");
        assert_eq!(field(&r).text(), "", "and nothing is inserted before the service says its last words");
        said(&mut r, rustam_voice::Event::Done(Some("привет мир".into())));
        assert_eq!(field(&r).text(), "привет мир");
        assert_eq!(field(&r).editor.preedit(), None);
        assert!(r.ui.questions.list("s1")[0].dirty, "the draft has changed");
        assert_eq!((lit(&r, &target), r.ui.laid.get(target.discard_key()).is_some()), (false, false), "the button is at rest again");
        assert!(r.ui.ask_keys(), "the field keeps the keyboard");
    }

    #[test]
    fn the_cross_beside_the_button_discards_the_hold_and_the_button_does_not_take_the_keyboard_from_a_field() {
        let (mut r, root, _) = window("ask-mic-discard");
        let id = ask(&mut r, &root, "s1", &input());
        let log = r.ui.questions.voice.fake();
        let (first, last) = (voice::Target::Answer { set: id.clone(), question: 0 }, voice::Target::Answer { set: id.clone(), question: 2 });
        click(&mut r, field_key(&id, 2));
        click(&mut r, last.mic_key());
        said(&mut r, rustam_voice::Event::Interim("heard".into()));
        click(&mut r, last.discard_key());
        assert_eq!(log.borrow().last().map(String::as_str), Some("drop"), "the cross discards it");
        assert_eq!((field(&r).text(), field(&r).editor.preedit()), (String::new(), None), "nothing is inserted and the preview is gone");
        assert_eq!(r.ui.ask_spot(), Some(Spot::Field(0, 2)), "the keyboard stayed in the field");
        said(&mut r, rustam_voice::Event::Done(Some("late".into())));
        assert_eq!(field(&r).text(), "", "a discarded hold's late text is not inserted");
        assert!(r.ui.laid.get(last.discard_key()).is_none());
        // The keyboard is in another field: the button of this one brings it here and the words go here.
        click(&mut r, field_key(&id, 0));
        click(&mut r, last.mic_key());
        assert_eq!(r.ui.ask_spot(), Some(Spot::Field(0, 2)), "the dictation goes into the button's own field");
        // A button of another field while one listens: the first hold ends, the second begins.
        click(&mut r, first.mic_key());
        assert_eq!(r.ui.ask_spot(), Some(Spot::Field(0, 0)));
        assert_eq!(field(&r).editor.preedit(), None, "the field that listened before no longer does");
        assert_eq!((lit(&r, &last), lit(&r, &first)), (false, true), "only the second button is lit");
        // Esc discards a hold the button started, as it does a held key's.
        key(&mut r, 0xff1b, None, Modifiers::default());
        assert!(!lit(&r, &first), "Esc ended the hold");
    }

    #[test]
    fn the_buttons_of_the_owners_own_cards_and_the_script_steps_press_the_same_buttons() {
        let (mut r, _root, _) = window("ask-mic-own");
        let log = r.ui.questions.voice.fake();
        click(&mut r, button_key());
        own_type(&mut r, 0, "note");
        let n = r.ui.questions.own_cards("s1")[0].n;
        let target = voice::Target::Own(n);
        click(&mut r, target.mic_key());
        assert!(log.borrow()[0].starts_with("start") && lit(&r, &target));
        said(&mut r, rustam_voice::Event::Done(None));
        assert!(!lit(&r, &target), "a hold that heard nothing ends");
        for (text, step) in [("ask-mic 0 1", Step::Mic(0, 1)), ("ask-own-mic 0", Step::OwnMic(0)), ("ask-mic-discard 0 1", Step::MicDiscard(0, 1)), ("ask-own-mic-discard 0", Step::OwnMicDiscard(0)), ("ask-voice-inert", Step::VoiceInert)] {
            assert_eq!(parse_step(text), Some(Ok(step)));
        }
        let before = log.borrow().len();
        r.ui.script_ask(Step::OwnMic(0), &mut r.cx);
        assert_eq!(log.borrow().len(), before + 1, "the script step is a press of the button");
        r.ui.script_ask(Step::OwnMicDiscard(0), &mut r.cx);
        assert_eq!(log.borrow().last().map(String::as_str), Some("drop"), "and its cross");
        assert_eq!(r.ui.script_ask(Step::OwnMic(7), &mut r.cx), (0, 0), "a card that is not there has no button");
    }

    #[test]
    fn the_glyphs_of_the_small_buttons_stand_in_the_middle_of_their_boxes_and_the_close_box_ends_with_the_cards_cross() {
        let (mut r, _root, _) = window("ask-centred");
        click(&mut r, button_key());
        let n = r.ui.questions.own_cards("s1")[0].n;
        let middle = |r: &Rig, key: Key| {
            let (b, g) = (r.ui.laid.get(key).unwrap().rect, r.ui.laid.get(key.child_text("label")).unwrap().rect);
            ((b.x * 2 + b.w) - (g.x * 2 + g.w), (b.y * 2 + b.h) - (g.y * 2 + g.h))
        };
        for (name, key) in [("close", close_key()), ("remove", own_remove_key(n)), ("add", own_add_key())] {
            let (dx, dy) = middle(&r, key);
            assert!(dx.abs() <= 2 && dy.abs() <= 2, "the glyph of {name} is off its box's middle by ({dx}, {dy}) half pixels");
        }
        let (close, remove) = (r.ui.laid.get(close_key()).unwrap().rect, r.ui.laid.get(own_remove_key(n)).unwrap().rect);
        assert_eq!(close.x + close.w, remove.x + remove.w, "the two crosses end at the same line");
        assert_eq!((close.w, close.h), (remove.w, remove.h), "and are the same square");
    }

    #[test]
    fn a_picture_or_files_pasted_into_a_card_put_their_paths_at_the_caret() {
        let (mut r, _root, _) = window("ask-picture");
        let dir = r.scratch.join("paste");
        r.ui.questions.pictures.dir = Some(dir.clone());
        click(&mut r, button_key());
        own_type(&mut r, 0, "see");
        let png = tiny_skia::Pixmap::new(4, 4).unwrap().encode_png().unwrap();
        // The board said "a picture, not read": the field asks for the picture itself, and nothing is typed meanwhile.
        r.ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Image }, &mut r.cx);
        assert_eq!(r.ui.questions.own_cards("s1")[0].field.text(), "see");
        r.ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Picture { mime: "image/png".into(), bytes: png.clone() } }, &mut r.cx);
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(files.len(), 1, "the picture is a file in the paste folder");
        assert_eq!(std::fs::read(&files[0]).unwrap(), png);
        assert_eq!(r.ui.questions.own_cards("s1")[0].field.text(), format!("see {} ", files[0].display()), "its path stands at the caret, parted by spaces");
        assert!(r.ui.questions.own.get("s1").is_some_and(|o| o.dirty), "the draft has changed");
        r.ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Files(vec!["/a/one.png".into(), "/b/two.txt".into()]) }, &mut r.cx);
        assert!(r.ui.questions.own_cards("s1")[0].field.text().ends_with(" /a/one.png /b/two.txt "), "files copied in a file manager come as their paths");
        // A picture that cannot be saved is told, and the field keeps its text.
        let before = r.ui.questions.own_cards("s1")[0].field.text();
        r.ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Picture { mime: "image/png".into(), bytes: Vec::new() } }, &mut r.cx);
        assert_eq!(r.ui.questions.own_cards("s1")[0].field.text(), before);
        assert!(toast(&mut r).is_some());
    }
    /// The lane (3.12): the red strip of an ask stands over a notice and counts it, a click on it lists both; with the ask
    /// gone the grey notice is back, «×» lets it go; a notice whose reason is gone (no unread report) goes by itself.
    #[test]
    fn a_notice_waits_behind_an_ask_is_listed_with_it_and_goes_by_its_reason_or_its_cross() {
        use super::super::{notices, permission};
        let (mut r, root, _) = window("lane-both");
        ask(&mut r, &root, "s4", &Input { title: None, questions: vec![q("Go?", &[], false)] });
        assert!(r.ui.laid.get(notices::strip_key()).is_some(), "the grey strip tells the set");
        let step = |r: &mut Rig, line: &str| for s in super::super::parse_script(line).unwrap() { r.ui.run_script(s, &mut r.cx); };
        step(&mut r, "perm-ask s4 approve Bash: ls");
        assert!(r.ui.laid.get(notices::strip_key()).is_none() && r.ui.laid.get(permission::strip_key()).is_some(), "the red strip stands over it");
        assert_eq!(permission::words(&r.ui.model, r.ui.notices.len()).and_then(|w| w.1).as_deref(), Some("+1 more waiting"));
        click(&mut r, permission::strip_key());
        let lines: Vec<_> = r.ui.menu.as_ref().expect("the list").items.iter().map(|i| i.shown.clone().unwrap_or_default()).collect();
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0] == "«shell» in p: ls" && lines[1] == "1 question from «shell» in p", "{lines:?}");
        r.ui.close_menu();
        step(&mut r, "perm-clear s4");
        assert!(r.ui.laid.get(notices::strip_key()).is_some(), "the ask gone, the notice is back");
        // «×» is keyed by the notice drawn: a newer one that came before the click is not the one let go.
        let close = notices::close_key(r.ui.notices.newest().unwrap().order);
        r.ui.notice(notices::News::Questions, "s4", "2 questions from «shell» in p".into());
        assert_eq!(r.ui.notices_click(close, &mut r.cx), None, "the drawn notice is gone: its «×» matches nothing");
        assert_eq!(r.ui.notices.words(), ["2 questions from «shell» in p"], "the newer word stays");
        r.ui.rebuild(&mut r.cx);
        let close = notices::close_key(r.ui.notices.newest().unwrap().order);
        click(&mut r, close);
        assert!(r.ui.notices.len() == 0 && r.ui.laid.get(notices::strip_key()).is_none(), "«×» lets it go");
        r.ui.notice(notices::News::Reports, "s4", "Report from «shell» in p: old".into());
        r.ui.rebuild(&mut r.cx);
        assert_eq!(r.ui.notices.len(), 0, "no unread report of s4: the notice has no reason");
    }
    /// The draft editor takes a pasted picture as the questions panel's fields do (owner 3.12: a picture could not be
    /// pasted there): saved in the paste folder, its path at the caret, written to the draft.
    #[test]
    fn a_picture_pasted_into_the_draft_puts_its_path_at_the_caret() {
        let (mut r, _root, _) = window("draft-picture");
        let dir = r.scratch.join("paste");
        r.ui.questions.pictures.dir = Some(dir.clone());
        let session = r.ui.draft_target().expect("a session is selected").session;
        r.ui.draft_toggle();
        r.ui.draft_field(&session).paste("see");
        r.ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Image }, &mut r.cx);
        assert_eq!(r.ui.draft_field(&session).text(), "see", "the picture itself is asked for, nothing typed meanwhile");
        let png = tiny_skia::Pixmap::new(4, 4).unwrap().encode_png().unwrap();
        r.ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Picture { mime: "image/png".into(), bytes: png.clone() } }, &mut r.cx);
        let files: Vec<_> = std::fs::read_dir(&dir).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(files.len(), 1, "the picture is a file in the paste folder");
        assert_eq!(std::fs::read(&files[0]).unwrap(), png);
        let want = format!("see {} ", files[0].display());
        assert_eq!(r.ui.draft_field(&session).text(), want, "its path stands at the caret, parted by spaces");
        assert_eq!(r.ui.saved_draft(&session).as_deref(), Some(want.as_str()), "the draft is written");
    }

    // ---- the reader's panels (`kept.rs`) ----

    fn origin(session: &str, conversation: &str) -> store::Origin { store::Origin { session: session.into(), conversation: Some(conversation.into()), project: None, checked: false, rule: 0 } }
    /// `rustam-ctl ask` of the conversation `conversation` wrote a set for `session`, and the watch said so.
    fn ask_in(r: &mut Rig, root: &std::path::Path, session: &str, conversation: &str, input: &Input) -> String {
        let id = store::write_asked(root, session, input, Some(&origin(session, conversation)), SystemTime::now()).unwrap();
        r.ui.questions_changed(session, &mut r.cx);
        id
    }
    /// A conversation file of `pairs` turns, each the owner's line and Claude's answer.
    fn conversation_file(r: &Rig, name: &str, pairs: usize) -> PathBuf {
        let line = |v: serde_json::Value| format!("{v}\n");
        let text: String = (0..pairs).map(|i| line(serde_json::json!({"type": "user", "message": {"content": format!("question {i} of {name}")}}))
            + &line(serde_json::json!({"type": "assistant", "message": {"content": [{"type": "text", "text": format!("answer {i} of {name}, a line long enough to wrap in the reader's column")}]}}))).collect();
        let path = r.scratch.join(format!("{name}.jsonl"));
        std::fs::write(&path, text).unwrap();
        path
    }
    /// `window`, with the saved conversations "c-read" (row 7) and "c-other" (row 8), no tab running them, and the reports
    /// beside the questions; the journal knows no session.
    fn reader_window(name: &str) -> (Rig, PathBuf, Sent) {
        let (mut r, root, sent) = window(name);
        r.ui.link.hooks.journal = Box::new(|_| Ok(None));
        let reports = r.scratch.join("report");
        std::fs::create_dir_all(&reports).unwrap();
        r.ui.reports.set_root(Some(reports));
        let (read, other) = (conversation_file(&r, "c-read", 60), conversation_file(&r, "c-other", 2));
        let mut model = r.ui.model.clone();
        let saved = |id: u64, conversation: &str, file: PathBuf| SessionRow { id, name: format!("saved {id}"), terminal: None, live: false, card: None, own: None,
            claude: Some(conversation.into()), transcript: Some(file), ..model.sessions[0].clone() };
        let rows = [saved(7, "c-read", read), saved(8, "c-other", other)];
        model.sessions.extend(rows);
        r.ui.apply_model(model, &mut r.cx);
        (r, root, sent)
    }
    /// The reader of row `id` shows its conversation, read whole.
    fn open_reader(r: &mut Rig, id: u64) {
        r.ui.choose_session(id, &mut r.cx);
        let file = r.ui.model.sessions.iter().find(|s| s.id == id).and_then(|s| s.transcript.clone()).unwrap();
        assert!(r.ui.reader.finish(id, Ok(rustam_data::store::transcript::read(&file, super::super::reader::LIMIT).unwrap())));
        r.ui.rebuild(&mut r.cx);
        assert!(laid(r, Key::from_text("reader")), "the reader shows the conversation");
    }
    fn x_of(r: &Rig, key: Key) -> i32 { r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect.x }
    fn shows_text(r: &Rig, wanted: &str) -> bool {
        fn has(n: &Node, wanted: &str) -> bool { matches!(&n.kind, Kind::Leaf(Leaf::Text(spec)) if spec.spans.iter().any(|s| s.text.contains(wanted))) || n.children.iter().any(|c| has(c, wanted)) }
        has(&r.ui.root, wanted)
    }
    fn history(r: &Rig) -> Vec<store::KeptSet> { store::read_kept(r.ui.questions.history.as_deref().unwrap()).0 }

    /// The reader's bar has the right panel's buttons of a live tab, in its order: «Chat» for its file, «Questions» while
    /// its conversation has a set, «Reports» while the session that ran it has reports; a reader of another conversation
    /// has only «Chat». Its measure follows the same buttons.
    #[test]
    fn the_readers_bar_has_questions_reports_and_chat_in_a_live_tabs_order_each_with_something_to_show() {
        let (mut r, root, _) = reader_window("kept-bar");
        open_reader(&mut r, 7);
        assert!(laid(&r, super::super::chat::button_key()) && !laid(&r, button_key()) && !laid(&r, super::super::report::button_key()), "a conversation with nothing else: «Chat» alone");
        let chat_only = r.ui.state.bar_least;
        // A set of this conversation, over: kept in the history.
        let set = AskSet { session: "gone-1".into(), id: "0000000000001-000".into(), title: Some("Plan".into()), questions: input().questions, origin: Some(origin("gone-1", "c-read")) };
        store::write_kept(&store::history_root(&root), "gone-1", &set.id, &store::Kept::of(&set, &Draft::default(), End { fate: Fate::Sent, at: Some(1) }), store::HISTORY_KEEP).unwrap();
        r.ui.questions.set_root(Some(root.clone()));
        // A report of the session that ran it.
        let report = rustam_data::report::Input { title: "Done".into(), summary: None, sections: Vec::new(),
            origin: Some(rustam_data::report::Origin { checked: true, rule: rustam_data::report::ORIGIN_RULE, ..origin("gone-1", "c-read") }) };
        rustam_data::report::write_report(&r.scratch.join("report"), "gone-1", &report, SystemTime::now()).unwrap();
        r.ui.reports.job(rustam_data::report::Job::Session("gone-1".into()));
        r.ui.take_reports(&mut r.cx);
        r.ui.rebuild(&mut r.cx);
        let (questions, reports, chat) = (x_of(&r, button_key()), x_of(&r, super::super::report::button_key()), x_of(&r, super::super::chat::button_key()));
        assert!(questions < reports && reports < chat, "Questions, Reports, Chat: {questions} {reports} {chat}");
        assert!(r.ui.state.bar_least > chat_only, "the bar's measure takes the buttons: {} > {chat_only}", r.ui.state.bar_least);
        r.ui.choose_session(8, &mut r.cx);
        assert!(laid(&r, super::super::chat::button_key()) && !laid(&r, button_key()) && !laid(&r, super::super::report::button_key()), "another conversation: «Chat» alone");
    }

    /// A set sent from a live tab goes into the history with the owner's marks, his text and the time; it outlives its
    /// session's folder, and the reader of its conversation shows it under the folded «History».
    #[test]
    fn an_answered_set_is_kept_with_its_answers_outlives_its_session_and_the_reader_shows_it() {
        let (mut r, root, _) = reader_window("kept-sent");
        let id = ask_in(&mut r, &root, "s1", "c-read", &input());
        click(&mut r, option_key(&id, 0, 1));
        r.ui.run_script(super::super::ScriptAction::Ask(Step::Type(0, 2, "see the log".into())), &mut r.cx);
        click(&mut r, send_key(&id));
        accept(&mut r, "s1");
        assert_eq!(files(&root, "s1"), 0, "the set's files went");
        let kept = history(&r);
        assert_eq!(kept.len(), 1, "kept in the history");
        assert_eq!((kept[0].session.as_str(), kept[0].id.as_str(), kept[0].kept.conversation()), ("s1", id.as_str(), Some("c-read")));
        assert_eq!(kept[0].kept.answers[0].chosen, [1]);
        assert_eq!(kept[0].kept.answers[2].text, "see the log");
        assert!(kept[0].kept.ends.iter().all(|e| e.fate == Fate::Sent && e.at.is_some()), "{:?}", kept[0].kept.ends);
        r.ui.ask_session_gone("s1");
        assert_eq!(history(&r).len(), 1, "the session's folder went, the history stays");
        open_reader(&mut r, 7);
        click(&mut r, button_key());
        assert!(laid(&r, panel_key()) && laid(&r, kept::band_key()), "the panel with «History»");
        assert!(!shows_text(&r, "see the log"), "folded");
        assert_eq!(parse_step("ask-history"), Some(Ok(Step::History)));
        r.ui.run_script(super::super::ScriptAction::Ask(Step::History), &mut r.cx);
        assert!(shows_text(&r, "see the log") && shows_text(&r, "Which way?") && shows_text(&r, "Sent "), "unfolded: the questions, the answer, its time");
        assert!(r.ui.questions.own_cards(&kept::reader_key("c-read")).is_empty() && !shows_text(&r, "Your points"), "no card of the owner's own in a reader");
    }

    /// The sets a session left unanswered when it went are kept as such: the reader of their conversation shows them whole,
    /// with what the owner had marked, and their buttons dimmed with the reason; nothing can be sent.
    #[test]
    fn an_unanswered_set_of_a_session_that_went_is_shown_whole_and_is_not_sent() {
        let (mut r, root, sent) = reader_window("kept-open");
        let id = ask_in(&mut r, &root, "s1", "c-read", &input());
        click(&mut r, option_key(&id, 0, 0));
        r.ui.ask_flush();
        r.ui.ask_session_gone("s1");
        let kept = history(&r);
        assert!(kept.len() == 1 && kept[0].kept.open() && kept[0].kept.answers[0].chosen == [0], "kept open with the mark: {kept:?}");
        open_reader(&mut r, 7);
        click(&mut r, button_key());
        assert!(shows_text(&r, "Which way?") && shows_text(&r, "The session has ended") && shows_text(&r, "Not answered"), "shown whole, the reason said");
        let send = kept_send_key(&r, "s1", &id);
        assert!(node(&r, send).is_some_and(|n| n.behave.disabled), "«Send all» is dimmed");
        let before = sent.borrow().len();
        click(&mut r, send);
        assert_eq!(sent.borrow().len(), before, "nothing is sent");
    }
    /// «Details» of a question marks its fold with a drawn chevron beside a text that is only the word: folded `>`, open `v`.
    #[test]
    fn the_details_of_a_question_show_a_drawn_chevron_and_no_glyph() {
        use super::super::icons::Chevron;
        let (mut r, root, _) = window("ask-details-chevron");
        let id = ask(&mut r, &root, "s1", &input());
        let (toggle, chevron) = (details_key(&id, 0), details_key(&id, 0).child_text("chevron"));
        let (kind, texts) = chevron_and_texts(&r, toggle, chevron);
        assert_eq!(kind, Some(Chevron::Unfold), "folded: the chevron to the end");
        assert_eq!(texts, ["Details"], "the text is the word alone");
        click(&mut r, toggle);
        let (kind, texts) = chevron_and_texts(&r, toggle, chevron);
        assert_eq!(kind, Some(Chevron::Down), "open: the chevron down");
        assert_eq!(texts, ["Details"]);
    }

    /// «History» of the reader's panel: the same two states.
    #[test]
    fn the_history_band_shows_a_drawn_chevron_and_no_glyph() {
        use super::super::icons::Chevron;
        let (mut r, root, _) = reader_window("kept-chevron");
        let id = ask_in(&mut r, &root, "s1", "c-read", &input());
        click(&mut r, send_key(&id));
        accept(&mut r, "s1");
        open_reader(&mut r, 7);
        click(&mut r, button_key());
        let (band, chevron) = (kept::band_key(), kept::band_key().child_text("chevron"));
        let (kind, texts) = chevron_and_texts(&r, band, chevron);
        assert_eq!(kind, Some(Chevron::Unfold), "folded: the chevron to the end");
        assert_eq!(texts, ["History (1)"]);
        click(&mut r, band);
        let (kind, texts) = chevron_and_texts(&r, band, chevron);
        assert_eq!(kind, Some(Chevron::Down), "open: the chevron down");
        assert_eq!(texts, ["History (1)"]);
    }
    fn kept_send_key(_: &Rig, session: &str, id: &str) -> Key { Key::from_text("ask-kept").child_text(session).child_text(id).child_text("send") }

    /// A set written by an older `rustam-ctl` (no origin) is kept with its session alone; the journal of that session
    /// completes it once (the conversation it ran at the set's time), written into the kept file.
    #[test]
    fn a_kept_set_without_its_conversation_gets_it_from_the_journal() {
        let (mut r, root, _) = reader_window("kept-journal");
        let asked = Rc::new(RefCell::new(Vec::<String>::new()));
        let log = asked.clone();
        r.ui.link.hooks.journal = Box::new(move |session| {
            log.borrow_mut().push(session.to_owned());
            Ok(Some(rustam_client::journal::SessionRecord { id: session.into(), started: None, program: None, cwd: Some("/p".into()), launch_name: None, pid: None,
                claude_session_id: Some("c-read".to_owned()), claude_sessions: vec![(std::time::UNIX_EPOCH, "c-read".to_owned())], state: None, alive: None, ended: None, last_screen: None }))
        });
        ask(&mut r, &root, "s1", &input());
        r.ui.ask_session_gone("s1");
        r.ui.rebuild(&mut r.cx);
        r.ui.rebuild(&mut r.cx);
        let kept = history(&r);
        assert_eq!(kept[0].kept.origin.as_ref().map(|o| (o.conversation.as_deref(), o.project.as_deref(), o.done())), Some((Some("c-read"), Some("/p"), true)), "completed and written");
        assert_eq!(asked.borrow().iter().filter(|s| *s == "s1").count(), 1, "the journal is asked once");
        open_reader(&mut r, 7);
        assert!(laid(&r, button_key()), "the reader of that conversation has «Questions»");
    }

    /// The conversation deleted, its questions go: the kept ones and the live ones asked in it; another conversation's stay.
    #[test]
    fn deleting_a_conversation_takes_its_questions_with_it() {
        let (mut r, root, _) = reader_window("kept-delete");
        let id = ask_in(&mut r, &root, "s1", "c-read", &input());
        click(&mut r, send_key(&id));
        accept(&mut r, "s1");
        ask_in(&mut r, &root, "s1", "c-read", &input());
        ask_in(&mut r, &root, "s1", "c-other", &input());
        ask_in(&mut r, &root, "s4", "c-other", &input());
        r.ui.ask_session_gone("s4");
        assert_eq!(history(&r).len(), 2);
        r.ui.ask_conversation_gone("c-read", None);
        assert!(history(&r).iter().all(|k| k.kept.conversation() == Some("c-other")) && history(&r).len() == 1, "the other conversation's stays");
        assert_eq!(r.ui.questions.list("s1").len(), 1, "the live set of the other conversation stays");
        r.ui.ask_session_gone("s1");
        assert!(history(&r).iter().all(|k| k.kept.conversation() == Some("c-other")), "nothing of the deleted conversation is kept later");
    }

    /// In the reader the Chat panel shows the reader's conversation; a click on a message scrolls the reader to its
    /// paragraph and marks it, and touches no terminal.
    #[test]
    fn a_click_on_a_chat_message_in_the_reader_scrolls_the_reader_to_it_and_marks_it() {
        let (mut r, _, _) = reader_window("kept-chat");
        open_reader(&mut r, 7);
        assert_ne!(r.ui.reader.top_block(), Some(0), "the reader opens at the end");
        click(&mut r, super::super::chat::button_key());
        assert!(laid(&r, super::super::chat::panel_key()), "the chat stands beside the reader");
        r.ui.run_script(super::super::ScriptAction::Chat(super::super::chat::Step::Click(0)), &mut r.cx);
        r.ui.rebuild(&mut r.cx);
        assert_eq!((r.ui.reader.top_block(), r.ui.reader.marked_block()), (Some(0), Some(0)), "the first message at the top, marked");
        r.ui.run_script(super::super::ScriptAction::Chat(super::super::chat::Step::Click(81)), &mut r.cx);
        r.ui.rebuild(&mut r.cx);
        assert_eq!((r.ui.reader.top_block(), r.ui.reader.marked_block()), (Some(81), Some(81)));
        assert!(laid(&r, Key::from_text("reader")), "the reader stays");
    }
}
