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
//! Without a held key (a finger on a screen keyboard, which sends a key whole when it lifts) every field has the same hold
//! on a button under it (`Voice::buttons`): a press starts it, the next press releases it, and «×» beside it, while it runs,
//! discards it. A press on the button puts the keyboard in its field if it was elsewhere, as the field's own press does.
//!
//! The same code serves every field of lines that takes dictation: the panel's answer fields and the draft editor at the
//! bottom of the window (`draft.rs`). A field's owner hands its keys to `Ui::voice_key` with the field's `Target`; the
//! window's change of the keyboard (`Ui::give_keys`) ends a hold whose field lost it.
//!
//! Who owns what: one hold at a time is `Voice::running`, and its field is named by session and `Target` (a set's id and
//! question, the lasting number of one of the owner's own cards, or the session's draft), not by a place in a list: a card removed meanwhile
//! does not send the words into another field, and removing the hold's own card discards it. The worker thread of the hold only sends events; they reach the loop through a channel and are
//! applied in `Ui::take_voice`, tagged with the hold's number so that a discarded hold's late events change nothing.
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use calloop::LoopHandle;
use calloop::channel::{Event as Msg, Sender, channel};
use rustam_edit::{Editor, Move};
use rustam_tree::{Align, AxisRule, Edges, Fills, Flex, Justify, Key, Kind, Leaf, Node, SizeRule};
use rustam_voice::{Breaker, Env, Event, Hold, Mic};
use super::Spot;
use crate::ui::lines::{LinesField, PAD_X};
use crate::ui::widgets::{fill, fixed, icon_button};
use crate::app::Cx;
use crate::i18n::tr;
use crate::ui::Ui;
use crate::wl::Win;
use crate::wl::input::{InputEvent, Modifiers};

const SPACE: u32 = 0x20;
const ESC: u32 = 0xff1b;
/// The preview while nothing has been recognised yet: the field is listening.
const LISTENING: &str = "…";
/// The sound level line under the text of the field being spoken into is this many steps long: a level that does not
/// change the step redraws nothing.
const STEPS: u8 = 12;

/// The step of the level line for a level of the hold's audio, 0..=1.
pub(super) fn step(level: f32) -> u8 { (level.clamp(0.0, 1.0) * f32::from(STEPS)).round() as u8 }

/// A running hold, as the panel needs it: it can be released; dropping it discards it.
pub(in crate::ui) trait Dictation {
    fn release(&self);
}
impl Dictation for Hold {
    fn release(&self) { Hold::release(self); }
}
type Sink = Box<dyn Fn(Event) + Send + Sync>;
/// Starts a hold for a project folder; the real one opens the microphone and connects.
type Starter = Box<dyn FnMut(Option<&Path>, Sink) -> Box<dyn Dictation>>;

/// The field a hold speaks into, within its session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::ui) enum Target { Answer { set: String, question: usize }, Own(u64), Draft }
impl Target {
    /// The key of the target's field node (where its level line goes).
    fn field_key(&self) -> rustam_tree::Key {
        match self { Target::Answer { set, question } => super::field_key(set, *question), Target::Own(n) => super::own_field_key(*n), Target::Draft => crate::ui::draft::field_key() }
    }
    /// The key of the field's dictation button, and of the «×» beside it.
    pub(in crate::ui) fn mic_key(&self) -> Key { self.field_key().child_text("mic") }
    pub(in crate::ui) fn discard_key(&self) -> Key { self.field_key().child_text("discard") }
}

struct Running {
    serial: u64,
    hold: Box<dyn Dictation>,
    session: String,
    target: Target,
    /// A space goes before / after the dictated words (what stood beside the caret when the hold began).
    lead: bool,
    tail: bool,
    released: bool,
    /// The step of the level line now drawn (`step`).
    level: u8,
}

