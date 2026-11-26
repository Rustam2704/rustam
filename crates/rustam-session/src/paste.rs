//! Texts for Claude Code's input box.
//!
//! The session owns the screen (its core) and the program (its pty), so it alone decides "the box is on screen, the
//! text goes in", by the rules of `rustam-inputbox` — the rules of the old hub's terminal
//! (`hub/ui/terminal.rs:604-668`). Whoever asks (the window's view, the window's observer connection,
//! `rustam-ctl paste`) only asks and hears the answer; the waiting texts are this owner's and nobody else's.
//! The wait follows the screen: it is checked when the program's output changed the screen, and the one term it
//! keeps is the settle time of the box (`INPUT_SETTLE`), asked of the session's loop as a one-shot timer.

use crate::core::{Action, Core};
use rustam_inputbox as inputbox;
use rustam_proto::{Paste, Pasted};
use std::time::Instant;

/// Why a text was not put in: the program is gone (the waiting ones are told so when it exits).
pub const EXITED: &str = "the program has exited";

/// A text that waits for the box. The original keeps one screen-change subscription per text, so several wait side
/// by side and each goes in on its own.
struct Waiting {
    /// The connection that asked, and its number of the request.
    from: u64,
    id: u64,
    text: String,
    /// When the box has been on screen `INPUT_SETTLE` and the text goes in; `None` while no box was seen.
    due: Option<Instant>,
}

#[derive(Default)]
pub struct Pastes {
    waiting: Vec<Waiting>,
}

/// What a step asks of the caller: the bytes for the program, in order, and the answers (connection, answer).
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Step {
    pub bytes: Vec<u8>,
    pub answers: Vec<(u64, Pasted)>,
}

impl Step {
    /// A text of a connection other than `view` went to the program in this step: the view is told
    /// (`Message::TextPasted`), so it shows the bottom of its terminal as after a paste of its own.
    pub fn tells_view(&self, view: Option<u64>) -> bool {
        view.is_some_and(|view| self.answers.iter().any(|(from, answer)| *from != view && answer.refused.is_none()))
    }
}

fn done(id: u64) -> Pasted {
    Pasted { id, refused: None }
}
fn refused(id: u64, why: &str) -> Pasted {
    Pasted { id, refused: Some(why.to_owned()) }
}

/// A text as a paste for the program in its present mode: framed when it asked for bracketed paste, so nothing in
/// the text can act as a key.
fn paste_bytes(text: &str, core: &Core) -> Vec<u8> {
    let modes = rustam_keys::Modes { bracketed_paste: core.bracketed_paste(), ..rustam_keys::Modes::default() };
    rustam_keys::encode_paste(text, &modes)
}

/// The text as a paste at the caret, and only while Claude Code's input box is on screen; `None` when it is not
/// (a question or a menu is up). (original `paste_into_input`, :621)
/// The screen is read from the core; a read that rebuilt it leaves `Action::Reset` in `actions`.
pub fn into_input(core: &mut Core, text: &str, actions: &mut Vec<Action>) -> Option<Vec<u8>> {
    inputbox::input_ready(&core.screen_rows(actions)).then(|| paste_bytes(text, core))
}

/// `into_input` for text that belongs in front of whatever the owner has typed: Left arrows walk the caret to the
/// start of the draft, the text is pasted there, the same number of Right arrows walk it back. An empty box needs no
/// walk; when the caret's place cannot be told the text is pasted at the caret. (original `paste_before_draft`, :633)
/// The rows carry the core's columns, so a wide character in the draft is walked as the program counts it.
pub fn before_draft(core: &mut Core, text: &str, actions: &mut Vec<Action>) -> Option<Vec<u8>> {
    let rows = core.screen_rows(actions);
    if !inputbox::input_ready(&rows) {
        return None;
    }
    let cols = usize::from(core.size().cols);
    let back = inputbox::input_box_rows(&rows)
        .zip(core.cursor_cell(actions))
        .and_then(|(box_rows, caret)| {
            let start = (box_rows.0, inputbox::parse_box_row(&rows[box_rows.0], true).first_start());
            inputbox::caret_steps(&rows, box_rows, caret, start, cols)
        })
        .map_or(0, |steps| usize::try_from(steps.unsigned_abs()).unwrap_or(usize::MAX));
    let back = if back > inputbox::MAX_ARROWS { 0 } else { back };
    let mut bytes = inputbox::ARROW_LEFT.repeat(back).into_bytes();
    bytes.extend(paste_bytes(text, core));
    bytes.extend(inputbox::ARROW_RIGHT.repeat(back).into_bytes());
    Some(bytes)
}

