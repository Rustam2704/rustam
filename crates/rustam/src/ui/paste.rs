//! Who asked a paste: the one owner of that record in the window.
//!
//! A paste is asked during one event (Ctrl+V, the terminal menu's Paste, the middle button) and answered later
//! (`InputEvent::PasteAnswer`): the board is read from a pipe, which for a large picture takes tens of milliseconds, and
//! the owner may have changed tabs meanwhile. So the asker is written down when the paste is asked, with a ticket the
//! answer carries back (`Cx::claim_pastes`), and the answer goes to it:
//! - a terminal node (`with_pane` claims what was asked during its call, after the mark it took before): its session,
//!   shown or not; the session gone, the record goes with it (`Askers::session_gone`);
//! - a field of the window (`Content::event` claims the rest): only while that same field still has the keyboard;
//!   a field that is gone (a dialog closed, the tab left) loses the answer quietly, and its record goes then.

use crate::i18n::tr;
use std::collections::HashMap;

use crate::app::{Board, Content, Cx, PasteMark, Pasted};
use crate::wl::input::InputEvent;

use super::Ui;

/// What had the keyboard among the window's own fields: a field asker is the same one only while all of this is.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Holder {
    dialog: bool,
    popups: (bool, bool, bool, bool, bool),
    /// The holder among the window's places (`keyboard.rs`): the overview's field, a place of the questions panel, the
    /// search field or its results, the terminal, a part of the reader.
    keys: super::Holder,
    /// The row of the open reader (whose part the holder may be).
    reader: Option<u64>,
    pane: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Asker {
    /// The terminal node of this session.
    Term(String),
    /// A field of the window.
    Field(Holder),
}

/// The pastes asked and not answered yet, by their tickets.
#[derive(Default)]
pub(super) struct Askers { last: u64, waiting: HashMap<u64, Asker> }

impl Askers {
    /// The pastes asked after `mark` in this pass that nobody named yet are `asker`'s.
    pub(super) fn claim(&mut self, cx: &mut Cx, mark: PasteMark, asker: impl Fn() -> Asker) {
        let last = &mut self.last;
        for ticket in cx.claim_pastes(mark, || { *last += 1; *last }) { self.waiting.insert(ticket, asker()); }
    }
    /// Who asked the paste of this answer; the record goes with its answer.
    pub(super) fn answered(&mut self, ticket: u64) -> Option<Asker> { self.waiting.remove(&ticket) }
    /// The session went: the pastes its terminal asked go with it, whether or not their answer ever comes (a board owner
    /// that keeps its pipe open never answers). True when one was waiting.
    pub(super) fn session_gone(&mut self, session: &str) -> bool {
        let before = self.waiting.len();
        self.waiting.retain(|_, asker| !matches!(asker, Asker::Term(s) if s == session));
        self.waiting.len() != before
    }
}

