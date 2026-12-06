//! What the window (`Ui`) does with the reader: the events it gives it, the clicks on its buttons, sending, the scripts'
//! steps, the pointer on its text and fields, and the input method at its caret.
use super::*;
use crate::i18n::{tr, tr_known, trf};

/// Ctrl+Shift with `=` / `+` (or the keypad's plus): 1; with `-` / `_` (keypad minus): -1; with Backspace: 0. `keys` are the keysym as typed,
/// the key without Shift and the Latin key of the same place (for a layout that is not Latin).
fn zoom_chord(keys: &[u32], mods: Modifiers) -> Option<i32> {
    if !(mods.ctrl && mods.shift) || mods.alt || mods.logo { return None; }
    keys.iter().find_map(|k| match k { 0x3d | 0x2b | 0xffab => Some(1), 0x2d | 0x5f | 0xffad => Some(-1), 0xff08 => Some(0), _ => None })
}

impl Ui {
    /// What the reader does with an event, when one is open: the keyboard goes to the field that has it, the focus moves on
    /// Ctrl+F, Esc and a press of the pointer. True when the event was taken.
    pub(in crate::ui) fn reader_key(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        if !self.reader.is_open() { return false; }
        // The reader's parts (its text, its find field, its composer) take keys only while the reader holds the keyboard
        // (`Holder::Reader`, `keyboard.rs`): typing in the search's results is not the composer's, and keys the window's
        // walk or a list has are not the text's. Its chords (zoom, Ctrl+F, Ctrl+Shift+O) are the page's whoever holds it.
        let held = self.reader_focus();
        let (composing, searching) = (held == Some(Focus::Compose), held == Some(Focus::Search));
        let used = match ev {
            InputEvent::Key { keysym, unshifted, base, mods, text, pressed: true, .. } => {
                let plain_ctrl = mods.ctrl && !mods.alt && !mods.logo;
                if let Some(dir) = zoom_chord(&[*keysym, *unshifted, *base], *mods) { self.reader.zoom(dir); true }
                else if plain_ctrl && !mods.shift && *unshifted == 0x66 { self.reader_keys(Focus::Search); self.reader.find_select_all() }
                // Ctrl+Shift+O (with Alt: open-path's menu); the key as typed or its Latin key in a layout that is not Latin.
                else if mods.ctrl && mods.shift && !mods.logo && (*unshifted == 0x6f || *base == 0x6f) { self.reader_open_path(mods.alt); true }
                else if held.is_none() { false }
                // Esc in the composer gives the text the keyboard, the composer's text kept.
                else if composing && *keysym == 0xff1b { self.reader_keys(Focus::Text) }
                else if composing {
                    match self.reader.compose_key(*keysym, *unshifted, *mods, text.as_deref(), cx) {
                        Compose::Ignored => false,
                        Compose::Edited => true,
                        Compose::Send => { self.reader_send(cx); true }
                    }
                }
                // Up, Down, Page Up, Page Down, Home and End in the text move the view (in the search field they are its own).
                else if !searching && self.reader.ready_mut().is_some_and(|r| r.scroll_key(*keysym, *mods)) { true }
                // Ctrl+C and Ctrl+Shift+C in the text copy its selection.
                else if !searching && plain_ctrl && *unshifted == 0x63 { self.reader_copy(cx) }
                // Ctrl+A in the text selects the whole conversation shown, as the old hub's text view does.
                else if !searching && plain_ctrl && !mods.shift && *unshifted == 0x61 { self.reader_select_all(cx) }
                // Esc in the text lets its selection go first; the next Esc clears the search (below).
                else if !searching && *keysym == 0xff1b && self.reader.ready_mut().is_some_and(Ready::unselect) { true }
                else {
                    let mut focus = held.unwrap_or_default();
                    let done = self.reader.key(*keysym, *unshifted, *mods, text.as_deref(), &mut focus, cx);
                    self.reader_keys(focus);
                    let m = TextMeasure::new(cx, &self.measures);
                    match done {
                        FindKey::Ignored => false,
                        FindKey::Edited => { self.reader.find_sync(&m, self.state.scale120); true }
                        FindKey::Step(dir) => self.reader.step(dir, &m, self.state.scale120),
                    }
                }
            }
            InputEvent::Pasted { board, content } if composing => {
                // A bare picture announced without its bytes: the composer asks for the picture itself.
                if *content == Pasted::Image { cx.paste_picture(*board); } else { self.reader.compose_paste(content); }
                true
            }
            // Files dropped on the composer's box: it takes the keyboard and the files go in as a paste of copied files.
            InputEvent::Dropped { x, y, content: content @ Pasted::Files(_) } if self.over_composer(*x, *y) => {
                self.reader_keys(Focus::Compose);
                self.reader.compose_paste(content);
                true
            }
            InputEvent::Pasted { content, .. } if searching => {
                if let Pasted::Text(text) = content { let m = TextMeasure::new(cx, &self.measures); self.reader.find_paste(text, &m, self.state.scale120); }
                true
            }
            InputEvent::Preedit { text, cursor } if composing => self.reader.compose_preedit(text, *cursor),
            InputEvent::Commit(t) if composing => self.reader.compose_commit(t),
            InputEvent::Preedit { text, cursor } if searching => self.reader.find_preedit(text, *cursor),
            InputEvent::Commit(t) if searching => { let m = TextMeasure::new(cx, &self.measures); self.reader.find_commit(t, &m, self.state.scale120) }
            InputEvent::PointerButton { x, y, button: 0x110, pressed: true } => {
                let point = self.point(*x, *y);
                let hit = rustam_tree::hit(&self.laid, point);
                // The field clicked gets the keyboard from its own click (`reader_click`); a press elsewhere takes it away.
                // A press on the search field also puts its caret under the pointer (`FieldPointer`).
                // A press on the composer puts its caret under the pointer, or selects (`ViewPointer`); it takes the keyboard
                // without its caret going to the end (`reader_click` then finds the focus there).
                let moved = if hit.contains(&find_key()) { self.reader_keys(Focus::Search) | self.reader_find_press(point, (*x, *y), cx) }
                    else if hit.contains(&compose_field_key()) { self.reader_compose_press(point, (*x, *y), cx) }
                    else if composing && !hit.contains(&compose_field_key()) && !hit.contains(&compose_send_key()) { self.reader_keys(Focus::Text) }
                    else { false };
                // A press on a paragraph gives the text the keyboard and begins a selection there.
                let on_text = self.reader.ready().is_some_and(|r| r.frame.paras.iter().any(|p| hit.contains(&para_key(p.id))));
                let moved = moved | (on_text && self.reader_keys(Focus::Text));
                let mods = (self.press_kind(), self.fields.ctrl());
                let chose = on_text && self.reader_spot(point, cx).is_some_and(|spot| self.reader.text_press(spot, (*x, *y), cx.now(), mods));
                if moved || chose { self.rebuild(cx); }
                return false;
            }
            // The right button on the text: its menu (the GTK view's own in the old hub), the selection kept.
            InputEvent::PointerButton { x, y, button: 0x111, pressed: true } if self.reader.ready().is_some() && !self.reader.dragging() => {
                let point = self.point(*x, *y);
                if !rustam_tree::hit(&self.laid, point).contains(&READER_SCROLL) { return false; }
                self.reader_keys(Focus::Text);
                let copy = self.reader.text_selection().is_some();
                self.open_reader_menu(point, copy, cx);
                return true;
            }
            InputEvent::PointerMove { x, y } if self.reader.open.as_ref().is_some_and(|r| r.compose.pointer.held()) => {
                if self.reader_compose_drag(self.point(*x, *y), cx) { self.rebuild(cx); }
                return true;
            }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if self.reader.open.as_ref().is_some_and(|r| r.compose.pointer.held()) => {
                // The selection made in the composer goes to the primary selection, as a GTK text view's does.
                if let Some(text) = self.reader.open.as_mut().and_then(|r| r.compose.release()) { cx.copy(Board::Primary, text); }
                return false;
            }
            InputEvent::PointerMove { x, y } if self.reader.ready().is_some_and(|r| r.find_pointer.held()) => {
                if self.reader_find_drag(self.point(*x, *y), cx) { self.rebuild(cx); }
                return true;
            }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if self.reader.ready().is_some_and(|r| r.find_pointer.held()) => {
                // The selection made in the field goes to the primary selection, as a GTK entry's does.
                if let Some(ready) = self.reader.ready_mut() && ready.find_pointer.release() && let Some(text) = ready.find.selected_text() { cx.copy(Board::Primary, text); }
                return false;
            }
            InputEvent::PointerMove { x, y } if self.reader.dragging() => { self.reader_drag(self.point(*x, *y), cx.now(), cx); return true; }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if self.reader.dragging() => {
                // A click with Ctrl opens the path or address it is on, as Ctrl+click in the terminal does.
                let word = self.reader.ready().and_then(Ready::ctrl_click);
                let (cleared, text) = self.reader.ready_mut().map_or((false, None), Ready::release);
                // The selection made goes to the primary selection, as the terminal's does when its button goes up.
                if let Some(text) = text { cx.copy(Board::Primary, text); }
                if let Some(word) = word { self.reader_open_job(crate::term::open::Job::Open(word)); }
                if cleared { self.rebuild(cx); }
                return false;
            }
            _ => false,
        };
        if used { self.rebuild(cx); }
        used
    }
    /// A click on the composer. `None` when the key is not its own.
    pub(in crate::ui) fn reader_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        if key == compose_field_key() { return Some(self.reader_keys(Focus::Compose)); }
        if key == compose_send_key() { return Some(self.reader_send(cx)); }
        if key == resume_key() {
            // The same act as the "Resume" item of the row's menu.
            if let Some(row) = self.reader.row() { self.run_act(Act::Resume, Target::Session(row), cx); }
            return Some(true);
        }
        if key == refresh_key() { return Some(self.reader_refresh(false, cx)); }
        if key == previous_key() { return Some(self.reader.open_previous()); }
        if key == top_key() { return Some(self.reader.scroll_to_start()); }
        if key == find_clear_key() {
            let took = self.reader_keys(Focus::Search);
            let m = TextMeasure::new(cx, &self.measures);
            return Some(took | self.reader.find_clear(&m, self.state.scale120));
        }
        if key == actions_key() { return Some(self.reader_actions()); }
        None
    }
    /// "Refresh" (`again` false) or the row chosen a second time (`again` true). True when something changed on screen.
    pub(in crate::ui) fn reader_refresh(&mut self, again: bool, cx: &mut Cx) -> bool {
        match if again { self.reader.again() } else { self.reader.refresh() } {
            Refresh::Busy => false,
            Refresh::Asked => true,
            Refresh::Unchanged => { self.toast(tr("Nothing new in this conversation"), cx); true }
        }
    }
    /// "Actions": the six items of the row's menu that act on the conversation, in a menu under the button.
    fn reader_actions(&mut self) -> bool {
        let Some(row) = self.reader.row() else { return false };
        let Some(rect) = self.laid.get(actions_key()).map(|i| i.rect) else { return false };
        self.open_actions(row, Point { x: rect.x, y: rect.bottom() })
    }
    /// The script's `reader-previous`, `reader-refresh`, `reader-actions`: the click on that button.
    pub(in crate::ui) fn script_reader(&mut self, key: Key, cx: &mut Cx) -> (usize, u64) {
        if self.reader_click(key, cx).unwrap_or(false) { self.rebuild(cx) } else { (0, 0) }
    }
    /// The header of the open reader: the name of its row, the folder of the project, and whether the row has a conversation to resume.
    pub(in crate::ui) fn reader_head(&self) -> Option<Head> {
        let row = self.reader.row()?;
        let session = self.model.sessions.iter().find(|s| s.id == row)?;
        let cwd = self.model.projects.iter().find(|p| p.id == session.project_id).map(|p| p.dir.display().to_string()).unwrap_or_default();
        let running = session.claude.as_deref().is_some_and(|c| self.live_tab_of(c).is_some());
        Some(Head { title: session.name.clone(), claude_title: self.model.titles.get(&row).cloned(), cwd, resumable: session.claude.is_some(), running, buttons: Vec::new() })
    }
    /// "Send" or Enter: a session that resumes this conversation starts, with the text as its first message (the launch of the
    /// "Resume" item, with a message and without a new name). Nothing is sent while the text is blank or an earlier start is
    /// awaited. The text stays in the field until the session comes up. True when something changed on screen.
    pub(in crate::ui) fn reader_send(&mut self, cx: &mut Cx) -> bool {
        let Some(text) = self.reader.compose_text() else { return false };
        let Some(row) = self.reader.row() else { return false };
        // A tab of this window runs the conversation: the text goes into its input box, nothing starts (`launch.rs`).
        let running = self.model.sessions.iter().find(|s| s.id == row).and_then(|s| s.claude.clone());
        if let Some(done) = running.and_then(|c| self.reader_send_live(row, &c, text.clone(), cx)) { return done; }
        if self.link.is_waiting() { return false; }
        let Some((project_id, conversation)) = self.model.sessions.iter().find(|s| s.id == row).and_then(|s| s.claude.clone().map(|c| (s.project_id, c))) else {
            self.toast_error(tr("This conversation has no id to resume"), cx);
            return true;
        };
        let Some(dir) = self.project_dir(project_id) else { self.toast_error(tr("The project has no folder"), cx); return true };
        self.launch_program(vec![self.settings.claude_bin.clone()], dir, project_id, None, Some(conversation), None, false, Some(text), cx);
        if !self.reader_start_sent(row) {
            let why = self.state.note.clone().unwrap_or_else(|| tr("the session was not started").into_owned());
            self.toast_error(why, cx);
        }
        true
    }
    /// The loop woke the window: the readings and the composer's work that came are taken, what failed is told.
    pub(in crate::ui) fn reader_wake(&mut self, cx: &mut Cx) {
        let changed = self.reader.take(cx, &self.measures);
        for why in std::mem::take(&mut self.reader.errors) { self.toast_error(why, cx); }
        // A picture pasted into a terminal, saved: its path goes to the session it was pasted into, a failure is told.
        for (session, file) in self.reader.take_terminal_pictures() {
            match file {
                Ok(path) => self.paste_saved_picture(&session, &path, cx),
                Err(why) => {
                    // nothing is pasted: the node that asked replaces nothing
                    if self.pane.as_ref().is_some_and(|open| open.session == session) { self.with_pane(cx, |pane, _| pane.picture_not_saved()); }
                    self.toast_error(tr_known(&why).into_owned(), cx);
                }
            }
        }
        if changed { self.rebuild(cx); }
    }
    /// The saved picture of a paste into the terminal of `session` goes to that session, whichever tab is shown now: its
    /// node takes it when it is shown (a paste as the node's own); a session whose tab was left meanwhile is asked to paste
    /// it into its input box (`paste_to`; its refusal comes back as a toast); a session that is gone is told in a toast.
    fn paste_saved_picture(&mut self, session: &str, path: &Path, cx: &mut Cx) {
        if self.pane.as_ref().is_some_and(|open| open.session == session) {
            self.with_pane(cx, |pane, cx| pane.paste_picture_file(path, cx));
            return;
        }
        if !self.live_targets().iter().any(|(_, terminal, _)| terminal == session) {
            let name = self.paste_tab_name(session);
            self.toast_error(trf("The paste did not reach {0}: its tab is closed (the picture is saved as {1})", &[&name, &path.display()]), cx);
            return;
        }
        self.paste_into_left_terminal(session, crate::term::picture_path_text(path), true, cx);
    }
    /// The script's `compose-attach PATH`: the composer takes the keyboard and the file is pasted into it, as a paste of copied files.
    pub(in crate::ui) fn reader_attach(&mut self, path: PathBuf, cx: &mut Cx) -> bool {
        if !self.reader.is_open() { return false; }
        self.reader_keys(Focus::Compose);
        self.reader.compose_paste(&Pasted::Files(vec![path]));
        self.reader_wake(cx);
        true
    }
    /// Whether the window point (`x`, `y`) is over the open composer's box, nothing standing over it: a drop of files there is
    /// the composer's (`Content::accepts_drop` asks it while a drag moves).
    pub(in crate::ui) fn over_composer(&self, x: f64, y: f64) -> bool {
        self.reader.is_open() && rustam_tree::hit(&self.laid, self.point(x, y)).contains(&compose_field_key())
    }
    /// The script's `compose-drop PATH`: the file is dropped at the middle of the composer's box, as a drag from a file manager
    /// ends there (the window is asked whether it takes it, then gets the drop).
    pub(in crate::ui) fn script_compose_drop(&mut self, path: PathBuf, cx: &mut Cx) -> (usize, u64) {
        let Some(r) = self.laid.get(compose_field_key()).map(|i| i.rect) else { return (0, 0) };
        let k = f64::from(self.state.scale120.max(1)) / 120.0;
        let (x, y) = ((f64::from(r.x) + f64::from(r.w) / 2.0) / k, (f64::from(r.y) + f64::from(r.h) / 2.0) / k);
        if !crate::app::Content::accepts_drop(self, x, y) { return (0, 0); }
        crate::app::Content::event(self, InputEvent::Dropped { x, y, content: Pasted::Files(vec![path]) }, cx);
        self.reader_wake(cx);
        self.rebuild(cx)
    }
    /// The place of the text under the device point `p`: in the paragraph of the tree whose rectangle has its height (the gap
    /// under a paragraph is its own), on the line and between the characters nearest to it; above the paragraphs of the tree the
    /// beginning of the first, below them the end of the last. The layout is the painter's (the paragraph's own text and width).
    fn reader_spot(&self, p: Point, cx: &Cx) -> Option<Spot> {
        let ready = self.reader.ready()?;
        let placed: Vec<(&Para, RectPx)> = ready.frame.paras.iter().filter_map(|q| self.laid.get(para_key(q.id)).map(|i| (q, i.rect))).collect();
        let (first, last) = (placed.first()?, placed.last()?);
        let (para, edge) = if p.y < first.1.y { (first.0, Some(0)) }
            else if p.y >= last.1.bottom() { (last.0, Some(full_of(&ready.blocks[last.0.id as usize]).len())) }
            else { (placed.iter().find(|(_, r)| p.y >= r.y && p.y < r.bottom())?.0, None) };
        let block = para.id as usize;
        let Some(text) = self.laid.get(para_key(para.id).child_text("text")).map(|i| i.rect) else {
            return edge.map(|at| Spot { block, at });
        };
        let measure = |s: &str, st: &TextStyle| cx.measure_text(s, st);
        let lines = text::layout(&para.spec, Some(text.w), self.state.scale120.max(1), measure);
        let full: String = para.spec.spans.iter().map(|s| s.text.as_str()).collect();
        let at = edge.unwrap_or_else(|| spot_in(&full, &lines, measure, (p.x - text.x, p.y - text.y)));
        Some(Spot { block, at })
    }
    /// The pointer moved with the button held on the text, to the device point `p` (or it stays there and the moment of the
    /// next step came, `reader_edge`). Above or below the text the reader scrolls by the distance the pointer is out, and the
    /// selection runs to the edge of the text there. While the pointer stays out and the reader did scroll, the drag keeps the
    /// moment of the next step (`EDGE_STEP` on), as GTK's text view scrolls on at every frame; back inside, at the end of the
    /// conversation, or with the button up (the drag goes) there is no moment.
    fn reader_drag(&mut self, p: Point, now: Instant, cx: &mut Cx) {
        let Some(area) = self.laid.get(READER_SCROLL).map(|i| i.rect) else { return };
        let out = if p.y < area.y { p.y - area.y } else if p.y >= area.bottom() { p.y - area.bottom() + 1 } else { 0 };
        let mut scrolled = false;
        if out != 0 && let Some(ready) = self.reader.ready_mut() {
            let (viewport, before) = (ready.viewport, ready.pager.offset());
            ready.pager.scroll_by(i64::from(out), viewport);
            scrolled = ready.pager.offset() != before;
            self.rebuild(cx);
        }
        if let Some(drag) = self.reader.ready_mut().and_then(|r| r.drag.as_mut()) {
            drag.edge = scrolled.then(|| (p, now + EDGE_STEP));
        }
        let inside = Point { x: p.x, y: p.y.clamp(area.y, (area.bottom() - 1).max(area.y)) };
        if let Some(spot) = self.reader_spot(inside, cx) && self.reader.ready_mut().is_some_and(|r| r.drag_to(spot)) { self.rebuild(cx); }
    }
    /// The loop's slot came: when the moment of the drag's next step is here, the reader scrolls on to the held pointer
    /// (`reader_drag` at its last point). True when it was the drag's moment.
    pub(in crate::ui) fn reader_edge(&mut self, now: Instant, cx: &mut Cx) -> bool {
        let Some((p, due)) = self.reader.ready().and_then(|r| r.drag.as_ref()?.edge) else { return false };
        if due > now { return false; }
        self.reader_drag(p, now, cx);
        true
    }
    /// The window lets go every gesture it holds (`Ui::event`: the pointer left the window or the window lost the keyboard, so
    /// the release will not come): the drag on the text ends as its release would, its selection kept and given to the primary
    /// selection, and with the drag goes the moment of its scroll past the edge (`edge_due`); a press held in the search field
    /// ends the same way. True when the view changed.
    pub(in crate::ui) fn reader_let_go(&mut self, cx: &mut Cx) -> bool {
        // A press held in the composer ends the same way.
        if let Some(text) = self.reader.open.as_mut().and_then(|r| r.compose.release()) { cx.copy(Board::Primary, text); }
        let Some(ready) = self.reader.ready_mut() else { return false };
        let field = if ready.find_pointer.release() { ready.find.selected_text() } else { None };
        let (cleared, text) = ready.release();
        for text in field.into_iter().chain(text) { cx.copy(Board::Primary, text); }
        cleared
    }
    /// The place of the search field's editor under the device point `p` in its text as drawn now (see `field_pos`).
    fn find_pos_at(&self, p: Point, cx: &Cx) -> Option<Pos> {
        let (spec, text) = super::caret::laid_text(&self.root, &self.laid, find_text_key())?;
        Some(field_pos(&self.reader.ready()?.find, spec, text.w, self.state.scale120, cx, (p.x - text.x, p.y - text.y)))
    }
    /// A press of the left button on the search field at the device point `p` (`at`: logical): its caret goes under the pointer,
    /// or two and three clicks select (`FieldPointer::press`). True when the reader is ready.
    fn reader_find_press(&mut self, p: Point, at: (f64, f64), cx: &Cx) -> bool {
        let (press, pos) = (self.press_kind(), self.find_pos_at(p, cx).unwrap_or(Pos::START));
        let Some(ready) = self.reader.ready_mut() else { return false };
        ready.find_pointer.press(&mut ready.find, pos, at, cx.now(), press);
        true
    }
    /// A press of the left button on the composer at the device point `p` (`at`: logical): the field takes the keyboard (its caret
    /// staying where the press puts it) and the caret goes under the pointer, or two and three clicks select
    /// (`Composer::press`). The place is found in the field's text as laid out now (its content box, scrolled). True when a
    /// reader is open.
    fn reader_compose_press(&mut self, p: Point, at: (f64, f64), cx: &Cx) -> bool {
        let (scale, shift, now) = (self.state.scale120, self.press_kind(), cx.now());
        let text = self.laid.get(compose_text_key()).map(|i| i.inner);
        if !self.reader.is_open() { return false; }
        self.give_keys(super::super::Holder::Reader(Focus::Compose));
        let Some(reader) = self.reader.open.as_mut() else { return false };
        if let Some(t) = text { reader.compose.press((p.x - t.x, p.y - t.y), t.w, scale, (at, now, shift), |s: &str, st: &TextStyle| cx.measure_text(s, st)); }
        true
    }
    /// The pointer moved with the button held since a press in the composer: the selection runs on to the place under it.
    fn reader_compose_drag(&mut self, p: Point, cx: &Cx) -> bool {
        let scale = self.state.scale120;
        let Some(t) = self.laid.get(compose_text_key()).map(|i| i.inner) else { return false };
        self.reader.open.as_mut().is_some_and(|r| r.compose.drag((p.x - t.x, p.y - t.y), t.w, scale, |s: &str, st: &TextStyle| cx.measure_text(s, st)))
    }
    /// The script's `compose-press DX,DY` (and `compose-move`, `compose-release`): the pointer step at the point DX, DY logical
    /// points from the top left of the composer's text as laid out now.
    pub(in crate::ui) fn script_compose_pointer(&mut self, step: super::PointerStep, (dx, dy): (f64, f64), cx: &mut Cx) -> (usize, u64) {
        let Some(t) = self.laid.get(compose_text_key()).map(|i| i.inner) else { return (0, 0) };
        let k = f64::from(self.state.scale120.max(1)) / 120.0;
        let (x, y) = (f64::from(t.x) / k + dx, f64::from(t.y) / k + dy);
        let ev = match step {
            super::PointerStep::Move => InputEvent::PointerMove { x, y },
            super::PointerStep::Press | super::PointerStep::Release => InputEvent::PointerButton { x, y, button: 0x110, pressed: step == super::PointerStep::Press },
        };
        crate::app::Content::event(self, ev, cx);
        (0, 0)
    }
    /// The pointer moved with the button held since a press in the search field: the selection runs to the place under it.
    fn reader_find_drag(&mut self, p: Point, cx: &Cx) -> bool {
        let Some(pos) = self.find_pos_at(p, cx) else { return false };
        self.reader.ready_mut().is_some_and(|r| r.find_pointer.drag(&mut r.find, pos))
    }
    /// Ctrl+C in the text: its selection goes to the clipboard. True when the reader is ready (the key is the reader's).
    fn reader_copy(&mut self, cx: &mut Cx) -> bool {
        if self.reader.ready().is_none() { return false; }
        if let Some(text) = self.reader.text_selection() { cx.copy(Board::Clipboard, text); }
        true
    }
    /// The script's `reader-select A B`: words A to B of the shown text are selected (and go to the primary selection).
    pub(in crate::ui) fn reader_select(&mut self, first: usize, last: usize, cx: &mut Cx) -> bool {
        if !self.reader.ready_mut().is_some_and(|r| r.select_words(first, last)) { return false; }
        if let Some(text) = self.reader.text_selection() { cx.copy(Board::Primary, text); }
        true
    }
    /// Ctrl+A in the text: everything shown is selected and goes to the primary selection (as a selection made by the
    /// pointer does). True when the reader is ready (the key is the reader's).
    fn reader_select_all(&mut self, cx: &mut Cx) -> bool {
        let Some(ready) = self.reader.ready_mut() else { return false };
        if ready.select_all() && let Some(text) = ready.selected_text() { cx.copy(Board::Primary, text); }
        true
    }
    /// Whether the text the reader's menu (`Target::Reader`) was opened on is still shown.
    pub(in crate::ui) fn reader_menu_holds(&self) -> bool { self.reader.ready().is_some() }
    /// The boxes of the text's selection as laid out on screen now (device pixels of the window, each cut by what shows
    /// it): where a menu over it points (`touch_text.rs`).
    pub(in crate::ui) fn reader_selection_boxes(&self) -> Vec<RectPx> {
        let Some(ready) = self.reader.ready() else { return Vec::new() };
        ready.frame.paras.iter().flat_map(|p| (0..p.chosen.len()).map(move |i| para_key(p.id).child_text("chosen-box").child_number(i as u64)))
            .filter_map(|key| self.laid.get(key)).filter(|i| !i.culled).map(|i| i.rect.intersect(i.clip)).collect()
    }
    /// An item of the text's menu: Copy is Ctrl+C, Select All is Ctrl+A.
    pub(in crate::ui) fn reader_menu_act(&mut self, act: Act, cx: &mut Cx) {
        match act {
            Act::ReaderCopy => { self.reader_copy(cx); }
            Act::ReaderSelectAll if self.reader_select_all(cx) => { self.rebuild(cx); }
            _ => {}
        }
    }
    /// The script's `reader-menu X Y`: the right button at the point (X, Y) of the text (points from its top left corner),
    /// by the pointer's own route.
    pub(in crate::ui) fn script_reader_menu(&mut self, x: f64, y: f64, cx: &mut Cx) -> (usize, u64) {
        let Some(r) = self.laid.get(READER_SCROLL).map(|i| i.rect) else { return (0, 0) };
        let k = f64::from(self.state.scale120) / 120.0;
        let (x, y) = (f64::from(r.x) / k + x, f64::from(r.y) / k + y);
        use crate::wl::input::InputEvent;
        for ev in [InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: 0x111, pressed: true }, InputEvent::PointerButton { x, y, button: 0x111, pressed: false }] {
            crate::app::Content::event(self, ev, cx);
        }
        (0, 0)
    }
    /// The script's `reader-copy`: Ctrl+C in the text.
    pub(in crate::ui) fn reader_copy_script(&mut self, cx: &mut Cx) -> bool { self.reader_keys(Focus::Text); self.reader_copy(cx) }
    /// The script's `compose TEXT`: the composer takes the keyboard and the text is typed at the caret.
    pub(in crate::ui) fn reader_compose_type(&mut self, text: &str) -> bool { self.reader_keys(Focus::Compose); self.reader.compose_type(text) }
    /// Ctrl+Shift+O: what the selected text of the composer (trimmed, `@` and quotes taken off) names is opened; with Alt it
    /// is shown in the file manager (open-path's menu offered these; the reader has no menu of a path) (the old hub's
    /// `composer_chord` and `open_path_text`). Without a selection in the composer that has the keyboard, the selection
    /// of the conversation. Nothing selected, or only blanks: nothing is done. The text is resolved in the project's
    /// folder by the worker of `term::open`; "Nothing to open" comes back as a toast (`take_reader_opened`). True when
    /// a job was given.
    pub(in crate::ui) fn reader_open_path(&mut self, menu: bool) -> bool {
        use crate::term::open::{Job, PathText};
        // The composer's selection while it has the keyboard and a selection; else the selection of the conversation.
        let own = if self.reader_focus() == Some(Focus::Compose) { self.reader.compose_selection() } else { None };
        let Some(selected) = own.or_else(|| self.reader.text_selection()) else { return false };
        let text = selected.trim().trim_start_matches('@').trim_matches('"').trim();
        if text.is_empty() { return false; }
        let text = PathText::plain(text.to_owned());
        self.reader_open_job(if menu { Job::Reveal(text) } else { Job::Open(text) });
        true
    }
    /// Gives `job` (Ctrl+Shift+O, a Ctrl+click on the text) to the worker of `term::open`, which resolves its text in the
    /// folder of the reader's project.
    fn reader_open_job(&mut self, job: crate::term::open::Job) {
        let dir = self.reader.row().and_then(|row| self.model.sessions.iter().find(|s| s.id == row))
            .and_then(|s| self.model.projects.iter().find(|p| p.id == s.project_id)).map(|p| p.dir.clone());
        self.open_text_job(job, dir);
    }
    /// Gives `job` to the window's worker of `term::open` for a text that is not a terminal's (the reader's, the Chat
    /// panel's), resolved in `dir` when it is a folder; "Nothing to open" comes back as a toast (`take_reader_opened`).
    pub(in crate::ui) fn open_text_job(&mut self, job: crate::term::open::Job, dir: Option<std::path::PathBuf>) {
        use crate::term::open::{Opener, Search};
        #[cfg(test)]
        if self.handle.is_none() { self.reader.open_jobs.push(job); return; }
        if self.reader.opener.is_none() { self.reader.opener = self.handle.as_ref().and_then(Opener::new); }
        match &self.reader.opener {
            Some(opener) => opener.start(job, Search { cwd: dir.filter(|d| d.is_dir()), roots: self.settings.roots.clone(), open_at_line: self.settings.open_at_line.clone() }),
            None => eprintln!("rustam: opening a path: the window has no event loop yet"),
        }
    }
    /// The answers of the worker the reader's Ctrl+Shift+O gave its job to: a message goes to the toast.
    pub(in crate::ui) fn take_reader_opened(&mut self, cx: &mut Cx) {
        let answers = self.reader.opener.as_ref().map(crate::term::open::Opener::take).unwrap_or_default();
        for answer in answers {
            if let crate::term::open::Answer::Say(text) = answer { self.toast(text, cx); }
        }
    }
    /// A start the window waited for failed: the owner is told; when it carried a reader's message (`reader`, its row),
    /// that field keeps its text and can send again (another reader's field is not touched).
    pub(in crate::ui) fn reader_start_failed(&mut self, reader: Option<u64>, cx: &mut Cx) {
        if let Some(reader) = reader { self.reader.compose_failed(reader); }
        if let Some(why) = self.state.note.clone() { self.toast_error(why, cx); }
    }
    /// After every layout: the input method stands at the caret of the field that has the keyboard (the composer or the search
    /// field), and is let go when neither has it.
    pub(in crate::ui) fn reader_ime(&mut self, cx: &mut Cx) {
        // The search field keeps the scroll its text is drawn with (`caret::scroll`; 0 without the keyboard: drawn from its
        // start), so that the next layout and a press on it take the text where it is on screen.
        if let Some(px) = super::caret::scroll(&self.root, &self.laid, find_text_key(), self.state.scale120, cx) && let Some(ready) = self.reader.ready_mut() { ready.find.set_scroll(px); }
        let free = self.dialog.is_none() && self.menu.is_none();
        // The caret's place in the field's text as laid out now (`caret::ime_area`): the composer's scrolled with its text.
        let field = match (free, self.reader_focus(), self.reader.open.as_ref()) {
            (true, Some(Focus::Compose), Some(_)) => Some(compose_text_key()),
            (true, Some(Focus::Search), Some(Reader { body: Body::Ready(_), .. })) => Some(find_text_key()),
            _ => None,
        };
        match field.and_then(|key| super::caret::ime_area(&self.root, &self.laid, key, self.state.scale120, cx)) {
            Some(area) => { cx.ime(Some(area)); self.reader.ime_on.set(true); }
            None => if self.reader.ime_on.replace(false) { cx.ime(None); },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::testing::*;
    use crate::ui::menu::{self, Rights};

    /// The reader is one of the window's holders (`Holder::Reader`): its text, its search field and its composer have the
    /// keyboard one at a time and never beside another place. A tab gives it up and gets it back at the part it had: shown
    /// again (a click on its row, the row chosen from another tab), after a dialog. Tab from the project search with no
    /// results goes on to the window's walk, as the old hub's GTK focus went on along its chain from the search entry: the
    /// composer the reader had does not take it.
    #[test]
    fn the_reader_holds_the_keyboard_as_one_place_and_each_tab_gets_it_back_where_it_was() {
        use crate::ui::{Holder, Keyboard, keyboard::tests::one_holder};
        use crate::wl::input::{InputEvent, Modifiers};
        let reader = |f| Keyboard::Has(Holder::Reader(f));
        let (mut ui, mut cx) = rig();
        ui.model.sessions.push(row(3, None, Some("/nowhere/b.jsonl")));
        ui.rebuild(&mut cx);
        open(&mut ui, &mut cx, transcript());
        assert_eq!(one_holder(&ui), reader(Focus::Text), "the chosen reader takes the keyboard at its text");
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "a");
        assert_eq!(one_holder(&ui), reader(Focus::Compose), "a click on the composer");
        let key = |ui: &mut Ui, cx: &mut Cx, keysym: u32, mods: Modifiers| for pressed in [true, false] {
            ui.event(InputEvent::Key { raw: 9, keysym, unshifted: if (0x41..=0x5a).contains(&keysym) { keysym + 0x20 } else { keysym }, base: keysym, keypad: false, text: None, mods, pressed, repeat: false }, cx);
        };
        let ctrl_shift = Modifiers { ctrl: true, shift: true, ..Modifiers::default() };
        key(&mut ui, &mut cx, 0x46, ctrl_shift);
        assert_eq!(one_holder(&ui), Keyboard::Has(Holder::Search), "Ctrl+Shift+F: the project search");
        type_in(&mut ui, &mut cx, "zzqq");
        assert_eq!(ui.search.editor.text(), "zzqq", "a query nothing matches");
        press(&mut ui, &mut cx, 0xff09, false);
        assert_eq!(one_holder(&ui), Keyboard::Has(Holder::Window), "Tab with no results: the window's walk, not the composer");
        type_in(&mut ui, &mut cx, "b");
        assert_eq!(value(&ui), "a", "the walk's keys are not the composer's");
        click_row(&mut ui, &mut cx, 1);
        assert_eq!(one_holder(&ui), reader(Focus::Compose), "its row clicked again: the composer it had");
        chord(&mut ui, &mut cx, 'f', false);
        assert_eq!(one_holder(&ui), reader(Focus::Search), "Ctrl+F: the reader's search field");
        ui.run_act(Act::Rename, Target::Session(1), &mut cx);
        ui.sync_keys(&mut cx);
        assert_eq!(one_holder(&ui), Keyboard::Dialog, "a dialog over it");
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!(one_holder(&ui), reader(Focus::Search), "the dialog closed: the search field again");
        click_row(&mut ui, &mut cx, 3);
        assert_eq!(one_holder(&ui), reader(Focus::Text), "another reader tab: its own text");
        click_row(&mut ui, &mut cx, 2);
        assert!(ui.reader_focus().is_none() && matches!(one_holder(&ui), Keyboard::Has(Holder::Terminal | Holder::Window)), "a terminal tab: no reader holds it");
        click_row(&mut ui, &mut cx, 1);
        assert_eq!(one_holder(&ui), reader(Focus::Search), "tab 1 again: the search field it had");
        click_row(&mut ui, &mut cx, 3);
        assert_eq!(one_holder(&ui), reader(Focus::Text), "tab 3 again: its text");
        key(&mut ui, &mut cx, 0x46, ctrl_shift);
        key(&mut ui, &mut cx, 0xfe20, ctrl_shift);
        assert_eq!((ui.state.selected_session, one_holder(&ui)), (Some(2), Keyboard::Has(Holder::Terminal)), "Ctrl+Shift+Tab from the project search: the terminal tab (the ring's only row)");
        // A row chosen from the search's results while the field has the keyboard: the reader takes it at its part.
        key(&mut ui, &mut cx, 0x46, ctrl_shift);
        ui.run_script(crate::ui::ScriptAction::SelectSession(0), &mut cx);
        assert_eq!((ui.state.selected_session, one_holder(&ui)), (Some(1), reader(Focus::Search)), "the reader tab chosen by the owner takes it at its part");
    }

    #[test]
    fn ctrl_f_escape_and_a_click_move_the_one_focus_and_the_fields_do_not_share_keys() {
        let (mut ui, mut cx, _, _dir) = compose_rig("focus");
        chord(&mut ui, &mut cx, 'f', false);
        assert_eq!(ui.reader_holds(), Focus::Search);
        type_in(&mut ui, &mut cx, "needle");
        assert_eq!((ui.reader.query(), value(&ui).as_str()), (Some("needle"), ""), "the keys went to the search");
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!(ui.reader_holds(), Focus::Text);
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "abc");
        assert_eq!((ui.reader.query(), value(&ui).as_str()), (Some(""), "abc"), "the keys went to the composer, none to the search");
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!((ui.reader_holds(), value(&ui).as_str()), (Focus::Text, "abc"), "Esc in the composer leaves the text in it");
        assert!(!cx.take_quit(), "and does not quit");
        assert_eq!(cx.take_ime(), Some(None), "the input method is let go");
        into_composer(&mut ui, &mut cx);
        chord(&mut ui, &mut cx, 'f', false);
        assert_eq!(ui.reader_holds(), Focus::Search, "Ctrl+F from the composer");
        into_composer(&mut ui, &mut cx);
        let at = centre(&ui, find_key());
        click(&mut ui, &mut cx, at);
        assert_eq!(ui.reader_holds(), Focus::Search, "a click on the search field");
        into_composer(&mut ui, &mut cx);
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        click(&mut ui, &mut cx, (f64::from(scroll.x + 40), f64::from(scroll.y + 40)));
        assert_eq!(ui.reader_holds(), Focus::Text, "a click on the text");
        assert_eq!(value(&ui), "abc");
    }
    /// Esc in Find empties the field and gives the keyboard back to the text; the reader stays where it is. A guard of the
    /// behaviour as it is (no change to Esc came with it): it fails if Esc moved the page or left the field's text.
    #[test]
    fn escape_in_find_empties_the_field_and_hands_back_the_keyboard_without_moving_the_reader() {
        let (mut ui, mut cx, _, _dir) = compose_rig("esc-place");
        chord(&mut ui, &mut cx, 'f', false);
        type_in(&mut ui, &mut cx, "needle");
        let at = top(&ui);
        assert!(at.0 > 900, "the hit is shown: {at:?}");
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!((ui.reader_holds(), ui.reader.query()), (Focus::Text, Some("")));
        assert_eq!(top(&ui), at, "Esc kept the place");
        assert_eq!(ui.state.tree.scroll.get(&READER_SCROLL).map(|o| i64::from(o.y)), Some(ready_of(&ui).pager.offset()), "the tree shows what the pager holds");
    }
    /// The search field is a GTK search entry: the clear icon stands at its right end only while it holds text, the field
    /// keeps its width, and a click on the icon empties the field and the search, the keyboard staying in it and the reader
    /// where it is; the script's `reader-find-clear` is the same click.
    #[test]
    fn the_find_fields_clear_icon_empties_it_and_keeps_the_keyboard_there() {
        let (mut ui, mut cx, _, _dir) = compose_rig("find-clear");
        assert!(ui.laid.get(find_clear_key()).is_none(), "no clear icon while the field is empty");
        let width = ui.laid.get(find_key()).expect("the field").rect.w;
        chord(&mut ui, &mut cx, 'f', false);
        type_in(&mut ui, &mut cx, "needle");
        assert_eq!(ui.laid.get(find_key()).expect("the field").rect.w, width, "the icon does not change the field's width");
        let icon = ui.laid.get(find_clear_key()).expect("the clear icon while the field holds text").rect;
        let field = ui.laid.get(find_key()).unwrap().rect;
        assert!(icon.x + icon.w <= field.x + field.w && icon.x > field.x + field.w / 2, "at the field's right end: {icon:?} in {field:?}");
        let at = top(&ui);
        let point = centre(&ui, find_clear_key());
        click(&mut ui, &mut cx, point);
        assert_eq!((ui.reader_holds(), ui.reader.query()), (Focus::Search, Some("")), "emptied, the keyboard kept");
        assert_eq!(top(&ui), at, "the reader stays where it was");
        assert!(ui.laid.get(find_clear_key()).is_none(), "the icon goes with the text");
        type_in(&mut ui, &mut cx, "needle");
        for step in crate::ui::parse_script("reader-find-clear").unwrap() { ui.run_script(step, &mut cx); }
        assert_eq!(ui.reader.query(), Some(""), "the script's step is the same click");
    }
    /// Page Up and Page Down move the view by what is seen less a line, Up and Down by a line, Home and End to the ends; in the
    /// composer and in the search field the same keys stay the field's.
    #[test]
    fn paging_keys_scroll_the_text_and_stay_the_fields_own_in_the_composer_and_find() {
        let (mut ui, mut cx, _, _dir) = compose_rig("paging");
        let offset = |ui: &Ui| ready_of(ui).pager.offset();
        press(&mut ui, &mut cx, 0xff57, false);
        let end = offset(&ui);
        assert!(end > 1000);
        // The amounts, before the layout measures the paragraphs the move reaches (that refines the heights above and moves the offset).
        let mods = Modifiers::default();
        let (viewport, step) = (i64::from(ready_of(&ui).viewport), |ui: &mut Ui, key: u32| { let r = ui.reader.ready_mut().unwrap(); let was = r.pager.offset(); assert!(r.scroll_key(key, Modifiers::default())); r.pager.offset() - was });
        let (page, line) = (step(&mut ui, 0xff55), step(&mut ui, 0xff52));
        assert!(-page > viewport / 2 && -page < viewport, "a page is the view less a line: {page} of {viewport}");
        assert!(line < 0 && -line < -page / 4, "an arrow is a line: {line}");
        assert_eq!(step(&mut ui, 0xff56), -page);
        assert_eq!(step(&mut ui, 0xff54), -line);
        assert!(!ui.reader.ready_mut().unwrap().scroll_key(0xff55, Modifiers { shift: true, ..mods }) && !ui.reader.ready_mut().unwrap().scroll_key(0x61, mods));
        // By the keyboard: the view moves up and the tree shows it.
        press(&mut ui, &mut cx, 0xff55, false);
        assert!(offset(&ui) < end);
        assert_eq!(ui.state.tree.scroll.get(&READER_SCROLL).map(|o| i64::from(o.y)), Some(offset(&ui)), "the tree shows it");
        press(&mut ui, &mut cx, 0xff56, false);
        press(&mut ui, &mut cx, 0xff52, false);
        assert!(offset(&ui) < end);
        press(&mut ui, &mut cx, 0xff54, false);
        press(&mut ui, &mut cx, 0xff50, false);
        assert_eq!(offset(&ui), 0, "Home");
        press(&mut ui, &mut cx, 0xff57, false);
        assert!(offset(&ui) > 1000, "End");
        chord(&mut ui, &mut cx, '\u{ff50}', false);
        assert_eq!(offset(&ui), 0, "Ctrl+Home");
        // The composer and the search field keep them.
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "ab");
        press(&mut ui, &mut cx, 0xff57, false);
        press(&mut ui, &mut cx, 0xff56, false);
        assert_eq!(offset(&ui), 0, "in the composer the keys do not scroll the text");
        chord(&mut ui, &mut cx, 'f', false);
        press(&mut ui, &mut cx, 0xff56, false);
        press(&mut ui, &mut cx, 0xff57, false);
        assert_eq!((offset(&ui), ui.reader_holds()), (0, Focus::Search), "in Find neither");
    }
    /// A key of the keypad with Num Lock off, pressed through the window's own entry (`Ui::event`).
    fn keypad(ui: &mut Ui, cx: &mut Cx, keysym: u32, shift: bool) {
        let mods = Modifiers { shift, ..Modifiers::default() };
        ui.event(InputEvent::Key { raw: 80, keysym, unshifted: keysym, base: keysym, keypad: true, text: None, mods, pressed: true, repeat: false }, cx);
    }
    /// KP_Next, KP_End and KP_Home (Num Lock off) scroll the text as Page Down, End and Home do; KP_Prior pages up.
    #[test]
    fn keypad_navigation_keys_scroll_the_text_as_the_plain_ones_do() {
        let (mut ui, mut cx, _, _dir) = compose_rig("keypad-scroll");
        let offset = |ui: &Ui| ready_of(ui).pager.offset();
        keypad(&mut ui, &mut cx, 0xff9c, false);
        let end = offset(&ui);
        assert!(end > 1000, "KP_End went to the end: {end}");
        keypad(&mut ui, &mut cx, 0xff9a, false);
        assert!(offset(&ui) < end, "KP_Prior paged up");
        keypad(&mut ui, &mut cx, 0xff9b, false);
        assert!(offset(&ui) > 0, "KP_Next paged down");
        keypad(&mut ui, &mut cx, 0xff95, false);
        assert_eq!(offset(&ui), 0, "KP_Home went to the start");
        keypad(&mut ui, &mut cx, 0xff99, false);
        assert!(offset(&ui) > 0, "KP_Down moved a line");
    }
    /// Enter in the Find field goes to the next hit, Shift+Enter to the previous one, the keypad's Enter the same, through
    /// the window's own entry with the keyboard in the field.
    #[test]
    fn enter_and_keypad_enter_in_the_find_field_step_through_the_hits() {
        let (mut ui, mut cx, _, _dir) = compose_rig("find-enter");
        chord(&mut ui, &mut cx, 'f', false);
        type_in(&mut ui, &mut cx, "needle");
        assert_eq!((ui.reader_holds(), ui.reader.query()), (Focus::Search, Some("needle")));
        let first = ui.reader.current_block();
        assert!(first.is_some());
        press(&mut ui, &mut cx, 0xff0d, false);
        let second = ui.reader.current_block();
        assert_ne!(second, first, "Enter went to the next hit");
        press(&mut ui, &mut cx, 0xff0d, true);
        assert_eq!(ui.reader.current_block(), first, "Shift+Enter went back");
        keypad(&mut ui, &mut cx, 0xff8d, false);
        assert_eq!(ui.reader.current_block(), second, "KP_Enter is Enter");
        keypad(&mut ui, &mut cx, 0xff8d, true);
        assert_eq!(ui.reader.current_block(), first, "Shift+KP_Enter is Shift+Enter");
        assert_eq!(ui.reader_holds(), Focus::Search, "the keyboard stays in the field");
    }
    #[test]
    fn escape_after_the_scripts_search_keeps_the_place_too() {
        let (mut ui, mut cx, _, _dir) = compose_rig("esc-script");
        ui.run_script(ScriptAction::ReaderSearch("needle".into()), &mut cx);
        ui.run_script(ScriptAction::ReaderStep(1), &mut cx);
        let at = top(&ui);
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!(ui.reader.query(), Some(""));
        assert_eq!(top(&ui), at, "Esc kept the place");
    }
    #[test]
    fn the_actions_menu_has_its_six_items_and_show_location_is_the_same_act_as_the_rows() {
        let transcript = crate::ui::test_dir::TestDir::new("k3", "reader-location").file("a.jsonl");
        std::fs::write(&*transcript, "{}\n").unwrap();
        let (mut ui, mut cx, spawned) = file_rig(&Rc::default(), None);
        ui.model.sessions[0].transcript = Some(transcript.to_path_buf());
        let at = centre(&ui, actions_key());
        click(&mut ui, &mut cx, at);
        let open = ui.menu.clone().expect("the menu is open");
        assert!(open.actions && matches!(open.target, menu::Target::Session(1)));
        let labels: Vec<_> = open.items.iter().map(|i| i.label).collect();
        assert_eq!(labels, ["Fork", "Copy reference", "Send reference to current session", "Continue in new session…", "Rename…", "Show location"]);
        assert_eq!((0..16).filter(|k| ui.laid.get(menu::item_key(*k)).is_some()).count(), 6);
        let row_menu = menu::items_of(&ui.model, menu::Target::Session(1), Rights { write: false, delete: false }).unwrap();
        assert!(row_menu.iter().all(|r| r.label != "Fork"), "Fork is the Actions menu's own: the row's menu has none");
        for item in open.items.iter().filter(|i| i.label != "Fork") { assert_eq!(row_menu.iter().find(|r| r.label == item.label), Some(item), "{}", item.label); }
        assert_eq!(open.items[5].act, Some(menu::Act::ShowLocation));
        ui.run_script(ScriptAction::MenuItem(5), &mut cx);
        assert_eq!(*spawned.borrow(), vec![("xdg-open".to_string(), vec![transcript.parent().unwrap().display().to_string()])], "the act of the row menu's item");
        assert!(ui.menu.is_none());
        // The dimming rules are the row menu's: a row without a conversation id cannot be forked.
        ui.model.sessions[0].claude = None;
        let items = menu::actions_of(&ui.model, 1, Rights { write: false, delete: false }).unwrap();
        assert!(items[0].act.is_none() && items[1].act.is_none() && items[4].act.is_some() && items[5].act.is_some());
        ui.run_script(ScriptAction::ReaderActions, &mut cx);
        assert!(ui.menu.as_ref().is_some_and(|m| m.items[0].act.is_none()), "the open menu follows the model");
    }

    // ---- Ctrl+Shift+O, the text's menu ----
    fn open_chord(ui: &mut Ui, cx: &mut Cx, alt: bool) {
        let mods = crate::wl::input::Modifiers { ctrl: true, shift: true, alt, ..Default::default() };
        ui.event(InputEvent::Key { raw: 9, keysym: 'O' as u32, unshifted: 'o' as u32, base: 'o' as u32, keypad: false, text: None, mods, pressed: true, repeat: false }, cx);
    }
    #[test]
    fn ctrl_shift_o_opens_the_selected_text_and_alt_shows_it_in_the_file_manager() {
        use crate::term::open::{Job, PathText};
        let (mut ui, mut cx, spawned) = file_rig(&Rc::default(), None);
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "  @\"/tmp/a b.txt\"  ");
        open_chord(&mut ui, &mut cx, false);
        assert!(ui.reader.open_jobs.is_empty(), "nothing selected: nothing asked");
        chord(&mut ui, &mut cx, 'a', true);
        open_chord(&mut ui, &mut cx, false);
        open_chord(&mut ui, &mut cx, true);
        let text = PathText::plain("/tmp/a b.txt".into());
        assert_eq!(std::mem::take(&mut ui.reader.open_jobs), [Job::Open(text.clone()), Job::Reveal(text)]);
        assert!(spawned.borrow().is_empty(), "no helper program is started");
        assert_eq!(value(&ui), "  @\"/tmp/a b.txt\"  ", "the chord does not edit the text");
        type_in(&mut ui, &mut cx, "   ");
        chord(&mut ui, &mut cx, 'a', true);
        open_chord(&mut ui, &mut cx, false);
        assert!(ui.reader.open_jobs.is_empty(), "only blanks selected: nothing asked");
    }
    /// The right button on the text opens its menu: Copy (dimmed without a selection) puts the selection on the clipboard,
    /// Select All selects all of it; the menu goes with the text.
    #[test]
    fn the_right_button_on_the_text_gives_copy_and_select_all() {
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), None);
        ui.reader.sync(None);
        ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
        assert!(ui.reader.finish(1, Ok(transcript())));
        ui.rebuild(&mut cx);
        let menu = |ui: &Ui| ui.menu.as_ref().map(|m| (m.target, m.items.iter().map(|i| (i.label, i.act)).collect::<Vec<_>>()));
        ui.run_script(ScriptAction::ReaderMenu(20.0, 20.0), &mut cx);
        assert_eq!(menu(&ui), Some((Target::Reader, vec![("Copy", None), ("Select All", Some(Act::ReaderSelectAll))])), "nothing selected: Copy is dimmed");
        ui.run_script(ScriptAction::MenuClose, &mut cx);
        ui.run_script(ScriptAction::ReaderSelect(1, 1), &mut cx);
        let word = chosen_text(&ui).unwrap();
        cx.take_copies();
        ui.run_script(ScriptAction::ReaderMenu(20.0, 20.0), &mut cx);
        assert_eq!(menu(&ui).map(|m| m.1[0]), Some(("Copy", Some(Act::ReaderCopy))));
        assert_eq!(chosen_text(&ui).as_deref(), Some(word.as_str()), "the right button keeps the selection");
        ui.run_script(ScriptAction::MenuItem(0), &mut cx);
        assert!(ui.menu.is_none());
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, word)]);
        ui.run_script(ScriptAction::ReaderMenu(20.0, 20.0), &mut cx);
        ui.run_script(ScriptAction::MenuItem(1), &mut cx);
        assert!(chosen_text(&ui).is_some_and(|t| t.contains("message 0") && t.contains("message 1")), "{:?}", chosen_text(&ui));
        // The menu goes with the text.
        ui.run_script(ScriptAction::ReaderMenu(20.0, 20.0), &mut cx);
        assert!(ui.menu.is_some());
        ui.reader.sync(None);
        ui.rebuild(&mut cx);
        assert!(ui.menu.is_none());
        assert!(matches!(crate::ui::parse_script("reader-menu 5 6").unwrap().as_slice(), [ScriptAction::ReaderMenu(5.0, 6.0)]));
    }
    #[test]
    fn ctrl_shift_o_takes_the_selection_of_the_conversation_when_the_composer_has_none() {
        use crate::term::open::{Job, PathText};
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), None);
        let mut t = transcript();
        t.blocks[1].text = "see /tmp/x.txt".into();
        ui.reader.sync(None);
        ui.reader.sync(Some((1, Path::new("/nowhere/a.jsonl"))));
        assert!(ui.reader.finish(1, Ok(t)));
        ui.rebuild(&mut cx);
        ui.run_script(ScriptAction::ReaderSelect(6, 6), &mut cx);
        assert_eq!(chosen_text(&ui).as_deref(), Some("/tmp/x.txt"));
        open_chord(&mut ui, &mut cx, false);
        into_composer(&mut ui, &mut cx);
        type_in(&mut ui, &mut cx, "@/tmp/own");
        open_chord(&mut ui, &mut cx, true);
        chord(&mut ui, &mut cx, 'a', true);
        open_chord(&mut ui, &mut cx, false);
        let text = |t: &str| PathText::plain(t.into());
        assert_eq!(ui.reader.open_jobs, [Job::Open(text("/tmp/x.txt")), Job::Reveal(text("/tmp/x.txt")), Job::Open(text("/tmp/own"))],
            "the conversation's selection, also from the composer without its own; the composer's when it has one");
    }
    /// Shift is followed in one place of the window (`FieldMouse`, before anything takes an event): a Shift+press on the
    /// reader's text carries the selection with the Shift that owner knows; the reader keeps no copy of its own.
    #[test]
    fn a_shift_press_on_the_text_reads_the_windows_one_shift() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        let on_screen: Vec<u64> = ui.reader.paragraphs().into_iter().filter(|id| ui.laid.get(para_key(*id)).is_some_and(|i| i.rect.y >= scroll.y && i.rect.bottom() <= scroll.bottom())).collect();
        let at = |ui: &Ui, id: u64| centre(ui, para_key(id).child_text("text"));
        let (from, to, last) = (at(&ui, on_screen[0]), at(&ui, on_screen[1]), at(&ui, on_screen[2]));
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerMove { x: to.0, y: to.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: to.0, y: to.1, button: 0x110, pressed: false }, &mut cx);
        let two = chosen_text(&ui).expect("the drag selected");
        // Only the window's owner of Shift hears of it.
        assert!(!ui.field_mouse_event(&InputEvent::Modifiers(Modifiers { shift: true, ..Modifiers::default() }), &mut cx));
        click(&mut ui, &mut cx, last);
        let three = chosen_text(&ui).expect("the Shift+press carries the selection");
        let tail = full_of(&ready_of(&ui).blocks[on_screen[2] as usize]);
        assert_eq!(three, format!("{two}\n\n{tail}"), "the selection runs on to the end of the third paragraph");
    }
    /// A click with Ctrl on a path in the text asks the worker of `term::open` to open the word under it, as Ctrl+click
    /// in the terminal does; a click without Ctrl only clicks, and a drag with Ctrl selects and opens nothing.
    #[test]
    fn a_ctrl_click_on_a_path_in_the_text_opens_it_and_a_plain_click_or_a_ctrl_drag_does_not() {
        use crate::term::open::{Job, PathText};
        let (mut ui, mut cx) = rig();
        let mut t = transcript();
        // The reader opens at the conversation's end.
        if let Some(last) = t.blocks.last_mut() { last.text = "/tmp/x.txt".into(); }
        open(&mut ui, &mut cx, t);
        let shown: Vec<(u64, String)> = ui.reader.paragraphs().into_iter().map(|id| (id, full_of(&ready_of(&ui).blocks[id as usize]))).collect();
        let id = shown.iter().find(|(_, text)| text.contains("/tmp/x.txt")).unwrap_or_else(|| panic!("the path's paragraph: {shown:?}")).0;
        let text = ui.laid.get(para_key(id).child_text("text")).unwrap().rect;
        // The path is the paragraph's last line, after its label.
        let on_path = (f64::from(text.x + 12), f64::from(text.bottom() - 4));
        let ctrl = |ui: &mut Ui, cx: &mut Cx, ctrl: bool| ui.event(InputEvent::Modifiers(Modifiers { ctrl, ..Modifiers::default() }), cx);
        click(&mut ui, &mut cx, on_path);
        assert!(ui.reader.open_jobs.is_empty(), "a click without Ctrl opens nothing");
        ctrl(&mut ui, &mut cx, true);
        cx.set_now(cx.now() + std::time::Duration::from_secs(1));
        click(&mut ui, &mut cx, on_path);
        assert_eq!(std::mem::take(&mut ui.reader.open_jobs), [Job::Open(PathText::plain("/tmp/x.txt".into()))]);
        assert!(chosen_text(&ui).is_none(), "the click selected nothing");
        // A drag with Ctrl selects, as one without.
        cx.set_now(cx.now() + std::time::Duration::from_secs(1));
        // (The rig measures no letters: the drag goes to the paragraph before.)
        let (from, to) = (on_path, centre(&ui, para_key(shown[shown.len() - 2].0).child_text("text")));
        ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: from.0, y: from.1, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerMove { x: to.0, y: to.1 }, &mut cx);
        ui.event(InputEvent::PointerButton { x: to.0, y: to.1, button: 0x110, pressed: false }, &mut cx);
        assert!(chosen_text(&ui).is_some_and(|t| !t.is_empty()), "the drag selected");
        assert!(ui.reader.open_jobs.is_empty(), "a drag with Ctrl opens nothing");
    }
}
