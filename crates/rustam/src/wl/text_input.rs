//! `zwp_text_input_v3` for the terminal: the window tells the compositor where the text cursor is, and the input
//! method (fcitx, ibus) sends back what is being composed (`preedit_string`, drawn at the cursor) and what is
//! finished (`commit_string`, typed into the program). Carried over from the panel's `wayland/text_input.rs` (the
//! binding, `enable` / `commit`, the events applied at `done`), reworked for a terminal: the content gives the cursor
//! cell, the preview is passed on (the panel did not draw it), the content type is `Terminal`, and a key or a PIN is
//! not hidden.
//!
//! One owner of the state: [`TextInput::sync`] is the only place that sends `enable` / `disable` /
//! `set_cursor_rectangle`, from three facts: the compositor says one of our surfaces holds the text focus (`enter` /
//! `leave`), what the content asked for last (`Cx::ime`), and what the compositor was told last. Nothing is polled.
//! Surrounding text is never sent: a terminal has no text model to offer, so the input method gets no context and
//! sends no `delete_surrounding_text` worth applying (it is ignored).

use smithay_client_toolkit::dispatch2::Dispatch2;
use wayland_client::globals::GlobalList;
use wayland_client::protocol::wl_seat::WlSeat;
use wayland_client::{Connection, QueueHandle};
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_manager_v3::ZwpTextInputManagerV3;
use wayland_protocols::wp::text_input::zv3::client::zwp_text_input_v3::{self, ContentHint, ContentPurpose, ZwpTextInputV3};

use super::input::InputEvent;
use super::window::Win;
use crate::app::Rect;

/// What the compositor is to be told next.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Nothing,
    /// `enable`, the content type, the cursor rectangle, `commit`.
    Enable(Rect),
    /// The input method stays on; only the cursor moved: the rectangle and `commit`.
    Move(Rect),
    Disable,
}

/// The one rule of when the input method is on: the text focus is ours AND the content asked for it. `sent` is the
/// cursor rectangle the compositor holds while the input method is enabled, `None` while it is not.
pub fn plan(focused: bool, wanted: Option<Rect>, sent: Option<Rect>) -> Step {
    match (if focused { wanted } else { None }, sent) {
        (None, None) => Step::Nothing,
        (Some(now), None) => Step::Enable(now),
        (Some(now), Some(then)) if now == then => Step::Nothing,
        (Some(now), Some(_)) => Step::Move(now),
        (None, Some(_)) => Step::Disable,
    }
}

/// One change for the content, in the order the protocol applies them at `done`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    Commit(String),
    Preedit { text: String, cursor: Option<(usize, usize)> },
}

impl Change {
    pub fn into_event(self) -> InputEvent {
        match self {
            Self::Commit(text) => InputEvent::Commit(text),
            Self::Preedit { text, cursor } => InputEvent::Preedit { text, cursor },
        }
    }
}

type Preview = (String, Option<(usize, usize)>);

/// What arrived since the last `done`. The events only fill it; `done` applies it.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Pending {
    preedit: Option<Preview>,
    commit: Option<String>,
}

fn range(begin: i32, end: i32) -> Option<(usize, usize)> {
    (begin >= 0 && end >= 0).then_some((begin as usize, end as usize))
}

impl Pending {
    pub fn preedit(&mut self, text: Option<String>, begin: i32, end: i32) {
        self.preedit = Some((text.unwrap_or_default(), range(begin, end)));
    }
    pub fn commit(&mut self, text: Option<String>) {
        self.commit = text;
    }
    /// `done`: "1. Replace existing preedit string with the cursor. 3. Insert commit string with the cursor at its end.
    /// 5. Insert new preedit text in the cursor position." A batch without a preedit string has no preedit. `shown` is
    /// the preview the content holds now; a preview that did not change is not sent again. Empties the batch.
    pub fn apply(&mut self, shown: &mut Preview) -> Vec<Change> {
        let mut out = Vec::new();
        if let Some(text) = self.commit.take()
            && !text.is_empty()
        {
            out.push(Change::Commit(text));
        }
        let now = self.preedit.take().unwrap_or_default();
        if now != *shown {
            out.push(Change::Preedit { text: now.0.clone(), cursor: now.1 });
            *shown = now;
        }
        out
    }
}