impl Ui {
    /// What has the keyboard among the window's fields now (`Holder`).
    pub(super) fn paste_holder(&self) -> Holder {
        Holder {
            dialog: self.dialog.is_some(),
            popups: (self.menu.is_some(), self.chrome_open(), self.icon_picker.is_open(), self.move_picker.is_open(), self.quick.is_open()),
            keys: self.keys,
            reader: self.reader.row(),
            pane: self.pane.as_ref().map(|open| open.session.clone()),
        }
    }
    /// The pastes the terminal node asked during a call on it (`with_pane`: the asks after `mark`, taken before the call)
    /// are its session's; an ask made before the call is not.
    pub(super) fn claim_pane_pastes(&mut self, mark: PasteMark, cx: &mut Cx) {
        let Some(session) = self.pane.as_ref().map(|open| open.session.clone()) else { return };
        self.pastes.claim(cx, mark, || Asker::Term(session.clone()));
    }
    /// The pastes asked during an event outside the node's calls (those it named at once) are the field's that has the
    /// keyboard.
    pub(super) fn claim_field_pastes(&mut self, cx: &mut Cx) {
        let holder = self.paste_holder();
        // a field that no longer has the keyboard takes no answer: its record goes now, not with an answer that may
        // never come (a board owner that leaves its pipe open)
        self.pastes.waiting.retain(|_, asker| !matches!(asker, Asker::Field(h) if *h != holder));
        self.pastes.claim(cx, PasteMark::default(), || Asker::Field(holder.clone()));
    }
    /// The answer to a paste goes to whoever asked it (`Askers`):
    /// - the node of a session still shown takes it as its own paste;
    /// - a session still running whose tab is not shown is asked to paste the text or the paths into its input box
    ///   (`paste_to`, as a saved picture's path, `paste_saved_picture`; a refusal is a toast); a picture is saved first
    ///   and its path goes the same way; a session that is gone is told in a toast;
    /// - a field that still has the keyboard takes it as before; any other answer is dropped.
    pub(super) fn paste_answer(&mut self, ticket: u64, board: Board, content: Pasted, cx: &mut Cx) {
        match self.pastes.answered(ticket) {
            Some(Asker::Term(session)) if self.pane.as_ref().is_some_and(|open| open.session == session) => {
                self.with_pane(cx, |pane, cx| pane.event(InputEvent::Pasted { board, content }, cx));
            }
            Some(Asker::Term(session)) => self.paste_to_left_session(&session, content, cx),
            Some(Asker::Field(holder)) if holder == self.paste_holder() => self.event_inner(InputEvent::Pasted { board, content }, cx),
            Some(Asker::Field(_)) | None => {}
        }
    }
    /// A paste into the terminal of `session`, whose tab was left before the board was read.
    fn paste_to_left_session(&mut self, session: &str, content: Pasted, cx: &mut Cx) {
        let (text, terminal) = match content {
            Pasted::Text(text) => (Some(text).filter(|t| !t.is_empty()), true),
            Pasted::Files(files) => (crate::term::files_path_text(&files), false),
            Pasted::Picture { mime, bytes } => {
                // saved on the reader's worker; its path goes to the session when it is written (`reader_wake`)
                self.reader.save_for_terminal(session.to_owned(), mime, bytes);
                self.reader_wake(cx);
                (None, true)
            }
            Pasted::Image => { self.toast_error(tr(crate::term::PICTURE_UNREADABLE).into_owned(), cx); (None, true) }
            Pasted::Empty => (None, true),
        };
        let Some(text) = text else { return };
        self.paste_into_left_terminal(session, text, terminal, cx);
    }
    /// `text` for the terminal of `session`, whose tab is not shown: asked of its session (`paste_for_tab`) — `terminal`:
    /// into the terminal as the shown node pastes a text or a picture's path (framed when the program asked for
    /// bracketed paste, whatever program it is); otherwise into Claude Code's input box, as the node pastes files'
    /// paths. A tab that is closed, a request not sent and a refusal are told in the paste's own words.
    pub(super) fn paste_into_left_terminal(&mut self, session: &str, text: String, terminal: bool, cx: &mut Cx) {
        let name = self.paste_tab_name(session);
        if !self.live_targets().iter().any(|(_, t, _)| t == session) {
            self.toast_error(super::conversation::paste_not_reached(&name, &tr("its tab is closed")), cx);
            return;
        }
        if let Err(why) = self.paste_for_tab(session, &name, text, terminal) { self.toast_error(why, cx); }
    }
    /// The name of the tab of `session` as its row shows it ("its tab" once the row is gone too).
    pub(super) fn paste_tab_name(&self, session: &str) -> String {
        self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(session)).map_or_else(|| tr("its tab").into_owned(), |s| s.name.clone())
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;
    use std::sync::Arc;

    use super::*;
    use crate::app::{PasteAsk, Size};
    use crate::ui::model::Model;
    use crate::ui::script::ScriptAction;
    use crate::ui::UiStats;
    use crate::wl::input::Modifiers;
    use rustam_proto::frame::Message;

    type Sent = Rc<RefCell<Vec<(String, Message)>>>;
    /// The sample's terminal tab (row 13, session "sample-tab") shown with the keyboard; what goes to sessions is logged.
    fn with_term() -> (Ui, Cx, Sent) {
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let sent: Sent = Rc::default();
        let log = sent.clone();
        ui.link.hooks.send = Some(Box::new(move |session, message| { log.borrow_mut().push((session.to_owned(), message)); Ok(()) }));
        ui.run_script(ScriptAction::SelectSession(13), &mut cx);
        assert!(ui.pane.as_ref().is_some_and(|open| open.session == "sample-tab") && ui.term_keys());
        (ui, cx, sent)
    }
    /// Ctrl+Shift+V pressed and released in the window.
    fn ctrl_shift_v(ui: &mut Ui, cx: &mut Cx) {
        let mods = Modifiers { ctrl: true, shift: true, ..Modifiers::default() };
        for pressed in [true, false] {
            ui.event(InputEvent::Key { raw: 55, keysym: 0x56, unshifted: 0x76, base: 0x76, keypad: false, text: None, mods, pressed, repeat: false }, cx);
        }
    }
    /// The one paste asked meanwhile: its ticket names an asker.
    fn asked(cx: &mut Cx) -> PasteAsk {
        let (plain, pictures) = cx.take_paste_asks();
        let all: Vec<PasteAsk> = plain.into_iter().chain(pictures).collect();
        assert_eq!(all.len(), 1, "one paste asked: {all:?}");
        assert_ne!(all[0].ticket, 0, "its asker is named");
        all[0]
    }
    fn pastes_to(sent: &Sent, session: &str) -> Vec<String> {
        sent.borrow().iter().filter(|(s, _)| s == session).filter_map(|(_, m)| if let Message::Paste(p) = m { Some(p.text.clone()) } else { None }).collect()
    }
    fn terminal_pastes(sent: &Sent, session: &str) -> Vec<bool> {
        sent.borrow().iter().filter(|(s, _)| s == session).filter_map(|(_, m)| if let Message::Paste(p) = m { Some(p.terminal) } else { None }).collect()
    }
    fn png() -> Vec<u8> {
        let mut p = tiny_skia::Pixmap::new(4, 4).unwrap();
        p.fill(tiny_skia::Color::from_rgba8(200, 30, 30, 255));
        p.encode_png().unwrap()
    }

