//! Dictation into the panel's answer fields: Space held in a field speaks into it (`rustam-voice`: Anthropic's
//! speech-to-text service with the Claude subscription sign-in, as Claude Code's own hold-to-talk does).
//!
//! The window sees the key go down, repeat and come up, so nothing is guessed and no timer is kept:
//! - Space goes down in a field: nothing is typed yet (`pending`);
//! - it comes up before it repeats: it was a tap, one space is typed. Another key pressed while it is down types the
//!   space first, so fast typing keeps its order;
//! - the compositor's first repeat of it: it is held. The microphone and the connection start, and the field shows
//!   what is heard as a composition preview at the caret (`Editor::set_preedit`), the way an input method does;
//! - it comes up (or the window loses the keyboard, `Ui::voice_keyboard_left`): the hold is released; the service's final text replaces the
//!   preview (`Editor::commit_preedit`), with the spaces Claude Code puts around dictated words;
//! - Esc, or the keyboard leaving the field, discards the hold: nothing is inserted.
//!
//! Who owns what: one hold at a time is `Voice::running`, and its field is named by session, set and question, not by
//! a place in a list. The worker thread of the hold only sends events; they reach the loop through a channel and are
//! applied in `Ui::take_voice`, tagged with the hold's number so that a discarded hold's late events change nothing.
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use calloop::LoopHandle;
use calloop::channel::{Event as Msg, Sender, channel};
use rustam_edit::{Editor, Move};
use rustam_voice::{Breaker, Env, Event, Hold, Mic};
use super::{Shown, Spot};
use crate::app::Cx;
use crate::ui::Ui;
use crate::wl::Win;
use crate::wl::input::{InputEvent, Modifiers};

const SPACE: u32 = 0x20;
const ESC: u32 = 0xff1b;
/// The preview while nothing has been recognised yet: the field is listening.
const LISTENING: &str = "…";

/// A running hold, as the panel needs it: it can be released; dropping it discards it.
pub(in crate::ui) trait Dictation {
    fn release(&self);
}
impl Dictation for Hold {
    fn release(&self) { Hold::release(self); }
}
type Sink = Box<dyn Fn(Event) + Send>;
/// Starts a hold for a project folder; the real one opens the microphone and connects.
type Starter = Box<dyn FnMut(Option<&Path>, Sink) -> Box<dyn Dictation>>;

struct Running {
    serial: u64,
    hold: Box<dyn Dictation>,
    session: String,
    set: String,
    question: usize,
    /// A space goes before / after the dictated words (what stood beside the caret when the hold began).
    lead: bool,
    tail: bool,
    released: bool,
}

pub(super) struct Voice {
    start: Starter,
    /// The loop's end of the channel the holds' threads send into; none without a loop (tests, before `attach`).
    tx: Option<Sender<(u64, Event)>>,
    inbox: Rc<RefCell<Vec<(u64, Event)>>>,
    /// Space is down in a field and has neither repeated nor been typed.
    pending: bool,
    running: Option<Running>,
    serial: u64,
}
impl Default for Voice {
    fn default() -> Self {
        // One breaker for the window's life: repeated early failures pause new holds, as in Claude Code.
        let breaker = Breaker::default();
        let start: Starter = Box::new(move |project, sink| Box::new(rustam_voice::start(&Env::user(), project, &breaker, Box::new(Mic), sink)));
        Self { start, tx: None, inbox: Rc::default(), pending: false, running: None, serial: 0 }
    }
}
impl Voice {
    /// Join the loop: the holds' events wake it.
    pub(super) fn attach(&mut self, handle: &LoopHandle<'static, Win>) {
        let (tx, rx) = channel();
        let inbox = self.inbox.clone();
        match handle.insert_source(rx, move |msg, _, _| if let Msg::Msg(event) = msg { inbox.borrow_mut().push(event); }) {
            Ok(_) => self.tx = Some(tx),
            Err(e) => eprintln!("rustam: dictation: {}", e.error),
        }
    }
    /// A starter that opens nothing and writes down what the panel asked of it; the events are pushed by the test.
    #[cfg(test)]
    pub(super) fn fake(&mut self) -> Rc<RefCell<Vec<String>>> {
        struct Fake(Rc<RefCell<Vec<String>>>);
        impl Dictation for Fake {
            fn release(&self) { self.0.borrow_mut().push("release".into()); }
        }
        impl Drop for Fake {
            fn drop(&mut self) { self.0.borrow_mut().push("drop".into()); }
        }
        let log = Rc::new(RefCell::new(Vec::new()));
        let seen = log.clone();
        self.start = Box::new(move |project, _| {
            seen.borrow_mut().push(format!("start {}", project.map_or(String::new(), |p| p.display().to_string())));
            Box::new(Fake(seen.clone()))
        });
        log
    }
    /// What the running hold's thread would send (`old: true` — a hold before it).
    #[cfg(test)]
    pub(super) fn push(&mut self, event: Event, old: bool) { self.inbox.borrow_mut().push((self.serial - u64::from(old), event)); }
}

/// Whether a space goes before and after words put at the caret: Claude Code's rule — before when something that is
/// not whitespace stands before the caret, after when something that is not whitespace stands after it.
fn spaces(editor: &Editor) -> (bool, bool) {
    let (before, after) = editor.beside_caret();
    (before.is_some_and(|c| !c.is_whitespace()), after.is_some_and(|c| !c.is_whitespace()))
}

impl super::Questions {
    fn shown_by_id(&mut self, session: &str, set: &str) -> Option<&mut Shown> { self.sets.get_mut(session)?.iter_mut().find(|s| s.set.id == set) }
}

