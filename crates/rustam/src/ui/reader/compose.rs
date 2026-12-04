//! The composer (`Composer`): the message being written, its keys, its pointer (`ViewPointer`), the fit of its box and the
//! thumbnails' anchors in its text, and its node.
use super::*;
use crate::i18n::tr;

/// What has the keyboard in the reader: one field at a time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Focus { #[default] Text, Search, Compose }

/// What a key did for the search field: nothing, an edit (the search follows it), or a step to the next (1) or previous (-1) hit.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FindKey { Ignored, Edited, Step(i32) }

/// What a key did in the composer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Compose { Ignored, Edited, Send }

/// The message being written: its text and undo (the editor), where the field's text is scrolled to, and whether the message
/// is on its way (sent, and the session it starts has not come up yet).
pub(super) struct Composer {
    pub(super) editor: Editor,
    pub(super) sending: bool,
    /// The scroll of the field's text, device pixels.
    pub(super) top: i32,
    /// The editor's revision and caret when the scroll last followed the caret.
    seen: (u64, Pos),
    /// The height of the box, logical points (from the last `fit`).
    pub(super) box_h: f32,
    /// The font zoom of the window, as the host told it before the last `fit`.
    pub(super) zoom: f32,
    /// The width of Send, logical points with the zoom in: `SEND_W` at least, otherwise its label's (from the last `fit`).
    send_w: f32,
    /// The caret's line inside the visible text, device pixels from its top, and the height of a line.
    caret_y: i32,
    line_h: i32,
    /// The thumbnails the text has had since the field was last emptied (their anchors, `@path`s and sizes), and their pixels by
    /// id. They are kept while their anchors are deleted: an undo puts an anchor back, and its thumbnail with it.
    pub(super) thumbs: Vec<Thumb>,
    pub(super) pictures: Thumbs,
    /// The left button held on the field (its caret and selection are the editor's).
    pub(super) pointer: ViewPointer,
}
impl Composer {
    pub(super) fn new() -> Self {
        Self { editor: Editor::new(), sending: false, top: 0, seen: (u64::MAX, Pos::START), box_h: FIELD_MIN, zoom: 1.0, send_w: SEND_W, caret_y: 0, line_h: 0, thumbs: Vec::new(), pictures: Thumbs::new(), pointer: ViewPointer::default() }
    }
    /// The place of the editor's joined text under the point (`x`, `y`), device pixels inside the field's text laid out
    /// `width` wide, as the painter lays it out (the thumbnails in it); with the lines on screen, as bytes of the same text.
    fn spot(&self, (x, y): (i32, i32), width: i32, scale: u32, measure: impl Fn(&str, &TextStyle) -> crate::app::Size + Copy) -> (usize, Rows) {
        let spec = Self::wrapped(self.spans(TEXT_SIZE * self.zoom, rustam_style::Role::Text.color()));
        let lines = text::layout(&spec, Some(width), scale.max(1), measure);
        let drawn: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
        let hidden = |c: char| self.anchor_of(c).is_some();
        let to_editor = |at: usize| editor_byte(&self.editor, hidden, at);
        let rows = display_rows(&drawn, &lines).into_iter().map(|(a, b)| (to_editor(a), to_editor(b))).collect();
        (to_editor(spot_in(&drawn, &lines, measure, (x, y))), rows)
    }
    /// A press of the left button at the point `at` (device pixels inside the field's text, see `spot`; `logical`: the same in
    /// logical points of the window, to count the clicks): the text view's press (`ViewPointer::press`).
    pub(super) fn press(&mut self, at: (i32, i32), width: i32, scale: u32, (logical, now, press): ((f64, f64), Instant, impl Into<super::Press>), measure: impl Fn(&str, &TextStyle) -> crate::app::Size + Copy) {
        let (byte, rows) = self.spot(at, width, scale, measure);
        self.pointer.press(&mut self.editor, (byte, &rows), logical, now, press);
    }
    /// The pointer moved with the button held since a press in the field: the selection runs on to the unit under the pointer
    /// (`ViewPointer::drag`). True when the caret or the selection moved.
    pub(super) fn drag(&mut self, at: (i32, i32), width: i32, scale: u32, measure: impl Fn(&str, &TextStyle) -> crate::app::Size + Copy) -> bool {
        if !self.pointer.held() { return false; }
        let (byte, rows) = self.spot(at, width, scale, measure);
        self.pointer.drag(&mut self.editor, (byte, &rows))
    }
    /// The button went up: the text the press selected (without the anchors), for the primary selection.
    pub(super) fn release(&mut self) -> Option<String> {
        if !self.pointer.release() { return None; }
        self.editor.selected_text().map(|t| self.without_anchors(&t)).filter(|t| !t.is_empty())
    }
    /// The thumbnail whose anchor `c` is.
    fn anchor_of(&self, c: char) -> Option<&Thumb> { self.thumbs.iter().find(|t| t.anchor == c) }
    /// The anchor for the next thumbnail: one character of its own, none when the field has had all there are.
    fn free_anchor(&self) -> Option<char> {
        u32::try_from(self.thumbs.len()).ok().filter(|n| *n < ANCHORS).and_then(|n| char::from_u32(ANCHOR0 + n))
    }
    /// `s` without the thumbnails' anchors: what is sent and copied (the old hub's `buffer.text()` leaves the child anchors out).
    pub(super) fn without_anchors(&self, s: &str) -> String {
        if self.thumbs.is_empty() { return s.to_owned(); }
        s.chars().filter(|c| self.anchor_of(*c).is_none()).collect()
    }
    /// The field's text as the owner reads it: the editor's, without the anchors.
    pub(super) fn text(&self) -> String { self.without_anchors(&self.editor.text()) }
    /// The anchors whose thumbnail shows now: its pixels are made and its `@path` follows it unchanged (the old hub's
    /// `sync_thumbs`, which hid the picture of an anchor whose path was edited).
    pub(super) fn shown(&self) -> Vec<char> {
        let text = self.editor.text();
        text.char_indices().filter(|(i, c)| self.anchor_of(*c).is_some_and(|t| {
            t.size.is_some() && self.pictures.contains_key(&t.id) && text[i + c.len_utf8()..].starts_with(&t.text)
        })).map(|(_, c)| c).collect()
    }
    /// The spans with every anchor in them replaced: by its thumbnail when it shows, by nothing when it does not; the caret
    /// goes with them (to the start of what follows its place: a picture whose anchor follows it, or the text).
    pub(super) fn with_thumbs(&self, spans: Vec<Span>, caret: Option<Caret>) -> (Vec<Span>, Option<Caret>) {
        if self.thumbs.is_empty() { return (spans, caret); }
        let shown = self.shown();
        let mut out = Vec::new();
        let mut moved = None;
        let n = spans.len();
        // Where each span's pieces start among the spans given out (the selected spans keep theirs, `Caret::selection`).
        let mut starts = Vec::with_capacity(n + 1);
        for (k, span) in spans.into_iter().enumerate() {
            starts.push(out.len());
            let mut run = String::new();
            let mut b = 0;
            for c in span.text.chars() {
                let anchor = self.anchor_of(c);
                let here = caret.is_some_and(|x| x.span == k && x.at == b);
                if (anchor.is_some() || here) && !run.is_empty() { out.push(Span { text: std::mem::take(&mut run), ..span.clone() }); }
                if here { moved = caret.map(|x| Caret { span: out.len(), at: 0, ..x }); }
                b += c.len_utf8();
                let Some(t) = anchor else { run.push(c); continue };
                if let Some((w, h)) = t.size.filter(|_| shown.contains(&c)) {
                    // The thumbnail grows and shrinks with the text (the window's font zoom), keeping its place in the line.
                    out.push(image_span(&span, ImageRef { source: ImageSource::Raster(t.id), width: w as f32 * self.zoom, height: h as f32 * self.zoom }));
                }
            }
            if !run.is_empty() { out.push(Span { text: run, ..span }); }
            // At the span's end (or in an empty span): after what it gave.
            if moved.is_none() && caret.is_some_and(|x| x.span == k) { moved = caret.map(|x| Caret { span: out.len(), at: 0, ..x }); }
        }
        if caret.is_some_and(|x| x.span >= n) { moved = caret.map(|x| Caret { span: out.len(), at: 0, ..x }); }
        starts.push(out.len());
        let at = |k: usize| starts[k.min(n)];
        if let Some(c) = moved.as_mut() { c.selection = c.selection.map(|(from, to, ground)| (at(from), at(to), ground)); }
        (out, moved)
    }
    /// Puts the pieces at the caret (replacing the selection), each as `text ` with a blank in front when the caret follows a
    /// non-blank; a picture's piece gets its thumbnail's anchor in front of its text (the old hub's `insert_pieces` and its
    /// `create_child_anchor`). Returns the thumbnails still to be made from files, as (id, file).
    pub(super) fn insert_pieces(&mut self, pieces: Vec<Piece>, next: &mut u64) -> Vec<(u64, PathBuf)> {
        let lines = self.editor.lines();
        let at = text_offset(lines, self.editor.selection().map_or(self.editor.caret(), |(s, _)| s));
        let full = self.editor.text();
        let mut s = String::new();
        if full.get(..at).and_then(|head| head.chars().next_back()).is_some_and(|c| !c.is_whitespace() && self.anchor_of(c).is_none()) { s.push(' '); }
        let mut jobs = Vec::new();
        for piece in pieces {
            if let Some(source) = piece.thumb && let Some(anchor) = self.free_anchor() {
                let id = *next;
                *next += 1;
                let mut thumb = Thumb { id, anchor, text: piece.text.clone(), size: None };
                match source {
                    Source::Made(t) => { thumb.size = Some(t.size); self.pictures.insert(id, t.pixmap); }
                    Source::File(path) => jobs.push((id, path)),
                }
                self.thumbs.push(thumb);
                s.push(anchor);
            }
            s.push_str(&piece.text);
            s.push(' ');
        }
        self.editor.insert(&s);
        jobs
    }
    /// The field's text as spans (selection, caret) with the thumbnails in it.
    fn spans(&self, size: f32, caret: Color) -> (Vec<Span>, Option<Caret>) { let (spans, at) = edit_spans_with(&self.editor, size, caret); self.with_thumbs(spans, Some(at)) }
    fn wrapped((spans, caret): (Vec<Span>, Option<Caret>)) -> TextSpec { TextSpec { spans, wrap: true, ellipsis: false, selectable: false, caret } }
    pub(super) fn plain(text: String, size: f32) -> Vec<Span> { vec![Span { text, color: rustam_style::Role::Text.color(), size, weight: 400, italic: false, image: None, family: None }] }
    /// Send's width: its label (in the window's language) with the button's padding on either side, `SEND_W` at least.
    fn measure_send(&self, m: &dyn Measure, scale: u32) -> f32 {
        let k = |v: f32| v * self.zoom;
        let mut button = text_button(compose_send_key(), &tr("Send"));
        let Some(label) = button.children.iter_mut().find_map(|c| match &mut c.kind { Kind::Leaf(Leaf::Text(spec)) => Some(spec), _ => None }) else { return k(SEND_W) };
        for s in &mut label.spans { s.size *= self.zoom; }
        k(SEND_W).max((logical(m.text(label, None, scale).w, scale) + 2.0 * k(super::super::widgets::LABEL_PAD_X)).ceil())
    }
    /// Measure the field for this window: the height of the box, the scroll that keeps the caret in view and the caret's line.
    /// Returns the height of the whole composer, device pixels.
    pub(super) fn fit(&mut self, state: &mut ViewState, m: &dyn Measure) -> i32 {
        let scale = state.scale120.max(1);
        let k = |v: f32| v * self.zoom;
        self.send_w = self.measure_send(m, scale);
        let width = (state.work_width_px() - px(2.0 * PAD + self.send_w + k(COMPOSE_GAP) + k(2.0 * FIELD_PAD_X), scale)).max(1);
        let size = TEXT_SIZE * self.zoom;
        let total = m.text(&Self::wrapped(self.spans(size, CLEAR)), Some(width), scale).h;
        self.box_h = (logical(total, scale) + k(2.0 * FIELD_PAD_Y)).clamp(k(FIELD_MIN), k(FIELD_MAX));
        let visible = (px(self.box_h, scale) - px(k(2.0 * FIELD_PAD_Y), scale)).max(1);
        let lines = self.editor.lines();
        let full = lines.join("\n");
        let at = text_offset(lines, self.editor.caret()).min(full.len());
        let mut head = full[..at].to_string();
        if let Some((preview, _)) = self.editor.preedit() { head.push_str(preview); }
        let (head, _) = self.with_thumbs(Self::plain(head, size), None);
        let caret = Caret { span: head.len(), at: 0, color: CLEAR, size, scroll: None, selection: None };
        let caret_bottom = m.text(&Self::wrapped((head, Some(caret))), Some(width), scale).h;
        self.line_h = m.text(&Self::wrapped((Self::plain("Mg".into(), size), None)), Some(width), scale).h.max(1);
        let mark = (self.editor.revision(), self.editor.caret());
        if mark != self.seen {
            self.seen = mark;
            if caret_bottom - self.line_h < self.top { self.top = caret_bottom - self.line_h; }
            if caret_bottom > self.top + visible { self.top = caret_bottom - visible; }
        }
        self.top = self.top.clamp(0, (total - visible).max(0));
        self.caret_y = caret_bottom - self.line_h - self.top;
        state.tree.scroll.insert(compose_scroll_key(), Offset { x: 0, y: self.top });
        px(self.box_h + k(2.0 * COMPOSE_PAD), scale)
    }
    /// The text of the field when it may be sent: not blank.
    pub(super) fn sendable(&self) -> Option<String> { Some(self.text().trim().to_owned()).filter(|t| !t.is_empty()) }
    pub(super) fn clear(&mut self) {
        self.editor.set_text(""); self.sending = false; self.top = 0;
        self.thumbs.clear(); self.pictures.clear();
    }
    /// One key press. Esc is the reader's (it gives the keyboard back to the text).
    pub(super) fn key(&mut self, keysym: u32, unshifted: u32, mods: Modifiers, typed: Option<&str>, cx: &mut Cx) -> Compose {
        let (ctrl, shift) = (mods.ctrl, mods.shift);
        let e = &mut self.editor;
        match keysym {
            0xff0d | 0xff8d => if shift { e.newline() } else { return Compose::Send },
            0xff08 => if ctrl { e.delete_word_left() } else { e.backspace() },
            0xffff => if ctrl { e.delete_word_right() } else { e.delete() },
            0xff51 => e.move_caret(if ctrl { Move::WordLeft } else { Move::Left }, shift),
            0xff53 => e.move_caret(if ctrl { Move::WordRight } else { Move::Right }, shift),
            0xff52 => e.move_caret(Move::Up, shift),
            0xff54 => e.move_caret(Move::Down, shift),
            0xff50 => e.move_caret(if ctrl { Move::TextStart } else { Move::LineStart }, shift),
            0xff57 => e.move_caret(if ctrl { Move::TextEnd } else { Move::LineEnd }, shift),
            // The composer takes a bare picture from the board too (the terminal does not read it: Claude Code does).
            0xff63 if shift => cx.paste_picture(Board::Clipboard),
            _ if ctrl && unshifted == 0x61 => e.select_all(),
            _ if ctrl && unshifted == 0x7a => { if shift { e.redo(); } else { e.undo(); } }
            _ if ctrl && unshifted == 0x79 => { e.redo(); }
            _ if ctrl && unshifted == 0x76 => cx.paste_picture(Board::Clipboard),
            _ if ctrl && unshifted == 0x63 => { if let Some(text) = e.selected_text() { cx.copy(Board::Clipboard, self.without_anchors(&text)); } }
            _ if ctrl && unshifted == 0x78 => { if let Some(text) = e.cut() { cx.copy(Board::Clipboard, self.without_anchors(&text)); } }
            _ if ctrl || mods.alt || mods.logo => return Compose::Ignored,
            _ => {
                let typed: String = typed.unwrap_or("").chars().filter(|c| !c.is_control()).collect();
                if typed.is_empty() { return Compose::Ignored; }
                e.insert(&typed);
            }
        }
        Compose::Edited
    }
}
/// The composer: the box of the message (its placeholder, or its text with the caret and the selection in a scroll of its
/// own) and the "Send" button, which stands at the bottom right and is dimmed while a session of ours is awaited.
pub(super) fn composer(c: &Composer, focused: bool, waiting: bool, running: bool) -> Node {
    // One rule for the whole composer: every size in it is its constant times the window's font zoom, the text's own factor.
    let k = |v: f32| v * c.zoom;
    let mut row = Node::new(Key::from_text("reader-composer"), Kind::Row);
    row.size.w = fill(); row.size.h = fixed(c.box_h + k(2.0 * COMPOSE_PAD));
    row.flex = Flex { gap: k(COMPOSE_GAP), align: Align::End, ..Flex::default() };
    row.style.padding = Edges { left: PAD, top: k(COMPOSE_PAD), right: PAD, bottom: k(COMPOSE_PAD) };
    let mut field = Node::new(compose_field_key(), Kind::Stack);
    field.size.w = fill(); field.size.h = fixed(c.box_h);
    field.style.radius = 6.0;
    field.style.padding = Edges { left: k(FIELD_PAD_X), top: k(FIELD_PAD_Y), right: k(FIELD_PAD_X), bottom: k(FIELD_PAD_Y) };
    field.style.fill = Some(Fills { normal: rustam_style::Role::Panel.color(), hover: None, pressed: None, disabled: None, selected: None });
    field.style.stroke = Some(Stroke { color: if focused { rustam_style::Role::Accent.color() } else { rustam_style::Role::Edge.color() }, width: if focused { 2.0 } else { 1.0 } });
    field.behave = Behave { click: true, cursor: Cursor::Text, ..Behave::default() };
    let size = TEXT_SIZE * c.zoom;
    if c.editor.is_empty() && c.editor.preedit().is_none() { field.children.push(text_node(Key::from_text("reader-compose-hint"), tr(if running { HINT_RUNNING } else { HINT }), rustam_style::Role::TextMuted.color(), size, true)); }
    let mut body = Node::new(compose_text_key(), Kind::Leaf(Leaf::Text(Composer::wrapped(c.spans(size, if focused { rustam_style::Role::Accent.color() } else { CLEAR })))));
    body.size.w = fill();
    let mut content = Node::new(Key::from_text("reader-compose-content"), Kind::Col);
    content.size.w = fill();
    content.children.push(body);
    let mut scroll = Node::new(compose_scroll_key(), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: false }));
    scroll.size.w = fill(); scroll.size.h = fill();
    scroll.children.push(content);
    field.children.push(scroll);
    row.children.push(field);
    // The old hub's Send is a `suggested-action` button (`transcript_page.rs:197`).
    let mut send = super::super::dialog::suggested(text_button(compose_send_key(), &tr("Send")));
    send.size.w = fixed(c.send_w); send.size.h = fixed(k(SEND_H));
    send.style.padding.left = k(super::super::widgets::LABEL_PAD_X); send.style.padding.right = k(super::super::widgets::LABEL_PAD_X);
    for label in &mut send.children { if let Kind::Leaf(Leaf::Text(spec)) = &mut label.kind { for s in &mut spec.spans { s.size *= c.zoom; } } }
    row.children.push(if waiting { dimmed(send) } else { send });
    row
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::testing::*;

    // ---- the composer ----
    use rustam_client::launch::StartError;
    use rustam_client::sessions::SessionEvent;
    use rustam_proto::{Agents, Welcome};

    fn welcome() -> Welcome {
        Welcome { proto: 1, id: None, program_pid: Some(7), program_name: Some("claude".into()), cwd: Some("/tmp/p".into()), title: None, state: None, claude_session_id: Some("conv-1".into()), agents: Agents::default(), stream_status: None, activity: None, cols: None, rows: None, build: None, claude: None }
    }

    /// The composer has the keyboard only while no other place of the window holds it: Ctrl+Shift+F gives it to the search
    /// field and the composer loses its frame; typed letters are the field's, not the composer's; a click on it takes the
    /// keyboard back.
    #[test]
    fn the_composer_gives_the_keyboard_up_to_the_search_and_takes_it_back_by_a_click() {
        use crate::ui::{Holder, Keyboard, keyboard::tests::one_holder};
        use crate::wl::input::{InputEvent, Modifiers};
        let (mut ui, mut cx, _, _dir) = compose_rig("hold");
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "a");
        fn find(n: &rustam_tree::Node, k: rustam_tree::Key) -> Option<&rustam_tree::Node> { if n.key == k { return Some(n); } n.children.iter().find_map(|c| find(c, k)) }
        let framed = |ui: &Ui| find(&ui.root, compose_field_key()).and_then(|n| n.style.stroke).is_some_and(|s| s.width == 2.0);
        assert!(framed(&ui), "the composer is drawn with the keyboard");
        let mods = Modifiers { ctrl: true, shift: true, ..Modifiers::default() };
        for pressed in [true, false] { ui.event(InputEvent::Key { raw: 8, keysym: 0x46, unshifted: 0x66, base: 0x66, keypad: false, text: None, mods, pressed, repeat: false }, &mut cx); }
        assert_eq!(one_holder(&ui), Keyboard::Has(Holder::Search));
        assert!(!framed(&ui), "the composer is not drawn with the keyboard any more");
        type_in(&mut ui, &mut cx, "s");
        assert_eq!((value(&ui).as_str(), ui.search.editor.text().as_str()), ("a", "s"), "the letter is the field's, not the composer's");
        into_composer(&mut ui, &mut cx);
        assert_eq!(one_holder(&ui), Keyboard::Has(Holder::Reader(Focus::Compose)), "a click on the composer: it holds the keyboard");
        type_in(&mut ui, &mut cx, "b");
        // (the test's clock stands still: the second click is a double click, the word "a" is selected and replaced)
        assert_eq!(value(&ui), "b", "the letter is the composer's again");
        assert!(framed(&ui), "drawn with the keyboard again");
    }
    #[test]
    fn the_composer_shows_its_hint_and_a_click_gives_it_the_keyboard() {
        let (mut ui, mut cx, _, _dir) = compose_rig("hint");
        assert!(has_text(&ui.root, "Message — sending resumes this session") && has_text(&ui.root, "Send"));
        assert_eq!(ui.reader_holds(), Focus::Text);
        into_composer(&mut ui, &mut cx);
        assert!(matches!(cx.take_ime(), Some(Some(_))), "the input method stands at the caret");
        type_in(&mut ui, &mut cx, "x");
        assert!(!has_text(&ui.root, "Message — sending resumes this session"), "the hint is gone with the text");
    }
    #[test]
    fn typing_and_shift_enter_make_two_lines_and_nothing_is_sent() {
        let (mut ui, mut cx, started, _dir) = compose_rig("lines");
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "one");
        shift_enter(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "two");
        assert_eq!(value(&ui), "one\ntwo");
        assert_eq!(ui.reader.open.as_ref().unwrap().compose.editor.lines().len(), 2);
        assert!(started.borrow().is_empty());
    }
    #[test]
    fn enter_sends_a_resume_with_the_text_as_the_first_message() {
        let (mut ui, mut cx, started, _dir) = compose_rig("send");
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "hello\n");
        let sent = started.borrow();
        assert_eq!(sent.len(), 1);
        assert_eq!((sent[0].resume.as_deref(), sent[0].prompt.as_deref(), sent[0].fork), (Some("conv-1"), Some("hello"), false));
        assert_eq!((sent[0].program.clone(), sent[0].project_dir.clone()), (vec!["claude".to_string()], PathBuf::from("/tmp/p")));
        drop(sent);
        assert_eq!(value(&ui), "hello", "the text stays until the session is up");
        assert!(ui.link.is_waiting());
    }
    #[test]
    fn the_send_button_sends_too_and_blank_text_is_not_sent() {
        let (mut ui, mut cx, started, _dir) = compose_rig("button");
        into_composer(&mut ui, &mut cx);
        let at = centre(&ui, compose_send_key());
        click(&mut ui, &mut cx, at);
        type_in(&mut ui, &mut cx, "  \n");
        shift_enter(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "\n");
        assert!(started.borrow().is_empty(), "empty and blank text asks for nothing");
        type_in(&mut ui, &mut cx, "ok");
        let at = centre(&ui, compose_send_key());
        click(&mut ui, &mut cx, at);
        assert_eq!(started.borrow().len(), 1);
        assert_eq!(started.borrow()[0].prompt.as_deref(), Some("ok"));
    }
    #[test]
    fn while_a_session_of_ours_is_awaited_the_button_is_dimmed_and_enter_sends_nothing() {
        let (mut ui, mut cx, started, _dir) = compose_rig("waiting");
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "a\n");
        assert!(find(&ui.root, compose_send_key()).is_some_and(|b| b.behave.disabled && !b.behave.click), "dimmed");
        type_in(&mut ui, &mut cx, "\n");
        assert_eq!(started.borrow().len(), 1, "the second Enter sent nothing");
        assert_eq!(value(&ui), "a");
    }
    #[test]
    fn the_field_is_empty_after_added_and_keeps_its_text_after_a_failed_start() {
        let (mut ui, mut cx, started, _dir) = compose_rig("outcome");
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "first\n");
        ui.session_event(SessionEvent::StartFailed(7), &mut cx);
        assert_eq!(value(&ui), "first", "a failed start leaves the text");
        assert!(!ui.link.is_waiting() && ui.toasts.current().is_some_and(|(_, error)| error), "and says so");
        type_in(&mut ui, &mut cx, "\n");
        assert_eq!(started.borrow().len(), 2, "it can be sent again");
        ui.session_event(SessionEvent::Added("n1".into(), welcome()), &mut cx);
        // The new tab is chosen now (its row was in the list from the click); the reader is kept with its field.
        assert_eq!(ui.state.selected_session, Some(crate::ui::data::stable_id("n1")));
        assert_eq!(ui.reader.compose_of(1), Some((String::new(), false)), "the session is up: the field is empty");
    }
    /// The rig's state file lives in the test's own folder, and the folder goes with the rig (before, 16 folders
    /// `rustam-t40-PID-NAME` stayed in the temporary folder after every run).
    #[test]
    fn the_rigs_folder_goes_when_the_test_drops_it() {
        let (mut ui, _, _, dir) = compose_rig("gone");
        ui.flush_state();
        let folder = dir.parent().unwrap().to_path_buf();
        assert!(dir.exists() && folder.file_name().unwrap().to_string_lossy().starts_with("rustam-t40-"), "{folder:?}");
        drop(dir);
        assert!(!folder.exists(), "{folder:?} is left behind");
    }
    #[test]
    fn a_start_that_cannot_be_made_keeps_the_text_and_tells() {
        let (mut ui, mut cx, _, _dir) = compose_rig("error");
        ui.link.hooks.start = Box::new(|_| Err(StartError::from("no bus")));
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "text\n");
        assert_eq!(value(&ui), "text");
        assert!(!ui.link.is_waiting());
        assert!(ui.toasts.current().is_some_and(|(text, error)| error && text.contains("no bus")), "{:?}", ui.toasts.current());
    }
    /// A measurer that counts: 16 points a line, a line for every newline, nothing wraps (the test window has no fonts).
    struct Lines;
    impl Measure for Lines {
        fn text(&self, spec: &TextSpec, _: Option<i32>, scale120: u32) -> rustam_tree::SizePx {
            let lines = spec.spans.iter().map(|s| s.text.matches('\n').count()).sum::<usize>() as i32 + 1;
            rustam_tree::SizePx { w: 0, h: lines * px(16.0, scale120) }
        }
        fn image(&self, _: &rustam_tree::ImageSpec, _: u32) -> rustam_tree::SizePx { rustam_tree::SizePx { w: 0, h: 0 } }
    }
    #[test]
    fn the_box_grows_with_the_text_to_its_limit_and_then_follows_the_caret() {
        let mut state = ViewState::default();
        let mut c = Composer::new();
        assert_eq!(c.fit(&mut state, &Lines), px(FIELD_MIN + 2.0 * COMPOSE_PAD, 120));
        c.editor.insert("a\nb\nc");
        c.fit(&mut state, &Lines);
        assert_eq!(c.box_h, 3.0 * 16.0 + 2.0 * FIELD_PAD_Y, "three lines and the margins");
        c.editor.insert("\nd\ne\nf\ng\nh\ni\nj\nk");
        assert_eq!(c.fit(&mut state, &Lines), px(FIELD_MAX + 2.0 * COMPOSE_PAD, 120), "the whole composer is as high as the limit allows");
        assert_eq!(c.box_h, FIELD_MAX);
        let visible = px(FIELD_MAX - 2.0 * FIELD_PAD_Y, 120);
        assert_eq!(c.top, 11 * px(16.0, 120) - visible, "eleven lines, the caret on the last: the end of the text is in view");
        assert_eq!(state.tree.scroll.get(&compose_scroll_key()).map(|o| o.y), Some(c.top), "and the tree is told");
        assert_eq!(c.caret_y + c.line_h, visible);
        c.editor.move_caret(Move::TextStart, false);
        c.fit(&mut state, &Lines);
        assert_eq!((c.top, c.caret_y), (0, 0), "the caret went to the start: the text follows");
    }
    #[test]
    fn the_composer_is_a_row_under_the_text_of_the_conversation() {
        let (mut ui, mut cx, _, _dir) = compose_rig("height");
        into_composer(&mut ui, &mut cx);
        let outer = ui.laid.get(Key::from_text("reader-composer")).unwrap().rect;
        let h = ui.reader.compose_height().unwrap();
        assert_eq!(outer.h, px(h + 2.0 * COMPOSE_PAD, 120));
        let list = ui.laid.get(READER_SCROLL).unwrap().rect;
        assert!(list.bottom() <= outer.y, "the text of the conversation ends where the composer begins");
        assert_eq!(outer.bottom(), ui.laid.get(Key::from_text("reader")).unwrap().rect.bottom(), "and the composer is at the bottom");
        let send = ui.laid.get(compose_send_key()).unwrap().rect;
        assert!(send.x > ui.laid.get(compose_field_key()).unwrap().rect.right() - 1 && send.right() <= outer.right(), "Send is on the right");
    }
    /// The whole composer follows the font zoom by the text's own factor: the field's rectangle and the Send button's are the
    /// zoom times what they are at 1.0 (within a pixel of rounding), and the button's label stays inside the button.
    #[test]
    fn the_field_and_the_send_button_grow_with_the_font_zoom_like_the_text() {
        let (mut ui, mut cx, _, _dir) = compose_rig("zoom-rule");
        let rects = |ui: &Ui| {
            let r = |key| ui.laid.get(key).unwrap().rect;
            (r(compose_field_key()), r(compose_send_key()), r(compose_send_key().child_text("label")))
        };
        let (field1, send1, _) = rects(&ui);
        ui.run_script(ScriptAction::ReaderZoom(1), &mut cx);
        ui.run_script(ScriptAction::ReaderZoom(1), &mut cx);
        let zoom = ui.reader.open.as_ref().unwrap().compose.zoom;
        assert!(zoom > 1.4, "{zoom}");
        let (field, send, label) = rects(&ui);
        let near = |a: i32, b: i32, k: f32| (a as f32 - b as f32 * k).abs() <= 1.5;
        assert!(near(field.h, field1.h, zoom), "the field's height {} -> {} at {zoom}", field1.h, field.h);
        assert!(near(send.w, send1.w, zoom) && near(send.h, send1.h, zoom), "the button {send1:?} -> {send:?} at {zoom}");
        assert!(label.x >= send.x && label.right() <= send.right() && label.y >= send.y && label.bottom() <= send.bottom(), "the label {label:?} fits in {send:?}");
    }
    #[test]
    fn a_toast_stands_above_the_composer() {
        let (mut ui, mut cx, _, _dir) = compose_rig("toast-place");
        into_composer(&mut ui, &mut cx);
        ui.toast("Conversation ready", &mut cx);
        let composer = ui.laid.get(Key::from_text("reader-composer")).unwrap().rect;
        let toast = ui.laid.get(super::super::super::toast::toast_key()).unwrap().rect;
        assert!(toast.bottom() <= composer.y, "{toast:?} covers {composer:?}");
        // and in the middle of the conversation's own area, not of the whole window
        let page = ui.laid.get(Key::from_text("reader")).unwrap().rect;
        assert!(page.x > 0, "the columns stand to the left of the page");
        assert!(((toast.x + toast.w / 2) - (page.x + page.w / 2)).abs() <= 1, "{toast:?} is not centred over {page:?}");
    }
    /// Ctrl+V in the composer, and the owner goes to a terminal tab before the board is read: the answer is the
    /// composer's, which no longer has the keyboard, so it is dropped; it does not go into the terminal.
    #[test]
    fn a_paste_into_the_composer_read_after_a_terminal_tab_was_shown_does_not_go_into_the_terminal() {
        let (mut ui, mut cx, _, _dir) = compose_rig("paste-left");
        let sent: Rc<RefCell<Vec<(String, rustam_proto::frame::Message)>>> = Rc::default();
        let log = sent.clone();
        ui.link.hooks.send = Some(Box::new(move |session, message| { log.borrow_mut().push((session.to_owned(), message)); Ok(()) }));
        let mut next = ui.model.clone();
        let mut tab = crate::ui::model::Model::sample().sessions.into_iter().find(|s| s.id == 13).unwrap();
        (tab.id, tab.project_id) = (2, next.projects[0].id);
        next.sessions.push(tab);
        ui.apply_model(next, &mut cx);
        into_composer(&mut ui, &mut cx);
        chord(&mut ui, &mut cx, 'v', false);
        let (plain, pictures) = cx.take_paste_asks();
        assert!(plain.is_empty() && pictures.len() == 1 && pictures[0].ticket != 0, "the composer asked, and is named: {pictures:?}");
        ui.run_script(crate::ui::script::ScriptAction::SelectSession(1), &mut cx);
        assert!(ui.pane.is_some() && ui.term_keys(), "the terminal tab is shown with the keyboard");
        let seen = |ui: &mut Ui, cx: &mut Cx| ui.with_pane(cx, |pane, _| pane.input_seen()).unwrap() + sent.borrow().len();
        let before = seen(&mut ui, &mut cx);
        ui.event(InputEvent::PasteAnswer { ticket: pictures[0].ticket, board: Board::Clipboard, content: Pasted::Text("into-the-composer".into()) }, &mut cx);
        assert_eq!(seen(&mut ui, &mut cx), before, "nothing went to the terminal or its session");
        // the check sees a paste that does reach the node: one with no asker goes to whoever has the keyboard
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("typed".into()) }, &mut cx);
        assert!(seen(&mut ui, &mut cx) > before);
    }
    #[test]
    fn a_paste_of_files_gives_mentions_and_quoted_paths_an_image_asks_for_the_picture_and_the_editing_keys_work() {
        let (mut ui, mut cx, _, _dir) = compose_rig("paste");
        into_composer(&mut ui, &mut cx);
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Files(vec!["/nowhere/a b.png".into(), "/tmp/c.txt".into()]) }, &mut cx);
        assert_eq!(value(&ui), "@\"/nowhere/a b.png\" /tmp/c.txt ", "a picture file is attached, another file is a quoted path");
        ui.reader_wake(&mut cx);
        assert!(ui.reader.open.as_ref().unwrap().compose.thumbs.is_empty(), "a file that cannot be read gets no thumbnail");
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Image }, &mut cx);
        assert_eq!(cx.take_picture_pastes(), vec![Board::Clipboard], "a bare picture: the composer asks for the picture itself");
        assert!(ui.toasts.current().is_none());
        assert_eq!(value(&ui), "@\"/nowhere/a b.png\" /tmp/c.txt ");
        chord(&mut ui, &mut cx, 'a', true);
        type_in(&mut ui, &mut cx, "q");
        assert_eq!(value(&ui), "q", "Ctrl+Shift+A selected all");
        chord(&mut ui, &mut cx, 'z', false);
        assert_ne!(value(&ui), "q");
        chord(&mut ui, &mut cx, 'z', true);
        assert_eq!(value(&ui), "q");
        chord(&mut ui, &mut cx, 'a', true);
        chord(&mut ui, &mut cx, 'c', false);
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, "q".to_string())]);
        chord(&mut ui, &mut cx, 'x', false);
        assert_eq!((value(&ui).as_str(), cx.take_copies().len()), ("", 1));
        chord(&mut ui, &mut cx, 'v', false);
        assert_eq!((cx.take_picture_pastes(), cx.take_pastes()), (vec![Board::Clipboard], vec![]), "Ctrl+V reads a bare picture too");
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("l1\r\nl2".into()) }, &mut cx);
        assert_eq!(value(&ui), "l1\nl2");
        ui.event(InputEvent::Preedit { text: "ね".into(), cursor: Some((3, 3)) }, &mut cx);
        ui.event(InputEvent::Commit("ね".into()), &mut cx);
        assert_eq!(value(&ui), "l1\nl2ね");
    }
    #[test]
    fn the_script_composes_and_sends() {
        let list = crate::ui::parse_script("compose two words\\nnext;compose-send").unwrap();
        assert!(matches!(&list[0], ScriptAction::Compose(t) if t == "two words\nnext") && matches!(list[1], ScriptAction::ComposeSend));
        let (mut ui, mut cx, started, _dir) = compose_rig("script");
        ui.run_script(ScriptAction::Compose("hi".into()), &mut cx);
        assert_eq!((ui.reader_holds(), value(&ui).as_str()), (Focus::Compose, "hi"));
        ui.run_script(ScriptAction::ComposeSend, &mut cx);
        assert_eq!(started.borrow().len(), 1);
    }
    /// A5a-04: the composer takes the pointer as the old hub's text view: a click puts the caret at the place, a drag selects,
    /// Shift+click carries the selection from its other end, two clicks select the word (a drag then goes by words), three the
    /// line on screen.
    #[test]
    fn a_click_in_the_composer_puts_the_caret_at_the_place_and_a_drag_two_and_three_clicks_select() {
        fn stub(s: &str, _: &TextStyle) -> crate::app::Size { crate::app::Size { w: s.chars().count() as u32 * 8, h: 16 } }
        let mut c = Composer::new();
        c.editor.set_text("hello world again");
        let x = |n: i32| 8 * n + 1;
        let t0 = Instant::now();
        let at = |s: u64| t0 + Interval::from_millis(s * 1000);
        let sel = |c: &Composer| c.editor.selected_text();
        c.press((x(3), 5), 1000, 120, ((25.0, 5.0), at(0), false), stub);
        assert_eq!((c.editor.caret(), sel(&c)), (Pos { line: 0, col: 3 }, None), "the caret under the pointer, not at the end");
        assert!(c.drag((x(9), 5), 1000, 120, stub));
        assert_eq!(c.release().as_deref(), Some("lo wor"), "the drag selects, and its text goes to the primary selection");
        assert!(!c.drag((x(1), 5), 1000, 120, stub), "the button is up");
        c.press((x(7), 5), 1000, 120, ((57.0, 5.0), at(1), true), stub);
        assert_eq!(sel(&c).as_deref(), Some("lo w"), "Shift+click: from the selection's other end to the place");
        assert!(c.drag((x(1), 5), 1000, 120, stub));
        assert_eq!(sel(&c).as_deref(), Some("el"), "a drag from there keeps that end");
        c.release();
        c.press((x(8), 5), 1000, 120, ((65.0, 5.0), at(2), false), stub);
        c.press((x(8), 5), 1000, 120, ((65.0, 5.0), at(2), false), stub);
        assert_eq!(sel(&c).as_deref(), Some("world"), "two clicks: the word");
        assert!(c.drag((x(13), 5), 1000, 120, stub));
        assert_eq!(sel(&c).as_deref(), Some("world again"), "a drag after two clicks goes by whole words");
        c.release();
        c.press((x(8), 5), 1000, 120, ((65.0, 5.0), at(2), false), stub);
        assert_eq!(sel(&c).as_deref(), Some("hello world again"), "three: the line");
        c.release();
        // Wrapped 12 characters wide: "hello world " / "again". Three clicks select the line on screen, without the blank where
        // it wraps (as `GtkTextView`).
        for (y, line) in [(5, "hello world"), (20, "again")] {
            for _ in 0..3 { c.press((x(1), y), 96, 120, ((9.0, f64::from(y)), at(10 + y as u64), false), stub); }
            assert_eq!(sel(&c).as_deref(), Some(line));
            c.release();
        }
        c.press((x(2), 20), 96, 120, ((17.0, 20.0), at(50), false), stub);
        assert_eq!((c.editor.caret(), sel(&c)), (Pos { line: 0, col: 14 }, None), "a click on the second line on screen");
    }
    /// In the window: a press on the composer while the text has the keyboard gives the composer the keyboard without moving
    /// the caret to the end (the old `set_focus` did), holds the pointer until the button goes up, and the window letting the
    /// gesture go ends it too. The script's `compose-press DX,DY` presses there.
    #[test]
    fn a_press_on_the_composer_takes_the_keyboard_where_it_is_and_holds_the_pointer_until_release() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        ui.run_script(ScriptAction::Compose("hi there".into()), &mut cx);
        ui.reader.open.as_mut().unwrap().compose.editor.set_caret(Pos::START, false);
        ui.reader_keys(Focus::Text);
        ui.rebuild(&mut cx);
        let held = |ui: &Ui| ui.reader.open.as_ref().unwrap().compose.pointer.held();
        assert!(matches!(crate::ui::parse_script("compose-press 0,4;compose-move 3,4;compose-release 3,4").unwrap().as_slice(), [ScriptAction::ComposePointer(crate::ui::PointerStep::Press, 0.0, 4.0), ScriptAction::ComposePointer(crate::ui::PointerStep::Move, 3.0, 4.0), ScriptAction::ComposePointer(crate::ui::PointerStep::Release, 3.0, 4.0)]));
        ui.run_script(ScriptAction::ComposePointer(crate::ui::PointerStep::Press, -1.0, 4.0), &mut cx);
        assert_eq!(ui.reader_holds(), Focus::Compose);
        assert!(held(&ui));
        assert_eq!(ui.reader.open.as_ref().unwrap().compose.editor.caret(), Pos::START, "before the text: its start, not the end");
        ui.run_script(ScriptAction::ComposePointer(crate::ui::PointerStep::Release, -1.0, 4.0), &mut cx);
        assert!(!held(&ui));
        ui.run_script(ScriptAction::ComposePointer(crate::ui::PointerStep::Press, -1.0, 4.0), &mut cx);
        ui.event(InputEvent::PointerLeave, &mut cx);
        assert!(!held(&ui), "the leave ends the press in the composer");
        // The input method stands at the caret's place in the composer's text, from the same layout the painter draws.
        let text = ui.laid.get(compose_text_key()).unwrap().inner;
        cx.take_ime();
        ui.rebuild(&mut cx);
        assert_eq!(cx.take_ime().flatten().map(|a| (a.rect.x0, a.rect.y0)), Some((text.x, text.y)), "at the start of the first line");
    }
}