impl Pastes {
    /// A request of connection `from`. `exited`: the program is gone and takes nothing.
    /// `wait: false` is answered at once; `wait: true` waits for the box (`screen_changed`, `serve`).
    /// Here and below, `actions` next to the core gets what reading it asked of the session (`Action::Reset` after a
    /// rebuild).
    pub fn ask(&mut self, from: u64, paste: Paste, core: &mut Core, actions: &mut Vec<Action>, exited: bool, now: Instant) -> Step {
        let mut step = Step::default();
        if exited {
            step.answers.push((from, refused(paste.id, EXITED)));
            return step;
        }
        if paste.terminal {
            step.bytes = paste_bytes(&paste.text, core);
            step.answers.push((from, done(paste.id)));
            return step;
        }
        if !paste.wait {
            match into_input(core, &paste.text, actions) {
                Some(bytes) => {
                    step.bytes = bytes;
                    step.answers.push((from, done(paste.id)));
                }
                None => step.answers.push((from, refused(paste.id, inputbox::NOT_AT_INPUT))),
            }
            return step;
        }
        self.waiting.push(Waiting { from, id: paste.id, text: paste.text, due: None });
        self.screen_changed(core, actions, now);
        step
    }

    /// The screen changed (or a text was just added): the waiting texts whose box is on screen get their term.
    pub fn screen_changed(&mut self, core: &mut Core, actions: &mut Vec<Action>, now: Instant) {
        if self.waiting.iter().any(|w| w.due.is_none()) && inputbox::input_ready(&core.screen_rows(actions)) {
            for waiting in self.waiting.iter_mut().filter(|w| w.due.is_none()) {
                waiting.due = Some(now + inputbox::INPUT_SETTLE);
            }
        }
    }

    /// The nearest settle time, for the session's one-shot timer.
    pub fn deadline(&self) -> Option<Instant> {
        self.waiting.iter().filter_map(|w| w.due).min()
    }

    /// A settle time has come: box still on screen, the text goes in in front of the draft; otherwise the wait for
    /// the box starts over. The text is never put into anything that is not the box.
    pub fn serve(&mut self, core: &mut Core, actions: &mut Vec<Action>, now: Instant) -> Step {
        let mut step = Step::default();
        for mut waiting in std::mem::take(&mut self.waiting) {
            if waiting.due.is_some_and(|due| due <= now) {
                if let Some(bytes) = before_draft(core, &waiting.text, actions) {
                    step.bytes.extend(bytes);
                    step.answers.push((waiting.from, done(waiting.id)));
                    continue;
                }
                waiting.due = None;
            }
            self.waiting.push(waiting);
        }
        step
    }

    /// Connection `id` is gone: its waiting texts are dropped, nothing is put in and nobody is answered (the old hub's
    /// waiting send lived in the window and went with it). A text already put in is not taken back.
    pub fn asker_gone(&mut self, id: u64) {
        self.waiting.retain(|w| w.from != id);
    }