impl Ui {
    /// The keys of a hold, before the field sees them. True: the event is taken.
    pub(super) fn voice_event(&mut self, session: &str, ev: &InputEvent, cx: &mut Cx) -> bool {
        match ev {
            InputEvent::Key { keysym, mods, pressed, repeat, .. } if self.ask_keys() => {
                let Some(Spot::Field(k, q)) = self.questions.focus else { return false };
                if self.questions.voice.running.is_some() {
                    // The keys are the hold's until it ends: Space up finishes it, Esc discards it, nothing is typed over the preview.
                    match (*keysym, *pressed) {
                        (SPACE, false) => self.voice_release(),
                        (ESC, true) => { self.voice_cancel(); self.rebuild(cx); }
                        _ => {}
                    }
                    return true;
                }
                let plain = !mods.ctrl && !mods.alt && !mods.logo && !mods.shift;
                if *keysym != SPACE || !plain {
                    if *pressed && std::mem::take(&mut self.questions.voice.pending) { self.voice_type_space(session, k, q, cx); }
                    return false;
                }
                match (*pressed, *repeat) {
                    (true, false) => self.questions.voice.pending = true,
                    (true, true) => if std::mem::take(&mut self.questions.voice.pending) { self.voice_begin(session, k, q, cx); },
                    (false, _) => if std::mem::take(&mut self.questions.voice.pending) { self.voice_type_space(session, k, q, cx); self.rebuild(cx); },
                }
                true
            }
            _ => false,
        }
    }
    /// The tap: one space, typed as the key would have typed it.
    fn voice_type_space(&mut self, session: &str, k: usize, q: usize, cx: &mut Cx) {
        let Some(card) = self.questions.card_mut(session, k, q) else { return };
        if card.field.key(SPACE, SPACE, Modifiers::default(), Some(" "), cx) && let Some(shown) = self.questions.shown_mut(session, k) { shown.dirty = true; }
    }
    fn voice_begin(&mut self, session: &str, k: usize, q: usize, cx: &mut Cx) {
        let Some(set) = self.questions.list(session).get(k).map(|s| s.set.id.clone()) else { return };
        let project = self.model.projects.iter().find(|p| p.id == self.state.selected_project).map(|p| PathBuf::from(&p.path));
        let Some(card) = self.questions.card_mut(session, k, q) else { return };
        let (lead, tail) = spaces(&card.field.editor);
        card.field.editor.set_preedit(LISTENING, None);
        let voice = &mut self.questions.voice;
        voice.serial += 1;
        let serial = voice.serial;
        let sink: Sink = match &voice.tx {
            Some(tx) => { let tx = tx.clone(); Box::new(move |event| { let _ = tx.send((serial, event)); }) }
            None => Box::new(|_| {}),
        };
        let hold = (voice.start)(project.as_deref(), sink);
        voice.running = Some(Running { serial, hold, session: session.to_owned(), set, question: q, lead, tail, released: false });
        self.rebuild(cx);
    }
    /// The keyboard left the window: Space counts as released. A hold ends as a release does; a tap in waiting types nothing.
    pub(in crate::ui) fn voice_keyboard_left(&mut self) {
        self.questions.voice.pending = false;
        self.voice_release();
    }
    fn voice_release(&mut self) {
        if let Some(run) = self.questions.voice.running.as_mut().filter(|r| !r.released) { run.released = true; run.hold.release(); }
    }
    /// The hold is discarded and its preview removed; a Space that is down is no longer a tap in waiting.
    pub(super) fn voice_cancel(&mut self) {
        self.questions.voice.pending = false;
        let Some(run) = self.questions.voice.running.take() else { return };
        if let Some(card) = self.questions.shown_by_id(&run.session, &run.set).and_then(|s| s.cards.get_mut(run.question)) { card.field.editor.clear_preedit(); }
    }
    /// What the hold's thread said since the loop last woke.
    pub(in crate::ui) fn take_voice(&mut self, cx: &mut Cx) {
        let events = std::mem::take(&mut *self.questions.voice.inbox.borrow_mut());
        for (serial, event) in events {
            let Some(run) = self.questions.voice.running.as_ref().filter(|r| r.serial == serial) else { continue };
            let (session, set, question) = (run.session.clone(), run.set.clone(), run.question);
            let (lead, tail) = (if run.lead { " " } else { "" }, if run.tail { " " } else { "" });
            let (said, error) = match event {
                Event::Level(_) => continue,
                Event::Interim(text) => {
                    let shown = if text.is_empty() { LISTENING.to_owned() } else { format!("{lead}{text}") };
                    if let Some(card) = self.questions.shown_by_id(&session, &set).and_then(|s| s.cards.get_mut(question)) { card.field.editor.set_preedit(&shown, None); }
                    self.rebuild(cx);
                    continue;
                }
                Event::Done(text) => (text, None),
                Event::Failed { message, salvaged } => (salvaged, Some(message)),
            };
            self.questions.voice.running = None;
            if let Some(shown) = self.questions.shown_by_id(&session, &set) && let Some(card) = shown.cards.get_mut(question) {
                match said {
                    Some(text) => {
                        card.field.editor.commit_preedit(&format!("{lead}{text}{tail}"));
                        // The caret stays after the words, before the space that parts them from what follows.
                        if !tail.is_empty() { card.field.editor.move_caret(Move::Left, false); }
                        shown.dirty = true;
                    }
                    None => card.field.editor.clear_preedit(),
                }
            }
            if let Some(message) = error { self.toast_error(message, cx); }
            self.rebuild(cx);
        }
    }
}