pub(in crate::ui) struct Voice {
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
    /// A hold that is running and speaks into nothing, for the tests of who asks whether one runs.
    #[cfg(test)]
    pub(super) fn pretend_running(&mut self) {
        struct Inert;
        impl Dictation for Inert {
            fn release(&self) {}
        }
        self.running = Some(Running { serial: 1, hold: Box::new(Inert), session: String::new(), target: Target::Own(0), lead: false, tail: false, released: false, level: 0 });
    }
    /// A hold is running (the microphone is open or its words are still coming).
    pub(super) fn is_running(&self) -> bool { self.running.is_some() }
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
    pub(in crate::ui) fn fake(&mut self) -> Rc<RefCell<Vec<String>>> {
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
    /// For `--script` (`ask-voice-hold`): holds open no microphone and no connection; what they hear comes from the
    /// script (`heard`).
    pub(super) fn inert(&mut self) {
        struct Inert;
        impl Dictation for Inert {
            fn release(&self) {}
        }
        self.start = Box::new(|_, _| Box::new(Inert));
    }
    /// For `--script` (`ask-voice-heard`): what the running hold's thread would send now.
    pub(super) fn heard(&mut self, event: Event) {
        if self.running.is_some() { self.inbox.borrow_mut().push((self.serial, event)); }
    }
    /// What the running hold's thread would send (`old: true` — a hold before it).
    #[cfg(test)]
    pub(in crate::ui) fn push(&mut self, event: Event, old: bool) { self.inbox.borrow_mut().push((self.serial - u64::from(old), event)); }
    /// The dictation button of the field `target` of `session`, and, while a hold speaks into that field, «×» that discards
    /// it. The button is lit exactly while the hold runs; its tooltip says what the next press does.
    pub(in crate::ui) fn buttons(&self, session: &str, target: &Target) -> Vec<Node> {
        let hold = self.running.as_ref().filter(|r| r.session == session && r.target == *target);
        let on = hold.is_some();
        let mut mic = crate::ui::theme_icons::with_symbol(icon_button(target.mic_key(), "🎤"), crate::ui::theme_icons::MIC);
        mic.size.w = fixed(36.0); mic.size.h = fixed(28.0);
        mic.behave.tooltip = Some(if on { tr("Stop and insert") } else { tr("Dictate (or hold Space)") }.into_owned());
        mic.style.fill = Some(if on {
            Fills { normal: rustam_style::Role::Accent.color(), hover: Some(rustam_style::Role::Accent.color()), pressed: Some(rustam_style::Role::Accent.color()), disabled: None, selected: None }
        } else {
            Fills { normal: rustam_style::Role::Button.color(), hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None }
        });
        // The lit button is the accent's: its icon is dark on it, as it is light on the dark one.
        if on && let Some(Kind::Leaf(Leaf::Image(icon))) = mic.children.first_mut().map(|c| &mut c.kind) { icon.tint = Some(rustam_style::Role::Panel.color()); }
        let mut out = vec![mic];
        if on {
            let mut discard = icon_button(target.discard_key(), "×");
            discard.size.w = fixed(28.0); discard.size.h = fixed(28.0); discard.flex.justify = Justify::Center;
            discard.behave.tooltip = Some(tr("Discard dictation").into_owned());
            out.push(discard);
        }
        out
    }
    /// The same buttons as a row under the panel's field.
    pub(in crate::ui) fn button_row(&self, session: &str, target: &Target) -> Node {
        let mut row = Node::new(target.field_key().child_text("tools"), Kind::Row);
        row.size.w = fill(); row.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
        row.children = self.buttons(session, target);
        row
    }
    /// The field as the panel draws it: while the key is held in it, with the level line of what the microphone hears
    /// along its bottom edge, inside the field's padding, so nothing around it moves.
    pub(in crate::ui) fn with_meter(&self, session: &str, target: &Target, field: Node) -> Node {
        let Some(run) = self.running.as_ref().filter(|r| !r.released && r.session == session && r.target == *target) else { return field };
        let key = field.key.child_text("voice");
        let mut track = Node::new(key.child_text("track"), Kind::Row);
        track.size.w = fill(); track.size.h = fixed(2.0);
        track.style.radius = 1.0;
        track.style.fill = Some(Fills { normal: rustam_style::Role::Edge.color(), hover: None, pressed: None, disabled: None, selected: None });
        // The level and the rest of the line are always there (a side of no width at silence and at full), so that a new level
        // moves the edge between them in the laid tree without a new layout (`Ui::level_moved`).
        let part = |steps: u8| AxisRule::new(if steps == 0 { SizeRule::Fixed(0.0) } else { SizeRule::Fill(u16::from(steps)) });
        let mut bar = Node::new(key.child_text("level"), Kind::Row);
        bar.size.w = part(run.level); bar.size.h = fill();
        bar.style.radius = 1.0;
        bar.style.fill = Some(Fills { normal: rustam_style::Role::Accent.color(), hover: None, pressed: None, disabled: None, selected: None });
        track.children.push(bar);
        let mut rest = Node::new(key.child_text("rest"), Kind::Row);
        rest.size.w = part(STEPS - run.level); rest.size.h = fill();
        track.children.push(rest);
        let mut line = Node::new(key.child_text("line"), Kind::Col);
        line.size.w = fill(); line.size.h = fill();
        line.flex.justify = Justify::End;
        // Clear of the focus ring (2 points) by one point.
        line.style.padding = Edges { left: PAD_X, top: 0.0, right: PAD_X, bottom: 3.0 };
        line.behave.no_pointer = true;
        line.children.push(track);
        let mut stack = Node::new(key, Kind::Stack);
        stack.size.w = fill();
        stack.children.push(field);
        stack.children.push(line);
        stack
    }
}

/// Whether a space goes before and after words put at the caret: Claude Code's rule — before when something that is
/// not whitespace stands before the caret, after when something that is not whitespace stands after it.
fn spaces(editor: &Editor) -> (bool, bool) {
    let (before, after) = editor.beside_caret();
    (before.is_some_and(|c| !c.is_whitespace()), after.is_some_and(|c| !c.is_whitespace()))
}

impl super::Questions {
    /// The lasting name of the field at a place of the panel.
    pub(super) fn target_of(&self, session: &str, spot: Spot) -> Option<Target> {
        match spot {
            Spot::Field(k, q) => Some(Target::Answer { set: self.list(session).get(k)?.set.id.clone(), question: q }),
            Spot::Own(n) => Some(Target::Own(n)),
            _ => None,
        }
    }
    /// The field a target names, and that its draft has changed (`touch`).
    pub(super) fn target_field(&mut self, session: &str, target: &Target) -> Option<&mut LinesField> {
        match target {
            Target::Answer { set, question } => self.sets.get_mut(session)?.iter_mut().find(|s| s.set.id == *set)?.cards.get_mut(*question).map(|c| &mut c.field),
            Target::Own(n) => self.own.get_mut(session)?.field_mut(*n),
            Target::Draft => None,
        }
    }
    /// The field of question `q` of the shown session's set at place `k` (`--script`).
    pub(super) fn target_of_answer(&self, k: usize, q: usize) -> Option<Target> {
        let session = self.shown.as_deref()?;
        Some(Target::Answer { set: self.list(session).get(k)?.set.id.clone(), question: q })
    }
    /// A dictation button of the session's panel: the place of its field, the field's target, and whether the key is the «×»
    /// beside the button (else the button).
    pub(super) fn mic_at(&self, session: &str, key: Key) -> Option<(Spot, Target, bool)> {
        let answers = self.list(session).iter().enumerate().flat_map(|(k, s)| s.left().map(move |q| (Spot::Field(k, q), Target::Answer { set: s.set.id.clone(), question: q })));
        let own = self.own_cards(session).iter().map(|c| (Spot::Own(c.n), Target::Own(c.n)));
        answers.chain(own).find_map(|(spot, target)| {
            if key == target.mic_key() { Some((spot, target, false)) }
            else if key == target.discard_key() { Some((spot, target, true)) }
            else { None }
        })
    }
    pub(super) fn target_touch(&mut self, session: &str, target: &Target) {
        match target {
            Target::Answer { set, .. } => if let Some(shown) = self.sets.get_mut(session).and_then(|l| l.iter_mut().find(|s| s.set.id == *set)) { shown.dirty = true; },
            Target::Own(_) => if let Some(own) = self.own.get_mut(session) { own.dirty = true; },
            Target::Draft => {}
        }
    }
}

impl Ui {
    /// The keys of the panel's field with the keyboard, before the field sees them (`voice_key`). True: the event is taken.
    pub(super) fn voice_event(&mut self, session: &str, ev: &InputEvent, cx: &mut Cx) -> bool {
        if !self.ask_keys() { return false; }
        let Some(target) = self.ask_spot().filter(|s| s.is_field()).and_then(|spot| self.questions.target_of(session, spot)) else { return false };
        self.voice_key(session, target, ev, cx)
    }
    /// The field of a target: the panel's, or the session's draft (made from the state file's text the first time).
    pub(super) fn voice_field(&mut self, session: &str, target: &Target) -> Option<&mut LinesField> {
        match target {
            Target::Draft => Some(self.draft_field(session)),
            _ => self.questions.target_field(session, target),
        }
    }
    /// The draft of `from` is the draft of `to` now (`Ui::draft_carry`): a hold that speaks into it goes on into the same
    /// editor under its new session, so words that come after the move land in the draft and not under a tab that is gone.
    pub(in crate::ui) fn voice_draft_moved(&mut self, from: &str, to: &str) {
        if let Some(run) = self.questions.voice.running.as_mut().filter(|r| r.session == from && r.target == Target::Draft) { to.clone_into(&mut run.session); }
    }
    /// The target's text changed: its owner keeps it (the panel's drafts are written later, the draft goes to the state file).
    pub(super) fn voice_touch(&mut self, session: &str, target: &Target) {
        match target {
            Target::Draft => self.draft_save(session),
            _ => self.questions.target_touch(session, target),
        }
    }
    /// The keys of a hold in the field `target` of `session`, which has the keyboard, before the field sees them. True: the
    /// event is taken. Every field that takes dictation hands its keys here (the panel's fields, the draft editor).
    pub(in crate::ui) fn voice_key(&mut self, session: &str, target: Target, ev: &InputEvent, cx: &mut Cx) -> bool {
        match ev {
            InputEvent::Key { keysym, mods, pressed, repeat, .. } => {
                if self.questions.voice.running.is_some() {
                    // The keys are the hold's until it ends: Space up finishes it, Esc discards it, nothing is typed over the preview.
                    match (*keysym, *pressed) {
                        // The level line goes with the key: what is left is the service's last words.
                        (SPACE, false) => { self.voice_release(); self.rebuild(cx); }
                        (ESC, true) => { self.voice_cancel(); self.rebuild(cx); }
                        _ => {}
                    }
                    return true;
                }
                let plain = !mods.ctrl && !mods.alt && !mods.logo && !mods.shift;
                if *keysym != SPACE || !plain {
                    if *pressed && std::mem::take(&mut self.questions.voice.pending) { self.voice_type_space(session, &target, cx); }
                    return false;
                }
                match (*pressed, *repeat) {
                    (true, false) => self.questions.voice.pending = true,
                    (true, true) => if std::mem::take(&mut self.questions.voice.pending) { self.voice_begin(session, target, cx); },
                    (false, _) => if std::mem::take(&mut self.questions.voice.pending) { self.voice_type_space(session, &target, cx); self.rebuild(cx); },
                }
                true
            }
            _ => false,
        }
    }
    /// The tap: one space, typed as the key would have typed it.
    fn voice_type_space(&mut self, session: &str, target: &Target, cx: &mut Cx) {
        let Some(field) = self.voice_field(session, target) else { return };
        if field.key(SPACE, SPACE, Modifiers::default(), Some(" "), cx) { self.voice_touch(session, target); }
    }
    /// A press on the dictation button of a field of the panel (`Questions::mic_at`); `None` when `key` is not one.
    pub(super) fn mic_click(&mut self, session: &str, key: Key, cx: &mut Cx) -> Option<bool> {
        let (spot, target, discard) = self.questions.mic_at(session, key)?;
        // The hold speaks into the button's field, which has the keyboard from now on (a second press finds it there).
        if !discard { self.ask_focus(Some(spot)); }
        self.voice_press(session, target, discard, cx);
        Some(true)
    }
    /// The button of a field was pressed (the field has the keyboard): it starts a hold, the next press releases it (the
    /// words are inserted when the service has said the last of them). A press while the last words are awaited changes
    /// nothing; a press of the «×» discards the hold that speaks into this field.
    pub(in crate::ui) fn voice_press(&mut self, session: &str, target: Target, discard: bool, cx: &mut Cx) {
        let mine = self.questions.voice.running.as_ref().map(|r| (r.session == session && r.target == target, r.released));
        match (discard, mine) {
            (true, Some((true, _))) => self.voice_cancel(),
            (true, _) => {}
            (false, Some((true, released))) => if !released { self.voice_release(); },
            // A hold into another field ends as the button's field begins its own.
            (false, _) => { self.voice_cancel(); self.voice_begin(session, target, cx); }
        }
        self.rebuild(cx);
    }
    /// For `--script`: the click on the button of `target` (or on its «×»), by the key the real click has. False: no such
    /// field or button drawn.
    pub(super) fn script_mic(&mut self, target: Option<Target>, discard: bool, cx: &mut Cx) -> bool {
        let Some(target) = target else { return false };
        let key = if discard { target.discard_key() } else { target.mic_key() };
        self.laid.get(key).is_some() && self.ask_click(key, cx).is_some()
    }
    /// For `--script`: a hold into `target` that opens no microphone and no connection (what it hears comes from the script).
    pub(in crate::ui) fn voice_hold_inert(&mut self, session: &str, target: Target, cx: &mut Cx) {
        self.questions.voice.inert();
        self.voice_begin(session, target, cx);
    }
    #[cfg(test)]
    pub(in crate::ui) fn voice_mut(&mut self) -> &mut Voice { &mut self.questions.voice }
    pub(super) fn voice_begin(&mut self, session: &str, target: Target, cx: &mut Cx) {
        let project = self.model.projects.iter().find(|p| p.id == self.state.selected_project).map(|p| PathBuf::from(&p.path));
        let Some(field) = self.voice_field(session, &target) else { return };
        let (lead, tail) = spaces(&field.editor);
        field.editor.set_preedit(LISTENING, None);
        let voice = &mut self.questions.voice;
        voice.serial += 1;
        let serial = voice.serial;
        let sink: Sink = match &voice.tx {
            Some(tx) => { let tx = tx.clone(); Box::new(move |event| { let _ = tx.send((serial, event)); }) }
            None => Box::new(|_| {}),
        };
        let hold = (voice.start)(project.as_deref(), sink);
        voice.running = Some(Running { serial, hold, session: session.to_owned(), target, lead, tail, released: false, level: 0 });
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
    pub(in crate::ui) fn voice_cancel(&mut self) {
        self.questions.voice.pending = false;
        let Some(run) = self.questions.voice.running.take() else { return };
        if let Some(field) = self.voice_field(&run.session, &run.target) { field.editor.clear_preedit(); }
    }
    /// The owner's card `n` of the session goes: a hold speaking into it is discarded with it.
    pub(super) fn voice_card_gone(&mut self, session: &str, n: u64) {
        let into = self.questions.voice.running.as_ref().is_some_and(|r| r.session == session && r.target == Target::Own(n));
        if into { self.voice_cancel(); }
    }
    /// What the hold's thread said since the loop last woke.
    pub(in crate::ui) fn take_voice(&mut self, cx: &mut Cx) {
        let events = std::mem::take(&mut *self.questions.voice.inbox.borrow_mut());
        for (serial, event) in events {
            let Some(run) = self.questions.voice.running.as_mut().filter(|r| r.serial == serial) else { continue };
            if let Event::Level(level) = event {
                // Only a change of the drawn step redraws, and only while the key is held: the line's edge moves in the laid
                // tree and only the line is drawn again (a level comes up to 30 times a second while the owner speaks, and
                // each one laid out and diffed the whole window, 26.11). A line not laid out yet is laid out with the window.
                let step = step(level);
                if !run.released && step != run.level {
                    run.level = step;
                    let target = run.target.clone();
                    if !self.level_moved(&target, step, cx) { self.rebuild(cx); }
                }
                continue;
            }
            let (session, target) = (run.session.clone(), run.target.clone());
            let (lead, tail) = (if run.lead { " " } else { "" }, if run.tail { " " } else { "" });
            let (said, error) = match event {
                Event::Level(_) => continue,
                Event::Interim(text) => {
                    let shown = if text.is_empty() { LISTENING.to_owned() } else { format!("{lead}{text}") };
                    if let Some(field) = self.voice_field(&session, &target) { field.editor.set_preedit(&shown, None); }
                    self.rebuild(cx);
                    continue;
                }
                Event::Done(text) => (text, None),
                Event::Failed { message, salvaged } => (salvaged, Some(message)),
            };
            self.questions.voice.running = None;
            let changed = self.voice_field(&session, &target).is_some_and(|field| match said {
                Some(text) => {
                    field.editor.commit_preedit(&format!("{lead}{text}{tail}"));
                    // The caret stays after the words, before the space that parts them from what follows.
                    if !tail.is_empty() { field.editor.move_caret(Move::Left, false); }
                    true
                }
                None => { field.editor.clear_preedit(); false }
            });
            if changed { self.voice_touch(&session, &target); }
            if let Some(message) = error { self.toast_error(message, cx); }
            self.rebuild(cx);
        }
    }
    /// The level line of the field `target` drawn at `step` without a new layout: the edge between its level and its rest
    /// moves in the laid tree where the layout would put it (the track's width shared out by the steps of each, the level
    /// first, as `Fill` shares it), and only the track is marked — as the scroll bars change in the laid tree between
    /// layouts (`bars_frame`). The next layout composes the same line from `Running::level`. False when the line is not laid
    /// out (the window lays it out).
    fn level_moved(&mut self, target: &Target, step: u8, cx: &mut Cx) -> bool {
        let line = target.field_key().child_text("voice");
        let Some((track, seen)) = self.laid.get(line.child_text("track")).map(|t| (t.inner, t.rect.intersect(t.clip))) else { return false };
        let (Some(&level), Some(&rest)) = (self.laid.index.get(&line.child_text("level")), self.laid.index.get(&line.child_text("rest"))) else { return false };
        let w = track.w.max(0) * i32::from(step) / i32::from(STEPS);
        for (i, x, w) in [(level, track.x, w), (rest, track.x + w, track.w.max(0) - w)] {
            let item = &mut self.laid.items[i];
            item.rect.x = x; item.rect.w = w;
            item.inner.x = x; item.inner.w = w;
        }
        cx.mark(crate::ui::painter::app_rect(seen));
        true
    }
}