/// The seat's text input object and what the compositor was told.
#[derive(Default)]
pub struct TextInput {
    manager: Option<ZwpTextInputManagerV3>,
    object: Option<ZwpTextInputV3>,
    /// one of our surfaces holds the text focus (it follows the keyboard focus)
    focused: bool,
    /// what the content asked for last
    wanted: Option<Rect>,
    /// the cursor rectangle the compositor holds while the input method is enabled
    sent: Option<Rect>,
    pending: Pending,
    /// the preview the content holds
    shown: Preview,
}

impl TextInput {
    pub fn bind(globals: &GlobalList, qh: &QueueHandle<Win>) -> Self {
        Self { manager: globals.bind::<ZwpTextInputManagerV3, _, _>(qh, 1..=1, TextInputData).ok(), ..Self::default() }
    }

    /// The keyboard of the seat appeared: it gets the text input object (no manager: none, nothing is ever sent).
    pub fn attach(&mut self, seat: &WlSeat, qh: &QueueHandle<Win>, out: &mut Vec<InputEvent>) {
        self.detach(out);
        self.object = self.manager.as_ref().map(|m| m.get_text_input(seat, qh, TextInputData));
    }

    /// The keyboard went: the object goes with it, and every fact that hung on it, the preview too.
    pub fn detach(&mut self, out: &mut Vec<InputEvent>) {
        if let Some(o) = self.object.take() {
            o.destroy();
        }
        self.lost(out);
    }

    /// The compositor will ignore this object until the next `enter`: what it was told is gone, and with it the
    /// preview (the input method drops its own composing when it loses the focus).
    fn lost(&mut self, out: &mut Vec<InputEvent>) {
        self.focused = false;
        self.sent = None;
        self.pending = Pending::default();
        if self.shown != Preview::default() {
            self.shown = Preview::default();
            out.push(InputEvent::Preedit { text: String::new(), cursor: None });
        }
    }

    /// What the content asked for (`Cx::ime`).
    pub fn want(&mut self, area: Option<Rect>) {
        self.wanted = area;
    }

    /// The single writer of what the compositor is told.
    pub fn sync(&mut self, out: &mut Vec<InputEvent>) {
        let step = plan(self.focused, self.wanted, self.sent);
        let Some(o) = &self.object else { return };
        let rect = |r: Rect| (r.x0, r.y0, r.width(), r.height());
        match step {
            Step::Nothing => return,
            Step::Enable(r) => {
                o.enable();
                o.set_content_type(ContentHint::None, ContentPurpose::Terminal);
                let (x, y, w, h) = rect(r);
                o.set_cursor_rectangle(x, y, w, h);
                self.sent = Some(r);
            }
            Step::Move(r) => {
                let (x, y, w, h) = rect(r);
                o.set_cursor_rectangle(x, y, w, h);
                self.sent = Some(r);
            }
            Step::Disable => {
                o.disable();
                self.sent = None;
                self.pending = Pending::default();
                if self.shown != Preview::default() {
                    self.shown = Preview::default();
                    out.push(InputEvent::Preedit { text: String::new(), cursor: None });
                }
            }
        }
        o.commit();
    }
}

/// User data of the manager and of the text input object.
pub struct TextInputData;

impl Dispatch2<ZwpTextInputManagerV3, Win> for TextInputData {
    fn event(&self, _: &mut Win, _: &ZwpTextInputManagerV3, _: <ZwpTextInputManagerV3 as wayland_client::Proxy>::Event, _: &Connection, _: &QueueHandle<Win>) {}
}

