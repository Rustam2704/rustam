//! The questions of a saved conversation in its reader: read only, beside its «Reports» and «Chat».
//!
//! Who owns what:
//! - which right panel the reader has, and its memory (open or not, «History» unfolded): the reader's own key
//!   (`reader_key`, its tab's `reader-<conversation>`), in the same tables a session's id is the key of
//!   (`Questions.opened`, `Reports.opened`, `Chat.opened`, `Questions.kept_open`). It is never a rustam session's id, so the
//!   reader of a conversation whose session is still live has a panel of its own and no session's panel moves with it;
//! - what it shows: the sets of the conversation, by their origin's conversation (`Kept::conversation`, the live set's
//!   `AskSet::origin`, else the journal's word of its session at its time, as for the reports, `report.rs`). The sets not
//!   answered (live sets of a session that is still there, kept sets left open when their session went) are shown whole,
//!   their buttons dimmed with the reason; the sets that are over are under «History», with the owner's answers;
//! - the history itself: `Questions.kept` (the window's copy, `ask.rs` writes it with its files) and the origins it
//!   completes once from the journal (`kept_origins`), written into each kept file.
use std::path::PathBuf;
use chrono::{DateTime, Local};
use rustam_data::ask::{self as store, Answer, End, Fate, Origin, Question};
use rustam_tree::{Align, Behave, Cursor, Edges, Fills, Flex, Justify, Key, Kind, Node, ScrollAxis, ScrollSpec};
use super::super::Ui;
use super::super::widgets::{fill, fixed, fold_chevron, icon_button, panel, text};
use super::{CARD_PAD, PAD, SET_GAP, SIZE, big_button, button, close_key, plain_fill, scroll_key, wrapped};
use crate::i18n::{tr, trf};

/// The key of the right panel of the reader of `conversation`: its reader tab's session, never a rustam session's id.
pub(in crate::ui) fn reader_key(conversation: &str) -> String { rustam_state::reader_session(conversation) }
/// The conversation of a reader's key; none for a session's id.
pub(in crate::ui) fn reader_conversation(key: &str) -> Option<&str> { key.strip_prefix(rustam_state::reader_session("").as_str()) }

/// «History» under the sets not answered.
pub(in crate::ui) fn band_key() -> Key { Key::from_text("ask-history") }
fn kept_key(session: &str, id: &str) -> Key { Key::from_text("ask-kept").child_text(session).child_text(id) }
fn images_key(session: &str, id: &str, q: usize) -> Key { kept_key(session, id).child_number(q as u64).child_text("images") }

/// One set as the reader shows it: its answers, and each question's end (none: not answered yet). `why`: why it cannot be
/// answered here, for a set not answered.
struct Item<'a> { session: &'a str, id: &'a str, title: Option<&'a str>, questions: &'a [Question], answers: Vec<Answer>, ends: Vec<Option<End>>, why: Option<String> }
impl Item<'_> {
    fn waiting(&self) -> bool { self.ends.iter().any(|e| e.is_none_or(|e| e.fate == Fate::Open)) }
    fn images(&self) -> impl Iterator<Item = PathBuf> + '_ { self.questions.iter().flat_map(|q| q.images.iter().map(PathBuf::from)) }
}

/// A time of an end, as the panel says it.
fn when(end: &End) -> Option<String> { end.time().map(|t| DateTime::<Local>::from(t).format("%-d %b %H:%M").to_string()) }