    /// The program is gone: every waiting text is dropped, its asker told why.
    pub fn program_exited(&mut self) -> Step {
        let answers = std::mem::take(&mut self.waiting).into_iter().map(|w| (w.from, refused(w.id, EXITED))).collect();
        Step { bytes: Vec::new(), answers }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use inputbox::ScreenRow;
    use rustam_proto::Resize;
    use std::time::Duration;

    const BORDER: &str = "────────────────────────────────────────";
    const VIEW: u64 = 1;
    const OBSERVER: u64 = 2;

    fn core() -> Core {
        Core::new(Resize { cols: 40, rows: 6, cell_w: 10, cell_h: 20 }, 100, "cdd6f4".into(), "1e1e2e".into())
    }
    /// The screen of the view's tests (`term/tests.rs::box_screen`): a draft "hello world", the caret after it.
    fn box_screen(core: &mut Core) {
        let text = format!("\x1b[2J\x1b[Houtput\r\nmore output\r\n{BORDER}\r\n\u{276F} hello world\r\n{BORDER}\r\n  bypass permissions on\x1b[4;14H");
        core.feed(text.as_bytes());
    }
    fn shell(core: &mut Core) {
        core.feed(b"\x1b[2J\x1b[Hjust a shell $ ");
    }
    fn ask(text: &str, wait: bool) -> Paste {
        Paste { id: 5, text: text.into(), wait, terminal: false }
    }
    /// A paste for the terminal of a tab the window does not show goes in whatever is on screen (a shell here), framed
    /// when the program asked for bracketed paste, as the shown node's own paste; it never waits.
    #[test]
    fn a_terminal_paste_goes_into_a_shell_as_the_shown_node_would_paste_it() {
        let (mut c, mut a, mut p) = (core(), Vec::new(), Pastes::default());
        shell(&mut c);
        let step = p.ask(VIEW, Paste { id: 4, text: "echo hi\n".into(), wait: false, terminal: true }, &mut c, &mut a, false, Instant::now());
        assert_eq!(step.bytes, paste_bytes("echo hi\n", &c));
        assert_eq!(step.answers, [(VIEW, done(4))]);
        c.feed(b"\x1b[?2004h");
        let step = p.ask(VIEW, Paste { id: 6, text: "x".into(), wait: true, terminal: true }, &mut c, &mut a, false, Instant::now());
        assert_eq!(step.bytes, b"\x1b[200~x\x1b[201~", "framed once the program asked for it, and not kept to wait");
        assert!(p.deadline().is_none());
    }
    fn walk(n: usize, text: &[u8]) -> Vec<u8> {
        let mut bytes = "\x1b[D".repeat(n).into_bytes();
        bytes.extend(text);
        bytes.extend("\x1b[C".repeat(n).into_bytes());
        bytes
    }

    #[test]
    fn the_view_hears_of_a_text_of_another_client_that_went_in() {
        let step = |answers: Vec<(u64, Pasted)>| Step { bytes: Vec::new(), answers };
        assert!(step(vec![(OBSERVER, done(1))]).tells_view(Some(VIEW)), "`rustam-ctl paste` went in");
        assert!(!step(vec![(VIEW, done(1))]).tells_view(Some(VIEW)), "the view's own: its `Pasted` tells it");
        assert!(!step(vec![(OBSERVER, refused(1, EXITED))]).tells_view(Some(VIEW)), "a refusal moved nothing");
        assert!(!step(vec![(OBSERVER, done(1))]).tells_view(None), "no view connected");
        assert!(step(vec![(VIEW, done(1)), (OBSERVER, done(2))]).tells_view(Some(VIEW)));
    }

    #[test]
    fn the_screen_reads_as_the_views_rows() {
        let (mut c, mut a) = (core(), Vec::new());
        box_screen(&mut c);
        let rows = c.screen_rows(&mut a);
        assert_eq!(rows[3].text(), "\u{276F} hello world");
        assert_eq!(rows[2].text(), BORDER);
        assert_eq!(c.cursor_cell(&mut a), Some((3, 13)));
    }

    #[test]
    fn a_wide_character_in_the_draft_is_walked_as_the_core_lays_it_out() {
        let (mut c, mut p, now, mut a) = (core(), Pastes::default(), Instant::now(), Vec::new());
        // The draft "a✅b", the caret before `b`: the core gives ✅ two cells, so `b` stands at column 5.
        let text = format!("\x1b[2J\x1b[Houtput\r\nmore output\r\n{BORDER}\r\n\u{276F} a\u{2705}b\r\n{BORDER}\r\n  bypass permissions on\x1b[4;6H");
        c.feed(text.as_bytes());
        assert_eq!(c.cursor_cell(&mut a), Some((3, 5)));
        // The same screen as bare text is laid out by the original's table, which gives ✅ one cell: one step too many.
        let bare: Vec<String> = c.screen_rows(&mut a).iter().map(|row| row.text().to_owned()).collect();
        let start = (3, inputbox::parse_box_row(&bare[3], true).first_start());
        let table = inputbox::input_box_rows(&bare).and_then(|box_rows| inputbox::caret_steps(&bare, box_rows, (3, 5), start, 40));
        assert_eq!(table.map(i64::unsigned_abs), Some(3));
        p.ask(VIEW, ask("see", true), &mut c, &mut a, false, now);
        assert_eq!(p.serve(&mut c, &mut a, now + inputbox::INPUT_SETTLE).bytes, walk(2, b"see"), "two characters: a, ✅");
        assert!(a.is_empty());
    }

    #[test]
    fn a_read_that_panics_rebuilds_the_core_and_the_session_hears_it_at_once() {
        let (mut c, mut p, now, mut a) = (core(), Pastes::default(), Instant::now(), Vec::new());
        box_screen(&mut c);
        c.panic_on_next_read();
        let step = p.ask(OBSERVER, ask("x", false), &mut c, &mut a, false, now);
        assert_eq!(step.answers, vec![(OBSERVER, refused(5, inputbox::NOT_AT_INPUT))]);
        assert!(matches!(a.as_slice(), [Action::Reset]), "the session tells the views and the program now");
        // The core is the new one at once: a blank screen, the old box gone, no feed needed first.
        assert_eq!(c.screen_rows(&mut a).len(), 6);
        assert_eq!(a.len(), 1);
        box_screen(&mut c);
        assert_eq!(p.ask(OBSERVER, ask("x", false), &mut c, &mut a, false, now).answers, vec![(OBSERVER, done(5))]);
    }

    #[test]
    fn a_waiting_text_goes_in_after_the_settle_time_with_the_views_bytes() {
        let (mut c, mut p, now, mut a) = (core(), Pastes::default(), Instant::now(), Vec::new());
        box_screen(&mut c);
        assert_eq!(p.ask(VIEW, ask("see this", true), &mut c, &mut a, false, now), Step::default(), "nothing before the settle time");
        let due = p.deadline().expect("armed");
        assert_eq!(due, now + inputbox::INPUT_SETTLE);
        assert_eq!(p.serve(&mut c, &mut a,due - Duration::from_millis(1)), Step::default());
        // the view sent `arrows(11, 0)`, the text, eleven Right (term/tests.rs, the same screen)
        let step = p.serve(&mut c, &mut a,due);
        assert_eq!(step.bytes, walk(11, b"see this"));
        assert_eq!(step.answers, vec![(VIEW, done(5))]);
        assert_eq!(p.deadline(), None);
    }

    #[test]
    fn bracketed_paste_frames_the_text() {
        let (mut c, mut p, now, mut a) = (core(), Pastes::default(), Instant::now(), Vec::new());
        c.feed(b"\x1b[?2004h");
        box_screen(&mut c);
        let step = p.ask(OBSERVER, ask("x", false), &mut c, &mut a, false, now);
        assert_eq!(step.bytes, b"\x1b[200~x\x1b[201~".to_vec(), "now: at the caret, no walk");
        p.ask(OBSERVER, ask("y", true), &mut c, &mut a, false, now);
        assert_eq!(p.serve(&mut c, &mut a,now + inputbox::INPUT_SETTLE).bytes, walk(11, b"\x1b[200~y\x1b[201~"));
    }

    #[test]
    fn without_the_box_nothing_goes_until_output_brings_it() {
        let (mut c, mut p, now, mut a) = (core(), Pastes::default(), Instant::now(), Vec::new());
        shell(&mut c);
        assert_eq!(p.ask(OBSERVER, ask("hello", true), &mut c, &mut a, false, now), Step::default());
        assert_eq!(p.deadline(), None, "no box: no term");
        c.feed(b"more shell");
        p.screen_changed(&mut c, &mut a,now);
        assert_eq!(p.deadline(), None);
        assert_eq!(p.serve(&mut c, &mut a,now + Duration::from_secs(60)), Step::default());
        box_screen(&mut c);
        let later = now + Duration::from_secs(1);
        p.screen_changed(&mut c, &mut a,later);
        let due = p.deadline().expect("the box came: the settle time starts");
        assert_eq!(due, later + inputbox::INPUT_SETTLE);
        let step = p.serve(&mut c, &mut a,due);
        assert_eq!(step.bytes, walk(11, b"hello"));
        assert_eq!(step.answers, vec![(OBSERVER, done(5))]);
    }

    #[test]
    fn a_box_gone_at_the_settle_time_starts_the_wait_over() {
        let (mut c, mut p, now, mut a) = (core(), Pastes::default(), Instant::now(), Vec::new());
        box_screen(&mut c);
        p.ask(VIEW, ask("later", true), &mut c, &mut a, false, now);
        let due = p.deadline().expect("armed");
        shell(&mut c);
        p.screen_changed(&mut c, &mut a,now);
        assert_eq!(p.serve(&mut c, &mut a,due), Step::default(), "never typed into anything but the box");
        assert_eq!(p.deadline(), None, "waiting for the screen, not for a timer");
        box_screen(&mut c);
        p.screen_changed(&mut c, &mut a,due);
        assert_eq!(p.serve(&mut c, &mut a,due + inputbox::INPUT_SETTLE).answers, vec![(VIEW, done(5))]);
    }

    #[test]
    fn a_question_on_screen_refuses_a_text_asked_for_now() {
        let (mut c, mut p, now, mut a) = (core(), Pastes::default(), Instant::now(), Vec::new());
        let question = format!("\x1b[2J\x1b[H{BORDER}\r\n Pick a color\r\n\u{276F} 1. Red\r\n  2. Blue\r\n{BORDER}");
        c.feed(question.as_bytes());
        let step = p.ask(OBSERVER, ask("x", false), &mut c, &mut a, false, now);
        assert!(step.bytes.is_empty());
        assert_eq!(step.answers, vec![(OBSERVER, refused(5, inputbox::NOT_AT_INPUT))]);
        // and a waiting text does not arm on it
        p.ask(OBSERVER, ask("x", true), &mut c, &mut a, false, now);
        assert_eq!(p.deadline(), None);
    }

    #[test]
    fn the_programs_end_refuses_every_waiting_text_and_every_new_one() {
        let (mut c, mut p, now, mut a) = (core(), Pastes::default(), Instant::now(), Vec::new());
        shell(&mut c);
        p.ask(VIEW, Paste { id: 1, text: "a".into(), wait: true, terminal: false }, &mut c, &mut a, false, now);
        p.ask(OBSERVER, Paste { id: 2, text: "b".into(), wait: true, terminal: false }, &mut c, &mut a, false, now);
        let step = p.program_exited();
        assert!(step.bytes.is_empty());
        assert_eq!(step.answers, vec![(VIEW, refused(1, EXITED)), (OBSERVER, refused(2, EXITED))]);
        box_screen(&mut c);
        p.screen_changed(&mut c, &mut a,now);
        assert_eq!(p.deadline(), None, "nothing is left to wait");
        assert_eq!(p.ask(OBSERVER, ask("c", false), &mut c, &mut a, true, now).answers, vec![(OBSERVER, refused(5, EXITED))]);
    }

    #[test]
    fn a_waiting_text_goes_with_its_asker_and_the_others_stay() {
        let (mut c, mut p, now, mut a) = (core(), Pastes::default(), Instant::now(), Vec::new());
        shell(&mut c);
        p.ask(VIEW, Paste { id: 1, text: "gone".into(), wait: true, terminal: false }, &mut c, &mut a, false, now);
        p.ask(OBSERVER, Paste { id: 2, text: "stays".into(), wait: true, terminal: false }, &mut c, &mut a, false, now);
        p.asker_gone(VIEW);
        box_screen(&mut c);
        p.screen_changed(&mut c, &mut a, now);
        let step = p.serve(&mut c, &mut a, now + inputbox::INPUT_SETTLE);
        assert_eq!(step.bytes, walk(11, b"stays"), "only the other asker's text goes in");
        assert_eq!(step.answers, vec![(OBSERVER, done(2))]);
        // The last asker leaves while its text waits for the settle time: no text, no term.
        p.ask(VIEW, Paste { id: 3, text: "late".into(), wait: true, terminal: false }, &mut c, &mut a, false, now);
        assert!(p.deadline().is_some());
        p.asker_gone(VIEW);
        assert_eq!(p.deadline(), None);
        assert_eq!(p.serve(&mut c, &mut a, now + Duration::from_secs(60)), Step::default());
    }

    #[test]
    fn several_waiting_texts_each_go_in_once_to_their_askers() {
        let (mut c, mut p, now, mut a) = (core(), Pastes::default(), Instant::now(), Vec::new());
        box_screen(&mut c);
        p.ask(VIEW, Paste { id: 1, text: "one".into(), wait: true, terminal: false }, &mut c, &mut a, false, now);
        p.ask(OBSERVER, Paste { id: 9, text: "two".into(), wait: true, terminal: false }, &mut c, &mut a, false, now);
        let step = p.serve(&mut c, &mut a,now + inputbox::INPUT_SETTLE);
        let mut expected = walk(11, b"one");
        expected.extend(walk(11, b"two"));
        assert_eq!(step.bytes, expected);
        assert_eq!(step.answers, vec![(VIEW, done(1)), (OBSERVER, done(9))]);
        assert_eq!(p.serve(&mut c, &mut a,now + Duration::from_secs(9)), Step::default());
    }
}