    /// The paste of tab A is read after the owner went to tab B (another terminal): the text and the picture go to A's
    /// session, none to B's node; a ticket answered once is not answered again.
    #[test]
    fn a_paste_asked_in_one_tab_and_read_after_another_was_shown_goes_to_the_tab_that_asked() {
        let (mut ui, mut cx, sent) = with_term();
        let dir = crate::ui::test_dir::TestDir::new("pa", "left-tab");
        ui.reader.paste_dir = Some(dir.to_path_buf());
        ctrl_shift_v(&mut ui, &mut cx);
        let text = asked(&mut cx);
        ui.run_script(ScriptAction::SelectSession(14), &mut cx);
        assert!(ui.pane.as_ref().is_some_and(|open| open.session == "sample-ended"), "tab B, a terminal of its own, is shown");
        ui.event(InputEvent::PasteAnswer { ticket: text.ticket, board: text.board, content: Pasted::Text("hello".into()) }, &mut cx);
        assert_eq!(pastes_to(&sent, "sample-tab"), ["hello"], "the text goes to the session of the tab that asked");
        assert!(pastes_to(&sent, "sample-ended").is_empty());
        ui.event(InputEvent::PasteAnswer { ticket: text.ticket, board: text.board, content: Pasted::Text("again".into()) }, &mut cx);
        assert_eq!(pastes_to(&sent, "sample-tab").len(), 1, "an answer already given is not given again");
        // the picture: back to A, asked, B shown again before it is read
        ui.run_script(ScriptAction::SelectSession(13), &mut cx);
        ctrl_shift_v(&mut ui, &mut cx);
        let picture = asked(&mut cx);
        ui.run_script(ScriptAction::SelectSession(14), &mut cx);
        ui.event(InputEvent::PasteAnswer { ticket: picture.ticket, board: picture.board, content: Pasted::Picture { mime: "image/png".into(), bytes: png() } }, &mut cx);
        ui.reader_wake(&mut cx);
        let files: Vec<_> = std::fs::read_dir(&*dir).unwrap().flatten().map(|e| e.path()).collect();
        assert_eq!(files.len(), 1, "the picture is saved");
        assert_eq!(pastes_to(&sent, "sample-tab")[1], crate::term::picture_path_text(&files[0]), "its path goes to the session that asked");
        assert!(pastes_to(&sent, "sample-ended").is_empty() && ui.toasts.current().is_none());
        assert_eq!(terminal_pastes(&sent, "sample-tab"), [true, true], "both into the terminal, whatever program runs there, not Claude Code's box");
        // copied files: their paths go to Claude Code's input box, as the shown node pastes them
        ui.run_script(ScriptAction::SelectSession(13), &mut cx);
        ctrl_shift_v(&mut ui, &mut cx);
        let files = asked(&mut cx);
        ui.run_script(ScriptAction::SelectSession(14), &mut cx);
        ui.event(InputEvent::PasteAnswer { ticket: files.ticket, board: files.board, content: Pasted::Files(vec!["/tmp/a b".into()]) }, &mut cx);
        assert_eq!(terminal_pastes(&sent, "sample-tab"), [true, true, false]);
    }
    /// A refusal of the session that asked is told in the paste's own words, with the tab's name.
    #[test]
    fn a_refused_paste_for_a_left_tab_is_told_in_the_pastes_words() {
        let (mut ui, mut cx, sent) = with_term();
        ctrl_shift_v(&mut ui, &mut cx);
        let ask = asked(&mut cx);
        ui.run_script(ScriptAction::SelectSession(14), &mut cx);
        ui.event(InputEvent::PasteAnswer { ticket: ask.ticket, board: ask.board, content: Pasted::Text("hello".into()) }, &mut cx);
        let id = sent.borrow().iter().find_map(|(s, m)| if let (true, Message::Paste(p)) = (s == "sample-tab", m) { Some(p.id) } else { None }).unwrap();
        ui.paste_answered("sample-tab", rustam_proto::Pasted { id, refused: Some("the program has exited".into()) }, &mut cx);
        let name = ui.paste_tab_name("sample-tab");
        assert_eq!(ui.toasts.current().map(|(t, _)| t.to_owned()), Some(format!("The paste did not reach {name}: the program has exited")));
    }
    /// RU-111 (1): who asked a paste is told by where it was asked, not by which claim runs first. A field's paste asked
    /// before a call on the terminal node in the same pass stays the field's; the node's own ask during the call is its
    /// session's.
    #[test]
    fn a_paste_asked_before_a_call_on_the_node_is_not_taken_for_the_nodes() {
        let (mut ui, mut cx, _sent) = with_term();
        cx.paste(Board::Clipboard);
        ui.with_pane(&mut cx, |_, _| ());
        ui.with_pane(&mut cx, |_, cx| cx.paste(Board::Primary));
        ui.claim_field_pastes(&mut cx);
        let (plain, _) = cx.take_paste_asks();
        assert_eq!(plain.len(), 2);
        assert!(matches!(ui.pastes.answered(plain[0].ticket), Some(Asker::Field(_))), "the field's ask stays the field's");
        assert_eq!(ui.pastes.answered(plain[1].ticket), Some(Asker::Term("sample-tab".into())), "the node's ask is its session's");
    }
    /// RU-111 (2): a paste the terminal asked waits no longer than its session: a board owner that keeps its pipe open
    /// never answers, and the record went only with the window. The session gone, its record goes, and it is told.
    #[test]
    fn a_paste_of_a_session_that_ended_waits_no_more() {
        let (mut ui, mut cx, _sent) = with_term();
        ctrl_shift_v(&mut ui, &mut cx);
        let ask = asked(&mut cx);
        assert_eq!(ui.pastes.waiting.get(&ask.ticket), Some(&Asker::Term("sample-tab".into())));
        ui.session_event(rustam_client::sessions::SessionEvent::Removed("sample-tab".into(), None), &mut cx);
        assert!(ui.pastes.waiting.is_empty(), "the record went with the session");
        let told = ui.toasts.current().map(|(t, _)| t.to_owned());
        assert!(told.as_deref().is_some_and(|t| t.starts_with("The paste did not reach") && t.ends_with("the session ended")), "{told:?}");
        ui.event(InputEvent::PasteAnswer { ticket: ask.ticket, board: ask.board, content: Pasted::Text("late".into()) }, &mut cx);
        assert!(ui.pastes.waiting.is_empty());
    }
    /// The tab that asked is shown again when its paste is read: its node takes it (not the session's input box); the
    /// session of a tab that is gone by then is told in a toast.
    #[test]
    fn a_paste_read_when_its_tab_is_back_goes_to_its_node_and_one_for_a_gone_session_is_told() {
        let (mut ui, mut cx, sent) = with_term();
        ctrl_shift_v(&mut ui, &mut cx);
        let ask = asked(&mut cx);
        ui.run_script(ScriptAction::SelectSession(12), &mut cx);
        ui.run_script(ScriptAction::SelectSession(13), &mut cx);
        let seen = |ui: &mut Ui, cx: &mut Cx| ui.with_pane(cx, |pane, _| pane.input_seen()).unwrap() + sent.borrow().iter().filter(|(_, m)| matches!(m, Message::Input(_))).count();
        let before = seen(&mut ui, &mut cx);
        ui.event(InputEvent::PasteAnswer { ticket: ask.ticket, board: ask.board, content: Pasted::Text("x".into()) }, &mut cx);
        assert!(pastes_to(&sent, "sample-tab").is_empty() && ui.toasts.current().is_none(), "not the session's input box");
        assert!(seen(&mut ui, &mut cx) > before, "the node took it as its own paste");
        ctrl_shift_v(&mut ui, &mut cx);
        let ask = asked(&mut cx);
        ui.pastes.waiting.insert(ask.ticket, Asker::Term("gone".into()));
        ui.event(InputEvent::PasteAnswer { ticket: ask.ticket, board: ask.board, content: Pasted::Text("x".into()) }, &mut cx);
        assert_eq!(ui.toasts.current(), Some(("The paste did not reach its tab: its tab is closed", true)));
    }
}