impl Ui {
    /// The right panel's key for the open reader: its conversation's (`reader_key`); a row without Claude Code's id goes by
    /// its file's name.
    pub(in crate::ui) fn reader_panel_key(&self) -> Option<String> {
        let row = self.reader.row()?;
        let row = self.model.sessions.iter().find(|s| s.id == row)?;
        let conversation = row.claude.clone().or_else(|| row.transcript.as_deref()?.file_stem().map(|s| s.to_string_lossy().into_owned()))?;
        Some(reader_key(&conversation))
    }
    /// The conversation of the reader the right panel is for now (none: a session's panel).
    pub(in crate::ui) fn shown_reader(&self) -> Option<&str> { self.questions.shown.as_deref().and_then(reader_conversation) }
    /// The conversation a live set was asked in: its origin's, else the one the journal says its session ran at its time.
    fn set_conversation(&self, set: &rustam_data::ask::AskSet) -> Option<String> {
        if let Some(c) = set.origin.as_ref().and_then(|o| o.conversation.clone()) { return Some(c); }
        let (learned, _) = self.reports.journal_of(&set.session)?.as_ref()?.as_ref()?;
        rustam_client::journal::conversation_at(learned, store::written(&set.id)?).map(str::to_owned)
    }
    /// The sets of `conversation`: the ones not answered (live ones first, then the kept ones left open), and the ones
    /// that are over, newest first.
    fn kept_items(&self, conversation: &str) -> (Vec<Item<'_>>, Vec<Item<'_>>) {
        let mut waiting = Vec::new();
        for (session, list) in &self.questions.sets {
            let running = self.model.sessions.iter().any(|r| r.terminal.as_deref() == Some(session.as_str()) && !super::super::view::ended(r));
            for shown in list.iter().filter(|s| self.set_conversation(&s.set).as_deref() == Some(conversation)) {
                let draft = shown.draft();
                let why = if running { tr("The session runs in its own tab: answer there") } else { tr("The session has ended") };
                waiting.push(Item { session, id: &shown.set.id, title: shown.set.title.as_deref(), questions: &shown.set.questions, answers: draft.answers,
                    ends: shown.cards.iter().map(|c| c.end).collect(), why: Some(why.into_owned()) });
            }
        }
        let mut over = Vec::new();
        for k in self.questions.kept.iter().rev().filter(|k| k.kept.conversation() == Some(conversation)) {
            let item = |why: Option<String>| Item { session: &k.session, id: &k.id, title: k.kept.title.as_deref(), questions: &k.kept.questions, answers: k.kept.answers.clone(),
                ends: (0..k.kept.questions.len()).map(|q| k.kept.ends.get(q).copied()).collect(), why };
            if k.kept.open() { waiting.push(item(Some(tr("The session has ended").into_owned()))); } else { over.push(item(None)); }
        }
        (waiting, over)
    }
    /// «Questions» in the reader's bar: while its conversation has a set, not answered or kept.
    pub(in crate::ui) fn kept_button(&self) -> Option<Node> {
        let conversation = self.shown_reader()?;
        let (waiting, over) = self.kept_items(conversation);
        (!waiting.is_empty() || !over.is_empty()).then(|| {
            let mut n = button(0, self.questions.showing);
            n.behave.tooltip = Some(if self.questions.showing { tr("Hide the questions") } else { tr("Show the questions of this conversation") }.into_owned());
            n
        })
    }
    /// The pictures of the questions the reader's panel shows, for the gallery's prepare.
    pub(in crate::ui) fn kept_images(&self) -> Vec<PathBuf> {
        let Some(conversation) = self.shown_reader() else { return Vec::new() };
        let (waiting, over) = self.kept_items(conversation);
        let open = self.questions.shown.as_ref().is_some_and(|k| self.questions.kept_open.contains(k));
        waiting.iter().chain(over.iter().filter(|_| open)).flat_map(Item::images).collect()
    }
    /// The reader's panel of questions, `width` logical points wide.
    pub(in crate::ui) fn kept_panel(&self, width: f32) -> Option<Node> {
        let conversation = self.shown_reader()?;
        let key = self.questions.shown.as_deref()?;
        let (waiting, over) = self.kept_items(conversation);
        let mut head = Node::new(Key::from_text("ask-head"), Kind::Row);
        head.size.w = fill(); head.size.h = fixed(40.0);
        head.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
        head.style.padding = Edges { left: PAD + 2.0, top: 0.0, right: PAD + CARD_PAD, bottom: 0.0 };
        let mut title = text(Key::from_text("ask-title"), tr("Questions"), rustam_style::Role::Text.color(), 14.0, true);
        title.size.w = fill();
        head.children.push(title);
        let mut close = icon_button(close_key(), "×");
        close.size.w = fixed(28.0); close.size.h = fixed(28.0); close.flex.justify = Justify::Center;
        close.behave.tooltip = Some(tr("Hide the questions").into_owned());
        head.children.push(close);
        let mut content = Node::new(Key::from_text("ask-content"), Kind::Col);
        content.size.w = fill();
        content.flex.gap = 10.0;
        content.style.padding = Edges { left: PAD, top: 0.0, right: PAD, bottom: PAD };
        if waiting.is_empty() && over.is_empty() {
            content.children.push(wrapped(Key::from_text("ask-kept-none"), tr("No questions in this conversation."), rustam_style::Role::TextMuted.color(), 12.0));
        }
        for item in &waiting { content.children.push(self.kept_set(item)); }
        if !over.is_empty() {
            let open = self.questions.kept_open.contains(key);
            let mut band = Node::new(band_key(), Kind::Row);
            band.size.w = fill();
            band.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
            band.style.padding = Edges { left: 4.0, top: 4.0, right: 4.0, bottom: 4.0 };
            band.style.radius = 4.0;
            band.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
            band.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tooltip: Some(if open { tr("Fold the questions answered") } else { tr("Show the questions answered and dismissed, with your answers") }.into_owned()), ..Behave::default() };
            band.children.push(fold_chevron(band_key().child_text("chevron"), open, 12.0, rustam_style::Role::TextMuted.color()));
            band.children.push(text(band_key().child_text("label"), trf("History ({0})", &[&over.len()]), rustam_style::Role::TextMuted.color(), 12.0, true));
            content.children.push(band);
            if open { for item in &over { content.children.push(self.kept_set(item)); } }
        }
        let mut scroll = Node::new(scroll_key(), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
        scroll.size.w = fill(); scroll.size.h = fill();
        scroll.children.push(content);
        Some(panel(super::panel_key(), Some(width), vec![head, scroll]))
    }
    /// One set, read only: its title, each question with the options the owner marked and what he wrote, and what became
    /// of it; a set not answered ends with its buttons dimmed and the reason.
    fn kept_set(&self, item: &Item) -> Node {
        let key = kept_key(item.session, item.id);
        let mut block = Node::new(key, Kind::Col);
        block.size.w = fill(); block.flex.gap = 8.0;
        if let Some(title) = item.title.filter(|t| !t.trim().is_empty()) { block.children.push(wrapped(key.child_text("title"), title, rustam_style::Role::Accent.color(), 14.0)); }
        let empty = Answer::default();
        for (q, question) in item.questions.iter().enumerate() {
            let qkey = key.child_number(q as u64);
            let mut node = Node::new(qkey, Kind::Col);
            node.size.w = fill(); node.flex.gap = 6.0;
            node.style.padding = Edges { left: CARD_PAD, top: CARD_PAD, right: CARD_PAD, bottom: CARD_PAD };
            node.style.radius = 6.0;
            node.style.fill = Some(Fills { normal: rustam_style::Role::Choice.color(), hover: None, pressed: None, disabled: None, selected: None });
            node.children.push(wrapped(qkey.child_text("short"), format!("{}. {}", q + 1, question.short), rustam_style::Role::Text.color(), SIZE));
            if !question.images.is_empty() { node.children.push(super::super::gallery::strip(images_key(item.session, item.id, q), &question.images.iter().map(PathBuf::from).collect::<Vec<_>>(), &self.gallery)); }
            if let Some(details) = question.details.as_deref().filter(|d| !d.trim().is_empty()) { node.children.push(wrapped(qkey.child_text("details"), details, rustam_style::Role::TextMuted.color(), 12.0)); }
            let answer = item.answers.get(q).unwrap_or(&empty);
            for (o, option) in question.options.iter().enumerate() {
                let on = answer.chosen.contains(&o);
                let mut row = Node::new(qkey.child_text("option").child_number(o as u64), Kind::Row);
                row.size.w = fill(); row.flex = Flex { gap: 6.0, align: Align::Start, ..Flex::default() };
                let glyph = match (question.multi, on) { (true, true) => "☑", (true, false) => "☐", (false, true) => "●", (false, false) => "○" };
                let mut mark = text(row.key.child_text("mark"), glyph, rustam_style::Role::Accent.color(), 14.0, false);
                mark.size.w = fixed(16.0);
                row.children.push(mark);
                row.children.push(wrapped(row.key.child_text("label"), option, if on { rustam_style::Role::Text.color() } else { rustam_style::Role::TextMuted.color() }, SIZE));
                node.children.push(row);
            }
            let written = answer.text.trim_end();
            if !written.is_empty() {
                let mut said = wrapped(qkey.child_text("answer"), written, rustam_style::Role::Text.color(), SIZE);
                said.style.padding = Edges { left: 8.0, top: 4.0, right: 8.0, bottom: 4.0 };
                said.style.radius = 4.0;
                said.style.fill = Some(Fills { normal: rustam_style::Role::WorkGround.color(), hover: None, pressed: None, disabled: None, selected: None });
                node.children.push(said);
            }
            let end = item.ends.get(q).copied().flatten();
            let fate = match end {
                Some(e @ End { fate: Fate::Sent, .. }) => when(&e).map_or_else(|| tr("Sent").into_owned(), |t| trf("Sent {0}", &[&t])),
                Some(e @ End { fate: Fate::Dismissed, .. }) => when(&e).map_or_else(|| tr("Dismissed").into_owned(), |t| trf("Dismissed {0}", &[&t])),
                Some(End { fate: Fate::Open, .. }) | None => tr("Not answered").into_owned(),
            };
            node.children.push(text(qkey.child_text("fate"), fate, rustam_style::Role::TextMuted.color(), 12.0, false));
            block.children.push(node);
        }
        if let Some(why) = item.why.as_deref().filter(|_| item.waiting()) {
            let mut foot = Node::new(key.child_text("foot"), Kind::Col);
            foot.size.w = fill(); foot.flex.gap = 8.0;
            foot.style.padding.top = 6.0; foot.style.padding.bottom = SET_GAP;
            foot.children.push(wrapped(key.child_text("why"), why, rustam_style::Role::TextMuted.color(), 12.0));
            let mut buttons = Node::new(key.child_text("buttons"), Kind::Row);
            buttons.size.w = fill(); buttons.flex = Flex { gap: 8.0, align: Align::Center, ..Flex::default() };
            let several = item.ends.iter().filter(|e| e.is_none_or(|e| e.fate == Fate::Open)).count() > 1;
            // Both on the plain ground: a bright «Send» would read as one that sends.
            let mut send = big_button(key.child_text("send"), &if several { tr("Send all") } else { tr("Send") }, plain_fill());
            send.behave.tooltip = Some(why.to_owned());
            let mut dismiss = big_button(key.child_text("dismiss"), &if several { tr("Dismiss all") } else { tr("Dismiss") }, plain_fill());
            dismiss.behave.tooltip = Some(why.to_owned());
            buttons.children.push(super::super::view::dimmed(send));
            buttons.children.push(super::super::view::dimmed(dismiss));
            foot.children.push(buttons);
            block.children.push(foot);
        }
        block
    }
    /// A click on the reader's panel of questions. `None`: not its key.
    pub(in crate::ui) fn kept_click(&mut self, key: Key, cx: &mut crate::app::Cx) -> Option<bool> {
        let shown = self.questions.shown.clone().filter(|k| reader_conversation(k).is_some())?;
        if key == band_key() || key == band_key().child_text("label") {
            if !self.questions.kept_open.remove(&shown) { self.questions.kept_open.insert(shown); }
            return Some(true);
        }
        let conversation = reader_conversation(&shown)?.to_owned();
        let (waiting, over) = self.kept_items(&conversation);
        let picture = waiting.iter().chain(over.iter()).find_map(|item| item.questions.iter().enumerate().find_map(|(q, question)| {
            let at = super::super::gallery::hit(images_key(item.session, item.id, q), key, question.images.len())?;
            Some((question.images.iter().map(PathBuf::from).collect::<Vec<_>>(), at))
        }));
        let (paths, at) = picture?;
        self.gallery_open(paths, at, cx);
        Some(true)
    }
    /// Before each layout: the origin of each kept set not completed by the current rule is completed once from the
    /// journal of its session (asked once, `Ui::read_journal`; the answer is the reports' table, `Reports::learn`) and
    /// written into its file: the conversation its session ran at its time, the folder it ran in. The live sets without a
    /// conversation of their own have their session's journal asked the same way (the reader finds them by it).
    pub(in crate::ui) fn kept_origins(&mut self) {
        let mut ask: Vec<String> = self.questions.kept.iter().filter(|k| !k.kept.origin.as_ref().is_some_and(Origin::done)).map(|k| k.session.clone()).collect();
        ask.extend(self.questions.sets.iter().filter(|(_, l)| l.iter().any(|s| s.set.origin.as_ref().and_then(|o| o.conversation.as_ref()).is_none())).map(|(s, _)| s.clone()));
        ask.sort(); ask.dedup();
        for session in ask {
            if self.reports.journal_of(&session).is_none() { self.reports.await_journal(&session); self.read_journal(&session); }
        }
        let Some(history) = self.questions.history.clone() else { return };
        let mut done: Vec<(String, String, Origin)> = Vec::new();
        for k in self.questions.kept.iter().filter(|k| !k.kept.origin.as_ref().is_some_and(Origin::done)) {
            let Some(Some(journaled)) = self.reports.journal_of(&k.session) else { continue };
            let had = k.kept.origin.clone().unwrap_or_else(|| Origin { session: k.session.clone(), ..Origin::default() });
            let at = store::written(&k.id);
            let conversation = had.conversation.clone().or_else(|| journaled.as_ref().and_then(|(learned, _)| rustam_client::journal::conversation_at(learned, at?).map(str::to_owned)));
            let project = had.project.clone().or_else(|| journaled.as_ref().and_then(|(_, cwd)| cwd.clone()));
            done.push((k.session.clone(), k.id.clone(), Origin { session: k.session.clone(), conversation, project, checked: true, rule: rustam_data::report::ORIGIN_RULE }));
        }
        for (session, id, origin) in done {
            let Some(k) = self.questions.kept.iter_mut().find(|k| k.session == session && k.id == id) else { continue };
            k.kept.origin = Some(origin);
            // Written in place: the history keeps as many as it had.
            if let Err(e) = store::write_kept(&history, &session, &id, &k.kept, usize::MAX) { eprintln!("rustam: questions: history origin {session}/{id}: {e}"); }
        }
    }
    /// The conversation went to the trash («Delete» of its row): its questions go with it — its kept sets, and the live
    /// sets asked in it (of `session`, the one that ran it, also those that do not say their conversation), so none of
    /// them is kept when their session goes.
    pub(in crate::ui) fn ask_conversation_gone(&mut self, conversation: &str, session: Option<&str>) {
        if let Some(history) = self.questions.history.clone() {
            for k in self.questions.kept.iter().filter(|k| k.kept.conversation() == Some(conversation)) {
                if let Err(e) = store::remove_kept(&history, &k.session, &k.id) { eprintln!("rustam: questions: history remove {}/{}: {e}", k.session, k.id); }
            }
        }
        self.questions.kept.retain(|k| k.kept.conversation() != Some(conversation));
        let gone: Vec<(String, String)> = self.questions.sets.iter().flat_map(|(s, list)| list.iter().map(move |x| (s, x)))
            .filter(|(s, x)| match self.set_conversation(&x.set) { Some(c) => c == conversation, None => session == Some(s.as_str()) })
            .map(|(s, x)| (s.clone(), x.set.id.clone())).collect();
        for (s, id) in gone {
            if let Some(root) = &self.questions.root && let Err(e) = store::remove_set(root, &s, &id) { eprintln!("rustam: questions: remove {s}/{id}: {e}"); }
            if let Some(list) = self.questions.sets.get_mut(&s) { list.retain(|x| x.set.id != id); if list.is_empty() { self.questions.sets.remove(&s); } }
            self.questions.closed.remove(&(s, id));
        }
        self.questions.kept_open.remove(&reader_key(conversation));
    }
}