impl Dispatch2<ZwpTextInputV3, Win> for TextInputData {
    fn event(&self, win: &mut Win, _: &ZwpTextInputV3, event: zwp_text_input_v3::Event, _: &Connection, _: &QueueHandle<Win>) {
        let mut out = Vec::new();
        {
            let t = &mut win.text_input;
            match event {
                zwp_text_input_v3::Event::Enter { .. } => {
                    t.focused = true;
                    t.sync(&mut out);
                }
                // "After leave event, compositor must ignore requests from any text input instances until next enter
                // event": nothing is sent, the enabled state is simply gone.
                zwp_text_input_v3::Event::Leave { .. } => t.lost(&mut out),
                zwp_text_input_v3::Event::PreeditString { text, cursor_begin, cursor_end } => t.pending.preedit(text, cursor_begin, cursor_end),
                zwp_text_input_v3::Event::CommitString { text } => t.pending.commit(text),
                zwp_text_input_v3::Event::Done { .. } => {
                    // a text that arrives while the input method is off has nowhere to go
                    if t.sent.is_some() {
                        let TextInput { pending, shown, .. } = t;
                        out.extend(pending.apply(shown).into_iter().map(Change::into_event));
                    } else {
                        t.pending = Pending::default();
                    }
                }
                // DeleteSurroundingText: no surrounding text is ever sent, so there is nothing to delete
                _ => {}
            }
        }
        win.push_events(out);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: Rect = Rect { x0: 10, y0: 20, x1: 18, y1: 40 };
    const B: Rect = Rect { x0: 18, y0: 20, x1: 26, y1: 40 };

    #[test]
    fn the_input_method_is_on_only_with_the_focus_and_a_request() {
        // focus x answer of the content x what was told before
        assert_eq!(plan(true, Some(A), None), Step::Enable(A));
        assert_eq!(plan(true, None, None), Step::Nothing, "focus but the content does not ask");
        assert_eq!(plan(false, Some(A), None), Step::Nothing, "asked but another window has the keyboard");
        assert_eq!(plan(false, None, None), Step::Nothing);
        assert_eq!(plan(true, Some(A), Some(A)), Step::Nothing, "the same answer changes nothing");
        assert_eq!(plan(true, Some(B), Some(A)), Step::Move(B), "the cursor moved: the rectangle only");
        assert_eq!(plan(true, None, Some(A)), Step::Disable, "the content withdrew the request");
        assert_eq!(plan(false, Some(A), Some(A)), Step::Disable, "the focus went while enabled");
        assert_eq!(plan(false, None, Some(A)), Step::Disable);
    }

    fn preedit(text: &str, cursor: Option<(usize, usize)>) -> Change {
        Change::Preedit { text: text.into(), cursor }
    }

    #[test]
    fn done_applies_the_commit_before_the_new_preedit_and_empties_the_batch() {
        let mut p = Pending::default();
        let mut shown = Preview::default();
        p.preedit(Some("ни".into()), 0, 2);
        p.commit(Some("привет".into()));
        assert_eq!(p.apply(&mut shown), vec![Change::Commit("привет".into()), preedit("ни", Some((0, 2)))]);
        assert_eq!(shown.0, "ни");
        assert_eq!(p.apply(&mut shown), vec![preedit("", None)], "a done without a preedit string clears the preview");
        assert_eq!(p.apply(&mut shown), vec![], "and a second one changes nothing");
    }

    #[test]
    fn an_unchanged_preedit_and_an_empty_commit_are_no_change() {
        let mut p = Pending::default();
        let mut shown = Preview::default();
        p.commit(Some(String::new()));
        assert_eq!(p.apply(&mut shown), vec![]);
        p.preedit(Some("a".into()), -1, -1);
        assert_eq!(p.apply(&mut shown), vec![preedit("a", None)], "a negative cursor is none");
        p.preedit(Some("a".into()), -1, -1);
        assert_eq!(p.apply(&mut shown), vec![], "the same preview is not sent again");
    }

    #[test]
    fn a_later_event_of_the_same_batch_replaces_the_earlier_one() {
        let mut p = Pending::default();
        let mut shown = Preview::default();
        p.commit(Some("a".into()));
        p.commit(Some("b".into()));
        assert_eq!(p.apply(&mut shown), vec![Change::Commit("b".into())]);
    }

    #[test]
    fn losing_the_focus_drops_the_preview_and_what_was_told() {
        let mut t = TextInput { focused: true, sent: Some(A), wanted: Some(A), ..TextInput::default() };
        t.shown = ("ни".into(), None);
        let mut out = Vec::new();
        t.lost(&mut out);
        assert!(matches!(out.as_slice(), [InputEvent::Preedit { text, cursor: None }] if text.is_empty()));
        assert!(!t.focused && t.sent.is_none());
        out.clear();
        t.lost(&mut out);
        assert!(out.is_empty(), "nothing more to drop");
        t.sync(&mut out);
        assert!(t.sent.is_none(), "without an object nothing is claimed told");
    }
}
