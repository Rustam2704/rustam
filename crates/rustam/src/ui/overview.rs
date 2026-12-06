//! The overview page of a project: what the work area shows when the "Overview" row is selected.
//!
//! Who owns what:
//! - what the page shows (title, pinned, archived, summary, key files): the model, i.e. the registry's file. The page
//!   keeps no copy of it: a write goes to the registry and the page changes when the window's watch brings the new
//!   model;
//! - the right to write and the registry open for writing: the window's one owner, `Ui.registry` (`registry.rs`); this
//!   page is one of its writers. With no right every control of the registry is dimmed and one line says why;
//! - the field being edited (the title or the summary): `Ui.overview.edit`, one field. Its editor holds the text while
//!   the field has the keyboard (`Ui::keys` is `Holder::Overview`, `keyboard.rs`), so a new model does not touch it. The field is left (and saved) by Enter (title),
//!   a click elsewhere, another selection or the window losing the keyboard; Esc leaves the title as it was.
//!   Saving is an event of leaving: nothing waits on a timer.
//! - the summaries Claude is writing: `Ui.overview.summaries`, the one list of the folders whose generator runs. A folder
//!   enters it when its generator starts (`Ui::generate_summary`) and leaves it when the result comes back as an event
//!   of the loop (`Ui::summary_done`), whatever page is shown then. The button of a folder in the list is dimmed.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Instant;
use calloop::{LoopHandle, channel};
use rustam_data::store::{SUMMARY_GAP, summary};
use rustam_edit::{Editor, Move, Pos};
use rustam_tree::{Align, AxisRule, Caret, Color, Edges, Fills, Flex, ImageSpec, Key, Kind, Leaf, Node, ScrollAxis, ScrollSpec, SizeRule, Span, Stroke, TextSpec, Wrap};
use unicode_segmentation::UnicodeSegmentation;
use super::Ui;
use super::menu::Target;
use super::model::ProjectRow;
use super::reader::{EDGE_STEP, ViewPointer, view_spot};
use super::view::dimmed;
use super::widgets::{fill, fixed, panel, text, text_button};
use crate::app::{Board, Cx, Pasted};
use crate::i18n::{tr, tr_key, tr_known, trf};
use crate::wl::Win;
use crate::wl::input::{InputEvent, Modifiers};

/// The room kept between the caret's line and the page's edge when the page scrolls to the caret, logical points.
const CARET_MARGIN: f32 = 4.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field { Title, Summary }
/// The field that has the keyboard: whose project, the editor and the text the field started with; `pointer`: the left button
/// in the summary (a text view's, `reader::ViewPointer`; the title's is the window's one-line fields', `field_mouse.rs`). It
/// goes with the field: a field left while the button is held leaves no press behind. `edge`: while the pointer held in the
/// summary is out of the page and the page did scroll, the pointer's last point and the moment of the next step
/// (`Ui::overview_edge`); it goes with the field and with the press.
pub struct Edit { field: Field, project: PathBuf, editor: Editor, base: String, pointer: ViewPointer, edge: Option<(rustam_tree::Point, Instant)> }

#[derive(Default)]
pub struct Overview { edit: Option<Edit>, pub summaries: Summaries }
#[cfg(test)]
impl Overview {
    /// A field of the overview is being edited.
    pub(super) fn editing(&self) -> bool { self.edit.is_some() }
}

/// A generated summary as it comes back: the project's folder and Claude's text, or why there is none.
pub type Generated = (PathBuf, Result<String, String>);
/// Starts the generator of the summary of a folder with the given `claude`; the result goes back on the sender (none
/// before the window joins its loop). An error is a start that did not happen. A test puts its own.
/// The start of a generator: the claude to run, the prompt it is asked (the settings' `prompts.summary`), the folder.
pub type Starter = Box<dyn FnMut(&str, &str, &Path, Option<&channel::Sender<Generated>>) -> Result<(), String>>;

/// Who asked for the summary that is being written: the owner with the page's "Regenerate with Claude", or the batch
/// "Generate missing summaries". The result is written by the asker's rule (the owner's text is kept under what he asked
/// for; the batch replaces), whoever waits for it meanwhile.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Asked { Owner, Batch }
/// The summaries Claude is writing: the folders whose generator runs (each with who asked) and the way their results come
/// to the loop.
pub struct Summaries {
    running: Vec<(PathBuf, Asked)>,
    inbox: Rc<RefCell<VecDeque<Generated>>>,
    tx: Option<channel::Sender<Generated>>,
    pub start: Starter,
}
impl Summaries {
    /// Whether a generator runs for any folder (its result lives only in this window until it is written).
    pub fn any_running(&self) -> bool { !self.running.is_empty() }
}
impl Default for Summaries {
    fn default() -> Self { Self { running: Vec::new(), inbox: Rc::default(), tx: None, start: Box::new(spawn_generator) } }
}
/// The old hub's generator (`claude -p` in the folder, at most 120 s) on a worker thread that ends with it.
fn spawn_generator(binary: &str, prompt: &str, dir: &Path, tx: Option<&channel::Sender<Generated>>) -> Result<(), String> {
    let tx = tx.ok_or_else(|| tr("Summary worker stopped").into_owned())?.clone();
    let (binary, prompt, dir) = (binary.to_owned(), prompt.to_owned(), dir.to_path_buf());
    std::thread::Builder::new().name("rustam-summary".into()).spawn(move || {
        let result = std::panic::catch_unwind(|| summary::generate(&binary, &prompt, &dir)).unwrap_or_else(|_| Err(tr_key("Summary worker stopped").into()));
        let _ = tx.send((dir, result));
    }).map(drop).map_err(|e| trf("Summary worker stopped: {0}", &[&e]))
}
impl Summaries {
    /// Join the window's loop: a finished generation lands in the inbox and wakes the loop.
    pub fn attach(&mut self, handle: &LoopHandle<'static, Win>) {
        let (tx, rx) = channel::channel();
        let inbox = self.inbox.clone();
        if let Err(error) = handle.insert_source(rx, move |event, _, _| { if let channel::Event::Msg(done) = event { inbox.borrow_mut().push_back(done); } }) {
            eprintln!("rustam: summary channel: {error}");
            return;
        }
        self.tx = Some(tx);
    }
    /// Whether Claude is writing the summary of `dir` now.
    pub fn is_running(&self, dir: &Path) -> bool { self.running.iter().any(|(d, _)| d == dir) }
    /// Start the generator for `dir`, asked by `by`. False when it runs for that folder already (nothing more is started,
    /// and the one who asked first stays its asker).
    fn begin(&mut self, binary: &str, prompt: &str, dir: &Path, by: Asked) -> Result<bool, String> {
        if self.is_running(dir) { return Ok(false); }
        (self.start)(binary, prompt, dir, self.tx.as_ref())?;
        self.running.push((dir.to_path_buf(), by));
        Ok(true)
    }
    /// The result of `dir` came: the folder leaves the list. Who asked for it; none when it was not waited for.
    fn end(&mut self, dir: &Path) -> Option<Asked> {
        let at = self.running.iter().position(|(d, _)| d == dir)?;
        Some(self.running.remove(at).1)
    }
    fn take(&mut self) -> Vec<Generated> { self.inbox.borrow_mut().drain(..).collect() }
}

pub fn title_key() -> Key { Key::from_text("ov-title") }
pub fn summary_key() -> Key { Key::from_text("ov-summary") }
pub fn pin_key() -> Key { Key::from_text("ov-pin") }
pub fn archive_key() -> Key { Key::from_text("ov-archive") }
pub fn path_key() -> Key { Key::from_text("ov-path") }
pub fn folder_key() -> Key { Key::from_text("ov-folder") }
pub fn new_key() -> Key { Key::from_text("ov-new-session") }
pub fn off_key() -> Key { Key::from_text("ov-off") }
pub fn regenerate_key() -> Key { Key::from_text("ov-regenerate") }
pub fn reference_key() -> Key { Key::from_text("ov-reference") }
pub fn send_key() -> Key { Key::from_text("ov-send") }
pub fn delete_key() -> Key { Key::from_text("ov-delete") }
pub fn file_key(i: usize) -> Key { Key::from_text("ov-file").child_number(i as u64) }
fn field_key(field: Field) -> Key { match field { Field::Title => title_key(), Field::Summary => summary_key() } }

fn byte_of(line: &str, col: usize) -> usize { line.grapheme_indices(true).nth(col).map_or(line.len(), |(i, _)| i) }
/// The place of `pos` in the lines joined by newlines.
pub(super) fn offset(lines: &[String], pos: Pos) -> usize {
    if lines.is_empty() { return 0; }
    let line = pos.line.min(lines.len() - 1);
    lines[..line].iter().map(|l| l.len() + 1).sum::<usize>() + byte_of(&lines[line], pos.col)
}
fn first_line(text: &str) -> &str { text.split(['\r', '\n']).next().unwrap_or("") }

/// The editor's text as spans (the selected text a span of its own, the input method's preview at the caret) and its caret
/// (`TextSpec::caret`: after the preview; drawn as a line over the text that takes no room, `caret.rs`). The selected spans
/// are named in `Caret::selection` and drawn on boxes of the selection's ground from the same layout (GTK's `selection`).
fn edit_spans(editor: &Editor, size: f32) -> (Vec<Span>, Option<Caret>) { let (spans, caret) = edit_spans_with(editor, size, rustam_style::Role::Accent.color()); (spans, Some(caret)) }
/// The same with the colour of the caret's line given (clear: the field has no keyboard and shows no caret). A field with the
/// keyboard keeps its caret in view from the editor's scroll (`Caret::scroll`; a one-line field scrolls, a wrapped one does not
/// use it); one without shows its text from the start, shortened as before.
pub(super) fn edit_spans_with(editor: &Editor, size: f32, caret_color: Color) -> (Vec<Span>, Caret) {
    edit_spans_in(editor, 0..=editor.lines().len().saturating_sub(1), size, caret_color)
}
/// `edit_spans_with` for the editor's lines `shown` only (a field of lines draws the lines in its view, `lines.rs`): the
/// selection within them; the caret and the preview when the caret's line is one of them, else a caret of no colour after
/// the last (the selection's boxes still come with it).
pub(super) fn edit_spans_in(editor: &Editor, shown: std::ops::RangeInclusive<usize>, size: f32, caret_color: Color) -> (Vec<Span>, Caret) {
    let (first, last) = (*shown.start(), (*shown.end()).min(editor.lines().len().saturating_sub(1)));
    let lines = &editor.lines()[first.min(last)..=last];
    let full = lines.join("\n");
    // A place of the editor as a byte of the shown text (a place before the shown lines is their start, after them their end).
    let at = |p: Pos| if p.line < first { 0 } else if p.line > last { full.len() } else { offset(lines, Pos { line: p.line - first, col: p.col }).min(full.len()) };
    let caret_shown = shown.contains(&editor.caret().line);
    let lit = caret_color.a > 0;
    let caret_color = if caret_shown { caret_color } else { super::reader::CLEAR };
    let scroll = (caret_color.a > 0).then(|| editor.scroll());
    let caret = if caret_shown { at(editor.caret()) } else { full.len() };
    let selection = editor.selection().map(|(a, b)| (at(a), at(b))).filter(|(a, b)| b > a);
    let span = |text: &str, color: Color| Span { text: text.to_string(), color, size, weight: 400, italic: false, image: None, family: None };
    let mut cuts = vec![0, full.len(), caret];
    if let Some((a, b)) = selection { cuts.extend([a, b]); }
    cuts.sort_unstable(); cuts.dedup();
    let mut out = Vec::new();
    let mut placed = None;
    // The preview, and the caret at the start of what follows it.
    let put_caret = |out: &mut Vec<Span>| {
        if let Some((preview, _)) = editor.preedit().filter(|_| caret_shown) { out.push(span(preview, rustam_style::Role::Accent.color())); }
        Caret { span: out.len(), at: 0, color: caret_color, size, scroll, selection: None }
    };
    // The selected spans: one cut piece, the preview never inside it (an edit with a preview has no selection).
    let mut selected_spans = None;
    for w in cuts.windows(2) {
        let (a, b) = (w[0], w[1]);
        if a == caret && placed.is_none() { placed = Some(put_caret(&mut out)); }
        if selection.is_some_and(|(s, t)| a >= s && b <= t) { selected_spans = Some((out.len(), out.len() + 1)); }
        out.push(span(&full[a..b], rustam_style::Role::Text.color()));
    }
    let mut caret = match placed { Some(c) => c, None => put_caret(&mut out) };
    let ground = if lit { rustam_style::Role::TextSelection.color() } else { rustam_style::Role::TextSelectionUnfocused.color() };
    caret.selection = selected_spans.map(|(from, to)| (from, to, ground));
    (out, caret)
}

fn wrapped(key: Key, value: impl Into<String>, color: Color, size: f32) -> Node {
    let mut n = text(key, value, color, size, false);
    if let Kind::Leaf(Leaf::Text(spec)) = &mut n.kind { spec.wrap = true; }
    n.size.w = fill();
    n
}
fn label(key: &str, value: &str) -> Node { text(Key::from_text(key), value, rustam_style::Role::TextMuted.color(), 12.0, false) }
/// A button of the page; `off`: why it is dimmed now (`None`: it works). A dimmed button says that reason as its tooltip,
/// so the pointer on it tells what the line under the title (or the menu's item, when clicked) tells.
fn button(key: Key, value: &str, on: bool, off: Option<&str>) -> Node {
    let mut n = text_button(key, value);
    n.size.w = fixed(28.0 + value.chars().count() as f32 * 7.5); n.size.h = fixed(34.0);
    // The old hub's label of a button ends in "…" when the button is narrower than it (`project_page.rs:105-108`): a
    // flow narrows a button wider than its line (`flow`). The owner's word of 25.11: cut with "…", as the old hub.
    // The label is as wide as its text and stands in the middle of the button (the owner's word of 6.12: the width as it
    // is, the label in the middle): a label that fills the button put all the room left over to its right. Narrower than
    // the text, the label gives up its width and ends in "…" (`linear_lengths` shrinks a content text with an ellipsis).
    if let Some(label) = n.children.first_mut() && let Kind::Leaf(Leaf::Text(spec)) = &mut label.kind { spec.ellipsis = true; label.size.w = rustam_tree::AxisRule::new(rustam_tree::SizeRule::Content); }
    n.flex.justify = rustam_tree::Justify::Center; n.style.padding.right = n.style.padding.left;
    n.style.fill = Some(Fills { normal: if on { rustam_style::Role::Selected.color() } else { rustam_style::Role::Choice.color() }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
    n.behave.selected = on;
    match off {
        None => n,
        Some(why) => { let mut n = dimmed(n); n.behave.tooltip = Some(tr_known(why).into_owned()); n }
    }
}
/// An icon alone on a flat button (the old hub's `add_css_class("flat")` with an icon child): no box until the pointer
/// is on it; `w` wide, as tall as the page's buttons, the icon `side` square in the middle; `tip` its tooltip, or the
/// reason it is dimmed (`off`).
fn flat_icon(key: Key, name: &str, glyph: &str, w: f32, side: f32, tip: &str, off: Option<&str>) -> Node {
    let mut n = super::theme_icons::with_symbol(button(key, glyph, false, off), name);
    n.size.w = fixed(w);
    if let Some(fills) = &mut n.style.fill { fills.normal = Color { a: 0, ..fills.normal }; }
    for child in &mut n.children { if matches!(child.kind, Kind::Leaf(Leaf::Image(_))) { child.size.w = fixed(side); child.size.h = fixed(side); } }
    if off.is_none() { n.behave.tooltip = Some(tip.into()); }
    n
}
/// The colour of the icon of an icon button.
fn tint_icon(n: &mut Node, color: Color) {
    for child in &mut n.children { if let Kind::Leaf(Leaf::Image(spec)) = &mut child.kind { spec.tint = Some(color); } }
}
/// The old hub's "Pin" (`project_page.rs:307-315`): a toggle with the nail of the pinned section, 31 px, in its own
/// colours, at 45 % while the project is not pinned; its tooltip says what a click does ("Pin" / "Unpin").
/// GTK's button around the pin's 31 px image: 5 px above and below (10 px at the sides).
const PIN_H: f32 = 41.0;
/// The room at each side of the project's path inside its hover plate. The page's column starts this much to the left of
/// its text and every other row is inset by the same, so the path's text lines up with the project's badge above it.
const PATH_PLATE_PAD: f32 = 4.0;
/// The width of the trash beside the title and of "Open folder" under it: one width, so the two icons stand on one line
/// down the page's right edge (the folder's was 40 and stood 3 px left of the trash, the owner's word of 6.12).
const TRASH_W: f32 = 34.0;
/// The space between the path, the room left over and "Open folder" in the path's row.
const PATH_ROW_GAP: f32 = 8.0;
fn pin_button(pinned: bool, off: Option<&str>) -> Node {
    let mut n = super::theme_icons::with_symbol(button(pin_key(), "⚲", pinned, off), super::theme_icons::PIN);
    n.size.w = fixed(51.0); n.size.h = fixed(PIN_H);
    for child in &mut n.children {
        if let Kind::Leaf(Leaf::Image(spec)) = &mut child.kind {
            child.size.w = fixed(31.0); child.size.h = fixed(31.0);
            let base = spec.tint.unwrap_or(rustam_style::Role::Text.color());
            spec.tint = Some(Color { a: if pinned { 255 } else { 115 }, ..base });
        }
    }
    if off.is_none() { n.behave.tooltip = Some(if pinned { tr("Unpin") } else { tr("Pin") }.into_owned()); }
    n
}
/// Why a project with no folder cannot do what needs one (the reference's own words, `conversation.rs`).
const NO_FOLDER: &str = tr_key("the project has no folder");
fn row(key: &str, gap: f32) -> Node {
    let mut n = Node::new(Key::from_text(key), Kind::Row);
    n.size.w = fill();
    n.flex = Flex { gap, align: Align::Center, ..Flex::default() };
    n
}
/// A row of buttons as the old hub's `action_row` (`project_page.rs:122`, a `GtkFlowBox`): the buttons keep their widths
/// and go on to the next line when the work area is too narrow for them; one wider than the line is narrowed to it and
/// its label ends in "…". Never cut at the edge.
fn flow(key: &str, gap: f32) -> Node {
    let mut n = row(key, gap);
    n.flex.wrap = Some(Wrap { cell_w: 0.0, columns: 0, own_widths: true, whole: false });
    n
}
/// A box that holds text: the title field and the summary field.
fn framed(key: Key, (spans, caret): (Vec<Span>, Option<Caret>), wrap: bool, focused: bool, enabled: bool) -> Node {
    let mut n = Node::new(key, Kind::Col);
    n.size.w = fill();
    n.style.radius = 6.0;
    n.style.padding = Edges { left: 10.0, top: 8.0, right: 10.0, bottom: 8.0 };
    n.style.fill = Some(Fills { normal: rustam_style::Role::Panel.color(), hover: None, pressed: None, disabled: None, selected: None });
    // The title being edited is the old hub's GtkEntry: with the keyboard, libadwaita's `entry:focus-within` outline (2 px,
    // the accent at 50 %, inside the edge — `FOCUS_RING`). The summary's frame keeps its own accent edge.
    let edge = match (focused, wrap) { (true, false) => super::widgets::focus_ring(), (true, true) => Stroke { color: rustam_style::Role::Accent.color(), width: 2.0 }, (false, _) => Stroke { color: rustam_style::Role::Edge.color(), width: 1.0 } };
    n.style.stroke = Some(edge);
    n.behave.click = enabled && !focused; n.behave.hover = n.behave.click;
    // A stop of the window's Tab walk that takes the keyboard when the walk reaches it (the old hub's entry and text view
    // are focusable): the walk goes into the field and, from it, on.
    n.behave.tab_stop = enabled; n.behave.takes_keys = enabled && !focused;
    // the old hub's entry (the title being edited) and text view (the summary): the text bar, editable or not
    n.behave.cursor = rustam_tree::Cursor::Text;
    let mut body = Node::new(key.child_text("text"), Kind::Leaf(Leaf::Text(TextSpec { spans, wrap, ellipsis: !wrap, caret, ..TextSpec::default() })));
    body.size.w = fill();
    n.children.push(body);
    n
}

/// The page of `project`; `off`: why the registry may not be written (the registry's owner says it).
pub fn page(p: &ProjectRow, ov: &Overview, off: Option<&str>, delete_off: Option<&str>) -> Node {
    let writable = off.is_none();
    let editing = |field: Field| ov.edit.as_ref().filter(|e| e.field == field && e.project == p.dir);
    let mut col = Node::new(Key::from_text("overview-content"), Kind::Col);
    col.size.w = fill();
    col.style.padding = Edges { left: 32.0 - PATH_PLATE_PAD, top: 24.0, right: 24.0, bottom: 20.0 };
    col.flex = Flex { gap: 12.0, align: Align::Stretch, ..Flex::default() };

    let mut head = row("ov-head", 12.0);
    // At least the badge's height; taller when the buttons beside the title go on to more lines (a narrow work area).
    head.size.h = AxisRule { rule: SizeRule::Content, min: Some(48.0), max: None };
    let mut icon = Node::new(Key::from_text("ov-icon"), Kind::Leaf(Leaf::Image(ImageSpec { source: super::icons::source(&p.name, p.icon.as_deref()), tint: None, round: true })));
    icon.size.w = fixed(48.0); icon.size.h = fixed(48.0);
    head.children.push(icon);
    let title = match editing(Field::Title) {
        Some(e) => framed(title_key(), edit_spans(&e.editor, 18.0), false, true, true),
        None => {
            let mut title = text(title_key(), p.name.as_str(), rustam_style::Role::Text.color(), 22.0, true);
            if writable { title.behave.click = true; title.behave.hover = true; title.behave.cursor = rustam_tree::Cursor::Arrow; }
            title
        }
    };
    // The title gives up its room first: in a clip it asks the row for no least width (a bare name stays at its first
    // letters and "…"), so in a narrow work area the buttons beside it keep theirs and none passes the window's edge.
    let mut title_clip = Node::new(Key::from_text("ov-title-clip"), Kind::Clip);
    title_clip.size.w = fill();
    title_clip.children.push(title);
    head.children.push(title_clip);
    // The old hub's `project_controls` (a flow of Pin, Archive and the trash beside the title, `project_page.rs:304-323`).
    let mut controls = flow("ov-controls", 12.0);
    controls.children.push(pin_button(p.pinned, off));
    controls.children.push(button(archive_key(), &if p.archived { tr("Unarchive") } else { tr("Archive") }, p.archived, off));
    // "Delete" (`delete.rs`): without the right to delete it is dimmed, says why and still takes the click, to say why.
    // The old hub's button is the theme's `user-trash-symbolic` alone on a flat button, red (`destructive-action`;
    // dimmed it is grey, `style.css:103`), with its tooltip (`project_page.rs:320-323`).
    let mut delete = flat_icon(delete_key(), "user-trash-symbolic", "✕", TRASH_W, super::theme_icons::SIZE, &tr("Move the project folder to the Trash and its session history to the hub trash"), delete_off);
    if delete_off.is_some() { delete.behave.disabled = false; delete.behave.click = true; } else { tint_icon(&mut delete, rustam_style::Role::Danger.color()); }
    controls.children.push(delete);
    // A line of a GTK flow box is as tall as its tallest child and the others fill it: Archive and the trash are as tall
    // as the pin.
    for button in &mut controls.children { button.size.h = fixed(PIN_H); }
    // The buttons take one line of theirs and the title the rest (its name ends in "…"). Narrower than that, the title
    // gives up its room first (as before) and then the buttons, which go on to more lines (their labels end in "…",
    // so the tree may narrow them).
    controls.size.w = AxisRule::new(SizeRule::Content);
    head.children.push(controls);
    col.children.push(head);
    if let Some(phrase) = off { col.children.push(wrapped(off_key(), tr_known(phrase), rustam_style::Role::Warn.color(), 12.0)); }

    // The row's gaps are nodes of their own (`room`): the plate's padding at the path's right is part of the 8 px between the
    // path and what follows, so the text is cut where it was cut before the plate and not `PATH_PLATE_PAD` earlier.
    let room = |name: &str, w: f32| { let mut n = Node::new(Key::from_text(name), Kind::Row); n.size.w = fixed(w); n };
    let mut place = row("ov-place", 0.0);
    let mut path = text(path_key(), p.path.as_str(), rustam_style::Role::Accent.color(), 13.0, true);
    // The path takes the click (it copies itself), so under the pointer it gets the faint plate of a flat row; the plate
    // hugs the text (the room left over is the spacer's) and its padding is the page's `PATH_PLATE_PAD`, which the page's
    // other rows are inset by, so the text stays where it stood. The cursor is the arrow as on the page's other clickable
    // texts (the title, the rows).
    path.size.w = AxisRule::new(SizeRule::Content);
    path.style.padding = Edges { left: PATH_PLATE_PAD, top: 1.0, right: PATH_PLATE_PAD, bottom: 1.0 };
    path.style.radius = 4.0;
    path.style.fill = Some(Fills { normal: super::reader::CLEAR, hover: Some(rustam_style::Role::RowHover.color()), pressed: Some(rustam_style::Role::RowPressed.color()), disabled: None, selected: None });
    path.behave.click = true; path.behave.hover = true; path.behave.cursor = rustam_tree::Cursor::Arrow;
    place.children.push(path);
    place.children.push(room("ov-place-room-path", PATH_ROW_GAP - PATH_PLATE_PAD));
    let mut spacer = Node::new(Key::from_text("ov-place-spacer"), Kind::Row);
    spacer.size.w = fill();
    place.children.push(spacer);
    place.children.push(room("ov-place-room-folder", PATH_ROW_GAP));
    let no_folder = p.dir.as_os_str().is_empty().then_some(NO_FOLDER);
    // The old hub's "Open folder" is Dolphin's folder icon, 20 px, alone on a flat button (`project_page.rs:416-419`).
    place.children.push(flat_icon(folder_key(), super::theme_icons::FOLDER, "▭", TRASH_W, 20.0, &tr("Open folder"), no_folder));
    col.children.push(place);

    col.children.push(label("ov-summary-label", &tr("Summary")));
    col.children.push(match editing(Field::Summary) {
        Some(e) => framed(summary_key(), edit_spans(&e.editor, 13.0), true, true, true),
        None if p.summary.is_empty() => framed(summary_key(), (vec![Span { text: tr("No summary yet").into_owned(), color: rustam_style::Role::TextMuted.color(), size: 13.0, weight: 400, italic: true, image: None, family: None }], None), true, false, writable),
        None => framed(summary_key(), (vec![Span { text: p.summary.clone(), color: if writable { rustam_style::Role::Text.color() } else { rustam_style::Role::TextMuted.color() }, size: 13.0, weight: 400, italic: false, image: None, family: None }], None), true, false, writable),
    });
    let mut tools = flow("ov-tools", 8.0);
    // While Claude writes this project's summary the button is held down and dimmed (the old hub: insensitive, with a
    // spinner); without the right to write it is dimmed and the line above says why.
    let running = ov.summaries.is_running(&p.dir);
    // Held down while Claude writes, the button says what it is (the old hub's tooltip of every button: its label).
    let regenerate_off = off.or(no_folder).or(running.then_some(tr_key("Regenerate with Claude")));
    let mut regenerate = button(regenerate_key(), &tr("Regenerate with Claude"), running, regenerate_off);
    // The old hub shows its spinner before the label while Claude writes, 6 px apart (its spinner stands beside the button
    // and the line it is in is not moved by it, `project_page.rs:487-500`). The button keeps the room of the spinner and the
    // gap in both states, so it is the same width with the generation running or not and its neighbours stay where they are.
    // Done: the spinner goes, and with it the film and the window's clock; the room stays. The label stands in the middle
    // of the button (`button`), so the kept room is on both sides of it, and the spinner and the label are in the middle
    // together while Claude writes.
    regenerate.flex.gap = 6.0;
    if let rustam_tree::SizeRule::Fixed(w) = regenerate.size.w.rule { regenerate.size.w = fixed(w + super::widgets::SPINNER + 6.0); }
    if running { regenerate.children.insert(0, super::widgets::spinner(regenerate_key().child_text("spinner"))); }
    tools.children.push(regenerate);
    // The old hub's "Copy reference" is the chain link, 16 px, alone on a flat button (`project_page.rs:518-524`).
    tools.children.push(flat_icon(reference_key(), super::theme_icons::LINK, "⛓", 36.0, 16.0, &tr("Copy reference"), None));
    tools.children.push(button(send_key(), &tr("Send to session"), false, None));
    col.children.push(tools);

    col.children.push(label("ov-actions-label", &tr("Actions")));
    let mut actions = flow("ov-actions", 8.0);
    actions.children.push(button(new_key(), &tr("New session"), false, None));
    col.children.push(actions);

    if !p.key_files.is_empty() {
        col.children.push(label("ov-files-label", &tr("Key files")));
        // The old hub's key files are a flow too (`project_page.rs:580-583`, 6 px apart).
        let mut files = flow("ov-files", 6.0);
        for (i, file) in p.key_files.iter().enumerate() {
            let name = file.file_name().map_or_else(|| file.display().to_string(), |n| n.to_string_lossy().into_owned());
            files.children.push(button(file_key(i), &name, false, None));
        }
        col.children.push(files);
    }

    // The column starts `PATH_PLATE_PAD` short of the page's left edge so the path's plate can reach out of its text; the
    // rows above and below the path's are put back in by a column each (the same gap), the path's own row is not.
    let at = col.children.iter().position(|c| c.key == Key::from_text("ov-place")).expect("the page has the path's row");
    let below = col.children.split_off(at + 1);
    let place = col.children.pop().expect("the path's row");
    let above = std::mem::take(&mut col.children);
    let inset = |name: &str, rows: Vec<Node>| {
        let mut group = Node::new(Key::from_text(name), Kind::Col);
        group.size.w = fill();
        group.style.padding.left = PATH_PLATE_PAD;
        group.flex = col.flex;
        group.children = rows;
        group
    };
    let (above, below) = (inset("ov-inset-above", above), inset("ov-inset-below", below));
    col.children = vec![above, place, below];

    let mut scroll = Node::new(scroll_key(),Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
    scroll.size.w = fill(); scroll.size.h = fill();
    scroll.children.push(col);
    let mut work = panel(Key::from_text("work-panel"), None, vec![scroll]);
    work.style.fill = Some(Fills { normal: rustam_style::Role::WorkGround.color(), hover: None, pressed: None, disabled: None, selected: None });
    work
}

/// One key press for the field's editor. False when the key is not the editor's (it goes on to the window).
/// Copy and cut are GtkText's bindings, the old hub's fields' own: Ctrl+C / Ctrl+Insert copy, Ctrl+X / Shift+Delete cut.
pub(super) fn edit_key(editor: &mut Editor, keysym: u32, unshifted: u32, mods: Modifiers, typed: Option<&str>, multiline: bool, cx: &mut Cx) -> bool {
    let (ctrl, shift) = (mods.ctrl, mods.shift);
    let copy = (ctrl && !shift && !mods.alt && unshifted == 0x63) || (ctrl && !shift && keysym == 0xff63);
    let cut = (ctrl && !shift && !mods.alt && unshifted == 0x78) || (shift && !ctrl && keysym == 0xffff);
    if copy || cut {
        if let Some(text) = if cut { editor.cut() } else { editor.selected_text() } { cx.copy(Board::Clipboard, text); }
        return true;
    }
    match keysym {
        0xff0d | 0xff8d => editor.newline(),
        0xff08 => if ctrl { editor.delete_word_left() } else { editor.backspace() },
        0xffff => if ctrl { editor.delete_word_right() } else { editor.delete() },
        0xff51 => editor.move_caret(if ctrl { Move::WordLeft } else { Move::Left }, shift),
        0xff53 => editor.move_caret(if ctrl { Move::WordRight } else { Move::Right }, shift),
        0xff52 => editor.move_caret(if multiline { Move::Up } else { Move::LineStart }, shift),
        0xff54 => editor.move_caret(if multiline { Move::Down } else { Move::LineEnd }, shift),
        0xff50 => editor.move_caret(if ctrl { Move::TextStart } else { Move::LineStart }, shift),
        0xff57 => editor.move_caret(if ctrl { Move::TextEnd } else { Move::LineEnd }, shift),
        0xff63 if shift => cx.paste(Board::Clipboard),
        _ if ctrl && unshifted == 0x61 => editor.select_all(),
        _ if ctrl && unshifted == 0x7a => { if shift { editor.redo(); } else { editor.undo(); } }
        _ if ctrl && unshifted == 0x79 => { editor.redo(); }
        _ if ctrl && unshifted == 0x76 => cx.paste(Board::Clipboard),
        _ if ctrl || mods.alt || mods.logo => return false,
        _ => {
            let text: String = typed.unwrap_or("").chars().filter(|c| !c.is_control()).collect();
            if text.is_empty() { return false; }
            editor.insert(&text);
        }
    }
    true
}

impl Ui {
    /// The page for the work area: the selected project, when the Overview row is the selected one.
    pub(super) fn overview_node(&self) -> Option<Node> {
        if self.state.selected_session.is_some() { return None; }
        self.model.projects.iter().find(|p| p.id == self.state.selected_project).map(|p| page(p, &self.overview, self.why_registry_off(), self.registry.why_delete_off()))
    }
    fn selected_row(&self) -> Option<&ProjectRow> { self.model.projects.iter().find(|p| p.id == self.state.selected_project) }
    /// Pin or unpin project `id` (the menu's item and the page's button).
    pub(super) fn toggle_pinned(&mut self, id: u64, cx: &mut Cx) {
        if !self.registry_writable() { return; }
        let Some((dir, pinned)) = self.model.projects.iter().find(|p| p.id == id).map(|p| (p.dir.clone(), p.pinned)) else { return };
        self.registry_write("pin", cx, |sink| sink.set_pinned(&dir, !pinned));
    }
    pub(super) fn toggle_archived(&mut self, id: u64, cx: &mut Cx) {
        if !self.registry_writable() { return; }
        let Some((dir, archived)) = self.model.projects.iter().find(|p| p.id == id).map(|p| (p.dir.clone(), p.archived)) else { return };
        self.registry_write("archive state", cx, |sink| sink.set_archived(&dir, !archived));
    }
    /// The editor of the title while it is edited (a one-line field, `field_mouse.rs`); the summary is a text of lines.
    pub(super) fn overview_title_editor(&mut self) -> Option<&mut Editor> { self.overview.edit.as_mut().filter(|e| e.field == Field::Title).map(|e| &mut e.editor) }
    /// The field takes the keyboard, with the text the model shows now; another field that had it is left first.
    fn begin_edit(&mut self, field: Field, cx: &mut Cx) -> bool {
        if !self.registry_writable() { return false; }
        if self.overview.edit.as_ref().is_some_and(|e| e.field == field) { return false; }
        self.end_edit(true, cx);
        let Some((dir, shown)) = self.selected_row().map(|p| (p.dir.clone(), if field == Field::Title { p.name.clone() } else { p.summary.clone() })) else { return false };
        let mut editor = Editor::new();
        editor.set_text(&shown);
        if field == Field::Title { editor.select_all(); } else { editor.move_caret(Move::TextEnd, false); }
        self.overview.edit = Some(Edit { field, project: dir, editor, base: shown, pointer: ViewPointer::default(), edge: None });
        self.give_keys(super::Holder::Overview);
        true
    }
    /// Leave the field. With `save` its text goes to the registry, when it is a change worth writing: a title that is
    /// empty or the same, a summary that is the same, is not written.
    pub(super) fn end_edit(&mut self, save: bool, cx: &mut Cx) -> bool {
        let Some(edit) = self.overview.edit.take() else { return false };
        if self.keys == super::Holder::Overview { self.give_keys(super::Holder::Window); }
        cx.ime(None);
        if !save { return true; }
        let text = edit.editor.text();
        match edit.field {
            Field::Title => {
                let title = first_line(&text).trim().to_string();
                if !title.is_empty() && title != edit.base { self.registry_write("title", cx, |sink| sink.set_title(&edit.project, Some(title))); }
            }
            Field::Summary => if text != edit.base { self.registry_write("summary", cx, |sink| sink.set_summary(&edit.project, text)); },
        }
        true
    }
    /// The field's page went (another row or project chosen, the project gone): the field loses the keyboard and is left
    /// (and saved), as the old hub's field saves when it loses the focus (`project_page.rs:287`, `:477`). Asked by the
    /// selection's one writer at each change of it (`Ui::reselect`) — never by a rebuild, which writes nothing.
    pub(super) fn overview_leave(&mut self, cx: &mut Cx) {
        let shown = self.overview.edit.as_ref().is_none_or(|e| self.state.selected_session.is_none() && self.selected_row().is_some_and(|p| p.dir == e.project));
        if !shown { self.end_edit(true, cx); }
    }
    /// The project `dir` was deleted from this window: a field of its page is dropped as Esc drops it, not saved — its
    /// text would go to the record of a project that is gone. Asked by the deletion before it chooses another project.
    pub(super) fn overview_deleted(&mut self, dir: &Path, cx: &mut Cx) {
        if self.overview.edit.as_ref().is_some_and(|e| e.project == dir) { self.end_edit(false, cx); }
    }
    /// After every layout: the input method stands at the caret of the field that has the keyboard (`caret::ime_area`).
    /// The field keeps the scroll its text is drawn with (`caret::scroll`).
    pub(super) fn overview_ime(&mut self, cx: &mut Cx) {
        let Some(edit) = self.overview.edit.as_mut() else { return };
        if let Some(px) = super::caret::scroll(&self.root, &self.laid, field_key(edit.field).child_text("text"), self.state.scale120, cx) { edit.editor.set_scroll(px); }
        let Some(area) = super::caret::ime_area(&self.root, &self.laid, field_key(edit.field).child_text("text"), self.state.scale120, cx) else { return };
        cx.ime(Some(area));
    }
    /// A click on a control of the page. `None` when the key is not the page's.
    /// The node of the field being edited (the window's walk goes on from it, `Ui::walk_keys`).
    pub(super) fn overview_field(&self) -> Option<Key> { self.overview.edit.as_ref().map(|e| field_key(e.field)) }
    pub(super) fn overview_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        let id = self.state.selected_project;
        if key == title_key() || key == summary_key() {
            let begun = self.begin_edit(if key == title_key() { Field::Title } else { Field::Summary }, cx);
            // The caret was put at the end of the text (the title: all selected): in view, as a text view shows it.
            if begun { self.overview_changed(cx); }
            return Some(begun);
        }
        if key == pin_key() { self.toggle_pinned(id, cx); return Some(false); }
        if key == archive_key() { self.toggle_archived(id, cx); return Some(false); }
        if key == path_key() { self.copy_project_path(cx); return Some(false); }
        if key == folder_key() { self.open_project_folder(); return Some(true); }
        if key == new_key() { return Some(self.open_new_dialog(cx)); }
        if key == regenerate_key() { self.regenerate_selected(cx); return Some(false); }
        if key == reference_key() { self.copy_project_reference(cx); return Some(false); }
        if key == send_key() { return Some(self.send_project_reference(cx)); }
        if key == delete_key() { return Some(self.ask_delete_project(id, false, cx)); }
        let i = (0..self.selected_row()?.key_files.len()).find(|i| file_key(*i) == key)?;
        let file = self.selected_row()?.key_files.get(i)?.clone();
        self.open_with_desktop(file);
        Some(true)
    }
    /// The project's folder on the clipboard, and the message.
    pub(super) fn copy_project_path(&mut self, cx: &mut Cx) {
        let Some(dir) = self.selected_row().map(|p| p.dir.display().to_string()) else { return };
        cx.copy(Board::Clipboard, dir);
        self.toast(tr("Path copied!"), cx);
    }
    /// "Copy reference" of the page: the same act as the menu's item for the selected project.
    pub(super) fn copy_project_reference(&mut self, cx: &mut Cx) {
        let id = self.state.selected_project;
        self.copy_reference(Target::Project(id), cx);
    }
    /// "Send to session" of the page (original `project_page.rs:538`): the project's reference into the input box of a
    /// live session, whether its terminal is on screen or not — the only one at once, a list to choose from when
    /// several run (under the button), "No live session tabs" when none does. True when the list opened.
    pub(super) fn send_project_reference(&mut self, cx: &mut Cx) -> bool {
        let id = self.state.selected_project;
        let targets = self.live_targets();
        match targets[..] {
            [] => { self.toast_error(tr("No live session tabs"), cx); false }
            [(row, ..)] => { self.send_project_to(id, row, cx); false }
            _ => {
                let at = self.laid.get(send_key()).map_or(rustam_tree::Point { x: 0, y: 0 }, |item| rustam_tree::Point { x: item.rect.x, y: item.rect.y + item.rect.h });
                self.open_send_menu(id, at)
            }
        }
    }
    /// "Regenerate with Claude" of the page: the generator for the selected project.
    pub(super) fn regenerate_selected(&mut self, cx: &mut Cx) -> bool {
        let Some(dir) = self.selected_row().map(|p| p.dir.clone()) else { return false };
        self.generate_summary(dir, cx)
    }
    /// The one launch of the generator of a project's summary (the page's button, and a batch of projects): it runs on a
    /// worker thread and its result comes back as an event (`summary_done`). Nothing is started without the right to
    /// write, for a project with no folder, or when it runs for that folder already. True when it started.
    pub(super) fn generate_summary(&mut self, dir: PathBuf, cx: &mut Cx) -> bool {
        match self.start_summary(&dir, Asked::Owner) {
            Ok(started) => { if started { self.rebuild(cx); } started }
            Err(why) => { self.toast_error(why, cx); false }
        }
    }
    /// The start itself: `Ok(true)` started, `Ok(false)` nothing started (no right, no folder, or it runs for that
    /// folder already — its result will come all the same), `Err` the start that failed.
    pub(super) fn start_summary(&mut self, dir: &Path, by: Asked) -> Result<bool, String> {
        if !self.registry_writable() || dir.as_os_str().is_empty() { return Ok(false); }
        let (binary, prompt) = (self.settings.claude_bin.clone(), self.settings.prompts.summary.clone());
        self.overview.summaries.begin(&binary, &prompt, dir, by)
    }
    /// Take the generated summaries from the loop.
    pub(super) fn take_summaries(&mut self, cx: &mut Cx) {
        for (dir, result) in self.overview.summaries.take() { self.summary_done(&dir, result, cx); }
    }
    /// A generated summary of `dir` came. It goes to the registry by the store's rule: what the owner typed stays, the
    /// generated text goes in front of it. When the owner is typing in that project's summary, the field follows: the
    /// text goes in at the top and the caret stays in his text. The message of success is for the page of that project only:
    /// the result of a project that is not shown is written without a word on the screen; its error is a message that
    /// names the project ("Summary of {name}: …"), as the old hub's batch said its errors in a message.
    pub(super) fn summary_done(&mut self, dir: &Path, result: Result<String, String>, cx: &mut Cx) {
        let Some(by) = self.overview.summaries.end(dir) else { return };
        // The project the batch "Generate missing summaries" waits for. Asked by the batch: written by the batch's rule, the
        // batch goes on. Asked by the owner on the page before the batch came to it: written by the page's rule below (his
        // text is kept), and then the batch goes on.
        let batch_waits = self.batch_waits_for(dir);
        if batch_waits && by == Asked::Batch { self.batch_result(dir, result, cx); return; }
        let on_screen = self.state.selected_session.is_none() && self.selected_row().is_some_and(|p| p.dir == dir);
        let typing = |edit: &Edit| edit.field == Field::Summary && edit.project == dir;
        let shown = match self.overview.edit.as_ref().filter(|e| typing(e)) {
            Some(edit) => edit.editor.text(),
            None => self.model.projects.iter().find(|p| p.dir == dir).map(|p| p.summary.clone()).unwrap_or_default(),
        };
        let applied = result.and_then(|text| {
            let sink = self.registry.sink()?;
            sink.apply_generated_summary(dir, &shown, &text).map(|typed| (text, typed)).map_err(|e| e.to_string())
        });
        match applied {
            Ok((text, typed)) => {
                if let Some(edit) = self.overview.edit.as_mut().filter(|e| typing(e)) {
                    if typed {
                        let top = format!("{}{SUMMARY_GAP}", text.trim_end());
                        let caret = edit.editor.caret();
                        edit.editor.set_caret(Pos { line: 0, col: 0 }, false);
                        edit.editor.insert(&top);
                        edit.editor.set_caret(Pos { line: caret.line + top.matches('\n').count(), col: caret.col }, false);
                    } else {
                        edit.editor.set_text(&text);
                    }
                    edit.base = edit.editor.text();
                }
                if on_screen { self.toast(if typed { tr("Summary added above your text") } else { tr("Summary updated") }, cx); }
            }
            Err(why) if on_screen => self.toast_error(tr_known(&why).into_owned(), cx),
            Err(why) => {
                let name = self.model.projects.iter().find(|p| p.dir == dir).map_or_else(|| dir.display().to_string(), |p| p.name.clone());
                self.toast_error(trf("Summary of {0}: {1}", &[&name, &tr_known(&why)]), cx);
            }
        }
        if batch_waits { self.batch_passes(cx); }
        self.rebuild(cx);
    }
    fn open_project_folder(&mut self) {
        if let Some(dir) = self.selected_row().map(|p| p.dir.clone()).filter(|d| !d.as_os_str().is_empty()) { self.open_with_desktop(dir); }
    }
    /// `xdg-open path`, started apart from the window (the same way as the menu's "Open folder").
    fn open_with_desktop(&mut self, path: PathBuf) {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(path);
        let result = (self.link.hooks.spawn)(self.handle.as_ref(), command);
        self.set_command_note(result.err().map(|e| trf("Could not open: {0}", &[&e])));
    }
    /// The script's `overview-title TEXT`: enter the title, replace it, Enter.
    pub(super) fn script_title(&mut self, value: &str, cx: &mut Cx) -> (usize, u64) {
        if !self.begin_edit(Field::Title, cx) { return (0, 0); }
        if let Some(edit) = self.overview.edit.as_mut() { edit.editor.select_all(); edit.editor.insert(first_line(value)); }
        self.end_edit(true, cx);
        self.rebuild(cx)
    }
    /// The script's `overview-summary TEXT`: enter the summary, replace it, leave the field.
    pub(super) fn script_summary(&mut self, value: &str, cx: &mut Cx) -> (usize, u64) {
        if !self.begin_edit(Field::Summary, cx) { return (0, 0); }
        if let Some(edit) = self.overview.edit.as_mut() { edit.editor.select_all(); edit.editor.insert(value); }
        self.end_edit(true, cx);
        self.rebuild(cx)
    }
    /// Everything the keyboard, the input method and the pointer bring while a field has the keyboard. True when the
    /// event was taken. A press outside the field leaves it (and saves) and goes on to what it clicked.
    pub(super) fn overview_event(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        if self.summary_mouse(ev, cx) { return true; }
        let Some(field) = self.overview.edit.as_ref().map(|e| e.field) else { return false };
        match ev {
            // Any button: the right one opens a menu elsewhere, and the field must not stay open under it.
            InputEvent::PointerButton { x, y, button: 0x110..=0x112, pressed: true } => {
                let inside = rustam_tree::hit(&self.laid, self.point(*x, *y)).contains(&field_key(field));
                if !inside { self.end_edit(true, cx); self.rebuild(cx); }
                false
            }
            InputEvent::Key { keysym, unshifted, mods, text, pressed: true, .. } => {
                let multiline = field == Field::Summary;
                match *keysym {
                    // Esc: the title goes back to what it was; the summary is left as typed.
                    0xff1b => { self.end_edit(multiline, cx); }
                    0xff0d | 0xff8d if !multiline => { self.end_edit(true, cx); }
                    // Tab and Shift+Tab are the window's walk: it takes the keyboard from the field and goes on from it
                    // (`Ui::walk_keys`); the field left is saved where the event ends (`sync_keys`).
                    0xff09 | 0xfe20 => return false,
                    _ => {
                        let Some(edit) = self.overview.edit.as_mut() else { return false };
                        if !edit_key(&mut edit.editor, *keysym, *unshifted, *mods, text.as_deref(), multiline, cx) { return false; }
                    }
                }
                self.overview_changed(cx);
                true
            }
            InputEvent::Pasted { content: Pasted::Text(t), .. } => {
                if let Some(edit) = self.overview.edit.as_mut() { edit.editor.insert(&if multiline_of(field) { t.replace("\r\n", "\n") } else { first_line(t).to_string() }); }
                self.overview_changed(cx);
                true
            }
            InputEvent::Pasted { .. } => true,
            InputEvent::Preedit { text, cursor } => {
                if let Some(edit) = self.overview.edit.as_mut() { if text.is_empty() { edit.editor.clear_preedit(); } else { edit.editor.set_preedit(text, cursor.map(|c| c.0)); } }
                self.overview_changed(cx);
                true
            }
            InputEvent::Commit(t) => {
                if let Some(edit) = self.overview.edit.as_mut() { edit.editor.commit_preedit(&if multiline_of(field) { t.clone() } else { first_line(t).to_string() }); }
                self.overview_changed(cx);
                true
            }
            _ => false,
        }
    }
    /// The field's text or caret changed: the page is laid out again and then scrolled by the least distance that brings the
    /// caret's line into the page's visible rect (a GTK text view's `scroll_mark_onscreen` of the insert mark). The caret's place is
    /// known only from the layout of the changed text, so it is measured after the rebuild (`caret::ime_area`, the input
    /// method's own box); the scroll offset stays the tree's (`Tree::wheel`, as the wheel and the pointer's edge scroll move it).
    fn overview_changed(&mut self, cx: &mut Cx) {
        self.rebuild(cx);
        self.overview_caret_in_view(cx);
    }
    /// Scroll the page so that the caret of the field with the keyboard is fully in view, with a margin; nothing moves when it is.
    pub(super) fn overview_caret_in_view(&mut self, cx: &mut Cx) {
        let Some(field) = self.overview.edit.as_ref().map(|e| e.field) else { return };
        let Some(area) = self.laid.get(scroll_key()).map(|i| i.rect) else { return };
        let Some(caret) = super::caret::ime_area(&self.root, &self.laid, field_key(field).child_text("text"), self.state.scale120, cx) else { return };
        let margin = rustam_tree::logical_px(CARET_MARGIN, self.state.scale120);
        let (top, bottom) = (caret.rect.y0 - margin, caret.rect.y1 + margin);
        let dy = if top < area.y { top - area.y } else if bottom > area.bottom() { bottom - area.bottom() } else { 0 };
        if dy == 0 { return; }
        let inside = rustam_tree::Point { x: area.x + 8, y: area.y + 8 };
        if self.state.tree.wheel(&self.laid, inside, 0, dy).changed { self.rebuild(cx); }
    }
    /// The place under the device point `p` in the summary's text as it is laid out and drawn now, for the summary's editor
    /// (`reader::view_spot`): the byte of its joined text and the lines on screen. `None` while the summary is not edited.
    fn summary_spot(&self, p: rustam_tree::Point, cx: &Cx) -> Option<(usize, Vec<(usize, usize)>)> {
        let (spec, inner) = super::caret::laid_text(&self.root, &self.laid, summary_key().child_text("text"))?;
        let edit = self.overview.edit.as_ref().filter(|e| e.field == Field::Summary)?;
        Some(view_spot(&edit.editor, spec, inner.w, self.state.scale120, cx, (p.x - inner.x, p.y - inner.y)))
    }
    /// The left button in the summary, as the old hub's text view takes it (`reader::ViewPointer`, the composer's): a press on
    /// the summary of a project whose registry may be written gives it the keyboard with the caret at the place under the
    /// pointer (not at the end), Shift+press carries the selection there, two presses select the word, three the line on
    /// screen; the press goes on to the rest of the window. The moves with the button held since are the field's: the selection
    /// runs on by the unit of the press. The release ends the gesture and what is selected goes to the primary selection.
    /// Shift is the window's one copy (`FieldMouse`). True when the event was taken.
    fn summary_mouse(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        let held = self.overview.edit.as_ref().is_some_and(|e| e.pointer.held());
        match ev {
            InputEvent::PointerButton { x, y, button: 0x110, pressed: true } => {
                let p = self.point(*x, *y);
                if !rustam_tree::hit(&self.laid, p).contains(&summary_key()) { return false; }
                // The field takes the keyboard (another field is left first); the text it is given is the one drawn now, so
                // the place is found in the layout on screen.
                self.begin_edit(Field::Summary, cx);
                let Some((byte, rows)) = self.summary_spot(p, cx) else { return false };
                let (now, shift) = (cx.now(), self.press_kind());
                let Some(edit) = self.overview.edit.as_mut() else { return false };
                edit.pointer.press(&mut edit.editor, (byte, &rows), (*x, *y), now, shift);
                self.rebuild(cx);
                false
            }
            InputEvent::PointerMove { x, y } if held => {
                let p = self.point(*x, *y);
                self.summary_drag(p, cx.now(), cx);
                true
            }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if held => { self.summary_let_go(cx); false }
            _ => false,
        }
    }
    /// The pointer moved with the button held in the summary, to the device point `p` (or it stays there and the moment of the
    /// next step came, `overview_edge`). Above or below the page the page scrolls by the distance the pointer is out (as the
    /// wheel does, in device pixels) and the selection runs to the edge of the page there. While the pointer stays out and the
    /// page did scroll, the press keeps the moment of the next step (`EDGE_STEP` on), as the reader's drag does; back inside,
    /// at the end of the page, or with the button up there is no moment.
    fn summary_drag(&mut self, p: rustam_tree::Point, now: Instant, cx: &mut Cx) {
        let Some(area) = self.laid.get(scroll_key()).map(|i| i.rect) else { return };
        let out = if p.y < area.y { p.y - area.y } else if p.y >= area.bottom() { p.y - area.bottom() + 1 } else { 0 };
        let scrolled = out != 0 && {
            let inside = rustam_tree::Point { x: area.x + 8, y: area.y + 8 };
            let moved = self.state.tree.wheel(&self.laid, inside, 0, out).changed;
            if moved { self.rebuild(cx); }
            moved
        };
        if let Some(edit) = self.overview.edit.as_mut() { edit.edge = scrolled.then(|| (p, now + EDGE_STEP)); }
        let inside = rustam_tree::Point { x: p.x, y: p.y.clamp(area.y, (area.bottom() - 1).max(area.y)) };
        let Some((byte, rows)) = self.summary_spot(inside, cx) else { return };
        let moved = self.overview.edit.as_mut().is_some_and(|e| e.pointer.drag(&mut e.editor, (byte, &rows)));
        if moved { self.rebuild(cx); }
    }
    /// The loop's slot came: when the moment of the press's next step is here, the page scrolls on to the held pointer
    /// (`summary_drag` at its last point). True when it was the press's moment.
    pub(in crate::ui) fn overview_edge(&mut self, now: Instant, cx: &mut Cx) -> bool {
        let Some((p, due)) = self.overview.edit.as_ref().and_then(|e| e.edge) else { return false };
        if due > now { return false; }
        self.summary_drag(p, now, cx);
        true
    }
    /// The left button is held since a press in the summary: a drag is going on.
    pub(in crate::ui) fn summary_held(&self) -> bool { self.overview.edit.as_ref().is_some_and(|e| e.pointer.held()) }
    /// The moment of the summary press's next step (`overview_edge`), the window's one deadline reads it.
    pub(in crate::ui) fn overview_edge_due(&self) -> Option<Instant> { self.overview.edit.as_ref()?.edge.map(|(_, due)| due) }
    /// The button went up, or the window let the gesture go (the pointer left it, it lost the keyboard): the press in the
    /// summary is over and what it selected goes to the primary selection, as a GTK text view's does; with it goes the
    /// moment of its scroll past the edge. False: nothing on screen changes.
    pub(super) fn summary_let_go(&mut self, cx: &mut Cx) -> bool {
        let Some(edit) = self.overview.edit.as_mut() else { return false };
        edit.edge = None;
        if !edit.pointer.release() { return false; }
        if let Some(text) = edit.editor.selected_text() { cx.copy(Board::Primary, text); }
        false
    }
}
/// The page's vertical scroll node.
fn scroll_key() -> Key { Key::from_text("overview-scroll") }
fn multiline_of(field: Field) -> bool { field == Field::Summary }

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::io;
    use std::rc::Rc;
    use std::sync::Arc;
    use crate::app::{Content, Size};
    use crate::ui::registry::{Gate, Sink};
    use crate::ui::menu::{item_key, menu_key};
    use crate::ui::model::{Model, Status};
    use crate::ui::view::project_key;
    use crate::ui::{ScriptAction, UiStats, parse_script};
    use rustam_client::sessions::SessionEvent;
    use rustam_proto::frame::Message;

    type Calls = Rc<RefCell<Vec<String>>>;
    type Spawned = Rc<RefCell<Vec<(String, Vec<String>)>>>;
    /// The registry as a record of the calls made to it.
    struct Rec(Calls);
    impl Sink for Rec {
        fn set_pinned(&mut self, p: &Path, v: bool) -> io::Result<()> { self.0.borrow_mut().push(format!("pin {} {v}", p.display())); Ok(()) }
        fn set_archived(&mut self, p: &Path, v: bool) -> io::Result<()> { self.0.borrow_mut().push(format!("archive {} {v}", p.display())); Ok(()) }
        fn set_title(&mut self, p: &Path, v: Option<String>) -> io::Result<()> { self.0.borrow_mut().push(format!("title {} {v:?}", p.display())); Ok(()) }
        fn set_summary(&mut self, p: &Path, v: String) -> io::Result<()> { self.0.borrow_mut().push(format!("summary {} {v:?}", p.display())); Ok(()) }
        fn move_pinned(&mut self, p: &Path, to: usize) -> io::Result<()> { self.0.borrow_mut().push(format!("move {} {to}", p.display())); Ok(()) }
        fn set_session_name(&mut self, id: &str, n: String) -> io::Result<()> { self.0.borrow_mut().push(format!("name {id} {n:?}")); Ok(()) }
        fn delete_session(&mut self, id: &str, closed: bool, _: &[rustam_data::store::BgSession]) -> io::Result<PathBuf> { self.0.borrow_mut().push(format!("delete {id} {closed}")); Ok(PathBuf::from("/trash")) }
        fn project_delete_blocker(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> Option<String> { None }
        fn delete_project(&mut self, p: &Path, _: &[rustam_data::store::BgSession]) -> io::Result<usize> { self.0.borrow_mut().push(format!("delete-project {}", p.display())); Ok(2) }
        fn move_session(&mut self, id: &str, p: &Path, _: &[String]) -> io::Result<PathBuf> { self.0.borrow_mut().push(format!("move-to {id} {}", p.display())); Ok(p.to_path_buf()) }
        /// The store's rule for a stored summary Claude wrote earlier ("old summary"): only a shown text that is not
        /// empty and differs from it is the owner's.
        fn apply_generated_summary(&mut self, p: &Path, shown: &str, generated: &str) -> io::Result<bool> {
            self.0.borrow_mut().push(format!("generated {} {shown:?} {generated:?}", p.display()));
            Ok(!shown.trim().is_empty() && shown != "old summary")
        }
        fn set_claude_summary(&mut self, p: &Path, v: String) -> io::Result<()> { self.0.borrow_mut().push(format!("claude-summary {} {v:?}", p.display())); Ok(()) }
        fn missing_summaries(&mut self) -> io::Result<Vec<PathBuf>> { Ok(Vec::new()) }
        fn registration_blocker(&mut self, _: &Path) -> Option<String> { None }
        fn register_project(&mut self, p: &Path) -> io::Result<()> { self.0.borrow_mut().push(format!("register {}", p.display())); Ok(()) }
        fn set_icon(&mut self, p: &Path, icon: Option<String>) -> io::Result<()> { self.0.borrow_mut().push(format!("icon {} {icon:?}", p.display())); Ok(()) }
        fn touch_opened(&mut self, p: &Path) -> io::Result<()> { self.0.borrow_mut().push(format!("touch {}", p.display())); Ok(()) }
    }
    type Started = Rc<RefCell<Vec<(String, PathBuf)>>>;
    /// The generator replaced: it records what it was asked to start and gives nothing back by itself.
    fn fake_generator(r: &mut Rig) -> Started {
        let started: Started = Rc::default();
        let log = started.clone();
        r.ui.overview.summaries.start = Box::new(move |binary, _, dir, _| { log.borrow_mut().push((binary.to_owned(), dir.to_path_buf())); Ok(()) });
        started
    }
    /// The generator is asked the prompt of the settings ("Prompts"), not a constant.
    #[test]
    fn the_generator_is_asked_the_settings_prompt() {
        let mut r = rig(true);
        let asked: Rc<RefCell<Vec<String>>> = Rc::default();
        let log = asked.clone();
        r.ui.overview.summaries.start = Box::new(move |_, prompt, _, _| { log.borrow_mut().push(prompt.to_owned()); Ok(()) });
        assert!(r.ui.generate_summary(PathBuf::from("/tmp/p"), &mut r.cx));
        r.ui.settings.prompts.summary = "Mine: one line.".into();
        assert!(r.ui.generate_summary(PathBuf::from("/tmp/q"), &mut r.cx));
        assert_eq!(*asked.borrow(), [rustam_data::store::summary::PROMPT.to_owned(), "Mine: one line.".to_owned()]);
    }
    fn running(r: &Rig) -> bool { r.ui.laid.get(regenerate_key()).is_some_and(|i| i.behave.disabled && i.behave.selected) }
    fn toast_of(r: &Rig) -> Option<(String, bool)> { r.ui.toasts.current().map(|(t, e)| (t.to_owned(), e)) }
    fn dismiss(r: &mut Rig) { r.ui.toasts.dismiss(std::time::Instant::now()); }
    fn project(pinned: bool, summary: &str) -> ProjectRow {
        ProjectRow { id: 0, name: "p".into(), path: "~/p".into(), dir: "/tmp/p".into(), subtitle: summary.into(), summary: summary.into(), key_files: vec!["/tmp/p/RESUME.md".into()], pinned, archived: false, status: Status::Idle, time: String::new(), icon: None }
    }
    struct Rig { ui: Ui, cx: Cx, calls: Calls, spawned: Spawned }
    fn rig(granted: bool) -> Rig {
        let mut ui = Ui::new(Model { projects: vec![project(false, "old summary")], ..Model::default() }, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let calls: Calls = Rc::default();
        let spawned: Spawned = Rc::default();
        if granted { let c = calls.clone(); ui.registry = Gate::granted(Box::new(move || Ok(Box::new(Rec(c.clone()))))); }
        else { ui.registry = Gate::off("This is a test window (--instance): the main rustam window owns the project list."); }
        let log = spawned.clone();
        ui.link.hooks.spawn = Box::new(move |_, command| {
            log.borrow_mut().push((command.get_program().to_string_lossy().into_owned(), command.get_args().map(|a| a.to_string_lossy().into_owned()).collect()));
            Ok(1)
        });
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        Rig { ui, cx, calls, spawned }
    }
    fn centre(r: &Rig, key: Key) -> (f64, f64) { let b = r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect; (f64::from(b.x + b.w / 2), f64::from(b.y + b.h / 2)) }
    fn click_at(r: &mut Rig, x: f64, y: f64) {
        r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut r.cx);
    }
    fn click(r: &mut Rig, key: Key) { let (x, y) = centre(r, key); click_at(r, x, y); }
    fn press(r: &mut Rig, keysym: u32, text: Option<&str>) {
        r.ui.event(InputEvent::Key { raw: 5, keysym, unshifted: keysym, base: keysym, keypad: false, text: text.map(str::to_string), mods: Modifiers::default(), pressed: true, repeat: false }, &mut r.cx);
        r.ui.event(InputEvent::Key { raw: 5, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods: Modifiers::default(), pressed: false, repeat: false }, &mut r.cx);
    }
    fn typed(r: &mut Rig, s: &str) { for c in s.chars() { press(r, c as u32, Some(&c.to_string())); } }
    /// A5b-19: the input method stands at the caret of the field (the place of the caret's line in the field's text as laid
    /// out and drawn), not at the field's start; it goes with the caret. Measured with a real font (DejaVu), as the window does.
    #[test]
    fn the_input_method_stands_at_the_fields_caret_and_goes_with_it() {
        use std::{cell::RefCell, path::Path, rc::Rc};
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let mut r = rig(true);
        r.cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, std::time::Instant::now());
        r.ui.resize(Size { w: 1405, h: 942 }, 120, &mut r.cx);
        click(&mut r, title_key());
        typed(&mut r, "abc");
        let ime = |r: &mut Rig| r.cx.take_ime().flatten().map(|a| (a.rect.x0, a.rect.y0)).expect("the field asks for the input method");
        let text = r.ui.laid.get(title_key().child_text("text")).unwrap().inner;
        let end = ime(&mut r);
        press(&mut r, 0xff50, None);
        let start = ime(&mut r);
        assert_eq!(start, (text.x, text.y), "Home: at the start of the text");
        assert!(end.0 > start.0 + 20 && end.1 == start.1, "after \"pabc\" the box stands further right on the same line: {end:?} {start:?}");
        press(&mut r, 0xff53, None);
        let one = ime(&mut r);
        assert!(one.0 > start.0 && one.0 < end.0, "one character in: between them, {one:?}");
    }
    /// A long summary makes the page scroll; the page follows the caret of the keyboard (Ctrl+End, Ctrl+Home, typing at the end)
    /// by the least distance and does not move while the caret is in view.
    #[test]
    fn the_page_scrolls_to_the_summarys_caret_after_every_change_of_it() {
        use std::{cell::RefCell, path::Path, rc::Rc};
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let mut r = rig(true);
        r.cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, std::time::Instant::now());
        let long = (0..200).map(|i| format!("line {i}")).collect::<Vec<_>>().join("\n");
        with_model(&mut r, project(false, &long));
        r.ui.resize(Size { w: 1405, h: 500 }, 120, &mut r.cx);
        let offset = |r: &Rig| r.ui.state.tree.scroll.get(&scroll_key()).copied().unwrap_or_default().y;
        let caret_in_page = |r: &mut Rig| {
            let area = r.ui.laid.get(scroll_key()).unwrap().rect;
            let c = crate::ui::caret::ime_area(&r.ui.root, &r.ui.laid, summary_key().child_text("text"), 120, &r.cx).expect("the summary has a caret").rect;
            (c.y0 >= area.y && c.y1 <= area.bottom(), c.y0, area.y, area.bottom())
        };
        // A click near the top of the summary: the caret is in view and the page stays where it is.
        let (x, y) = centre(&r, summary_key());
        let top = r.ui.laid.get(summary_key()).unwrap().rect.y;
        click_at(&mut r, x, f64::from(top + 14));
        assert_eq!(offset(&r), 0, "a press does not scroll the page");
        assert!(caret_in_page(&mut r).0, "the caret near the top is in view: {:?} (centre {y})", caret_in_page(&mut r));
        press(&mut r, 0xff53, None);
        assert_eq!(offset(&r), 0, "a caret already in view moves nothing");
        r.ui.event(InputEvent::Key { raw: 5, keysym: 0xff57, unshifted: 0xff57, base: 0xff57, keypad: false, text: None, mods: Modifiers { ctrl: true, ..Modifiers::default() }, pressed: true, repeat: false }, &mut r.cx);
        let end = offset(&r);
        assert!(end > 1000, "Ctrl+End scrolled the page to the end of the text: {end}");
        assert!(caret_in_page(&mut r).0, "and the caret's line is in the page: {:?}", caret_in_page(&mut r));
        typed(&mut r, "x");
        assert!(offset(&r) >= end, "a character typed at the end keeps it in view");
        assert!(caret_in_page(&mut r).0, "{:?}", caret_in_page(&mut r));
        r.ui.event(InputEvent::Key { raw: 5, keysym: 0xff50, unshifted: 0xff50, base: 0xff50, keypad: false, text: None, mods: Modifiers { ctrl: true, ..Modifiers::default() }, pressed: true, repeat: false }, &mut r.cx);
        assert!(caret_in_page(&mut r).0, "Ctrl+Home: back at the top, {:?}", caret_in_page(&mut r));
        assert!(offset(&r) < end / 2,"the page came back by the least distance (the caret's line is the summary's first, not the page's top): {} of {end}", offset(&r));
    }
    fn disabled(r: &Rig, key: Key) -> bool { r.ui.laid.get(key).is_some_and(|i| i.behave.disabled) }
    fn with_model(r: &mut Rig, row: ProjectRow) { let mut next = r.ui.model.clone(); next.projects = vec![row]; r.ui.apply_model(next, &mut r.cx); }
    fn calls(r: &Rig) -> Vec<String> { r.calls.borrow().clone() }
    /// The window at 350 to 500 points (the columns on their rails, the work area right of them): Pin, Archive and the
    /// trash beside the title stay inside the window, the title giving up its room first.
    #[test]
    fn at_350_to_500_points_the_top_right_buttons_stay_inside_the_window() {
        use rustam_tree::{ImageSpec, Measure, ScrollOffsets, SizePx, TextSpec};
        // A measure with a width for every letter (the tests' own gives text none, and a title then never crowds the buttons).
        struct Letters;
        impl Measure for Letters {
            fn text(&self, spec: &TextSpec, width: Option<i32>, _: u32) -> SizePx {
                let w = spec.spans.iter().map(|s| s.text.chars().count() as f32 * s.size * 0.6).sum::<f32>() as i32;
                SizePx { w: width.map_or(w, |limit| w.min(limit)), h: 20 }
            }
            fn image(&self, _: &ImageSpec, _: u32) -> SizePx { SizePx { w: 16, h: 16 } }
        }
        let project = ProjectRow { name: "Rustam".into(), ..project(false, "old summary") };
        // The work area at the window's widths 350 to 500 with the two columns on their rails (about 110 points).
        for work in [170, 180, 200, 220, 240, 270, 290, 320, 350, 390] {
            let page = page(&project, &Overview::default(), Some("sample data"), None);
            let laid = rustam_tree::layout(&page, SizePx { w: work, h: 900 }, 120, &Letters, &ScrollOffsets::new());
            for key in [pin_key(), archive_key(), delete_key()] {
                let b = laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect;
                assert!(b.x >= 0 && b.right() <= work, "at a work area of {work}: {key:?} {b:?} passes the edge");
                assert!(b.w >= 26, "at {work}: {key:?} {b:?} is not squeezed to a sliver");
            }
        }
    }
    /// w65e: in a narrow work area the page's buttons go on to more lines (the old hub's `GtkFlowBox` rows), and one
    /// wider than the line is narrowed to it: none passes the work area's edge, and what follows a row comes under it.
    #[test]
    fn in_a_narrow_work_area_the_buttons_wrap_and_none_passes_the_edge() {
        let mut r = rig(true);
        r.ui.resize(Size { w: 640, h: 942 }, 120, &mut r.cx);
        let rect = |r: &Rig, key: Key| r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect;
        let work = rect(&r, Key::from_text("work-panel"));
        assert!(work.w <= 260, "a narrow work area: {work:?}");
        for key in [pin_key(), archive_key(), delete_key(), folder_key(), regenerate_key(), reference_key(), send_key(), new_key()] {
            let b = rect(&r, key);
            assert!(b.x >= work.x && b.right() <= work.right(), "{key:?} {b:?} passes the work area {work:?}");
            let label = rect(&r, key.child_text("label"));
            assert!(label.right() <= b.right(), "the label of {key:?} stays in its button");
        }
        let (regenerate, reference, send) = (rect(&r, regenerate_key()), rect(&r, reference_key()), rect(&r, send_key()));
        assert!(reference.y > regenerate.y && send.y > regenerate.y, "the buttons went on to more lines");
        let controls = rect(&r, Key::from_text("ov-controls"));
        assert!(rect(&r, Key::from_text("ov-place")).y >= controls.bottom(), "the head grew by its lines");
        // Wide, each row is one line as before.
        r.ui.resize(Size { w: 1405, h: 942 }, 120, &mut r.cx);
        let (regenerate, send, pin, delete) = (rect(&r, regenerate_key()), rect(&r, send_key()), rect(&r, pin_key()), rect(&r, delete_key()));
        let head = rect(&r, Key::from_text("ov-head"));
        assert!(regenerate.y == send.y && pin.y == delete.y && head.h == 48, "{regenerate:?} {send:?} {pin:?} {delete:?} {head:?} {:?}", rect(&r, Key::from_text("ov-controls")));
        assert_eq!(delete.right(), rect(&r, Key::from_text("ov-head")).right(), "the head's buttons end at the page's right edge");
    }

    /// Item 1: the spinner does not move the buttons: every button of the row has the same rectangle while Claude writes the
    /// summary and when it does not.
    #[test]
    fn the_spinner_does_not_move_the_buttons_of_its_row() {
        let mut r = rig(true);
        let started = fake_generator(&mut r);
        let keys = [regenerate_key(), reference_key(), send_key()];
        let rects = |r: &Rig| keys.map(|k| r.ui.laid.get(k).expect("laid out").rect);
        let idle = rects(&r);
        // every label stands in the middle of its button, the idle one with the spinner's room kept too
        let label = |r: &Rig, k: Key| r.ui.laid.get(k.child_text("label")).expect("the label").rect;
        for (k, b) in [(regenerate_key(), idle[0]), (send_key(), idle[2])] {
            let l = label(&r, k);
            assert!(((l.x - b.x) - (b.right() - l.right())).abs() <= 1, "{k:?}: {} px before the label, {} after", l.x - b.x, b.right() - l.right());
        }
        click(&mut r, regenerate_key());
        assert_eq!(started.borrow().len(), 1);
        assert!(running(&r) && r.ui.laid.get(regenerate_key().child_text("spinner")).is_some(), "the spinner turns");
        assert_eq!(rects(&r), idle, "the buttons stand where they stood");
    }

    #[test]
    fn the_path_shows_a_plate_under_the_pointer_and_its_text_stays_under_the_badge() {
        let r = rig(true);
        fn find(n: &Node, key: Key) -> Option<&Node> { if n.key == key { Some(n) } else { n.children.iter().find_map(|c| find(c, key)) } }
        let p = project(false, "s");
        let page_node = page(&p, &r.ui.overview, None, None);
        let path = find(&page_node, path_key()).expect("the path");
        let fills = path.style.fill.as_ref().expect("the path has fills");
        assert!(fills.hover.is_some() && fills.pressed.is_some(), "the plate shows under the pointer and when pressed");
        assert!(path.behave.click && path.behave.hover, "the path takes the pointer");
        let (path_at, badge_at) = (r.ui.laid.get(path_key()).expect("laid path").rect.x, r.ui.laid.get(Key::from_text("ov-icon")).expect("laid badge").rect.x);
        assert_eq!(path_at + PATH_PLATE_PAD as i32, badge_at, "the path's text stands where the badge's edge does");
    }

    /// A path too long for a narrow window is cut where it was cut before the plate under it: the text ends the width of the
    /// gap (a row's 8) short of "Open folder", the plate's room is not taken from the text.
    #[test]
    fn a_long_path_in_a_narrow_window_keeps_all_the_room_it_had_without_the_plate() {
        // Text is measured only with the font engine (`Cx::new` measures every text as empty).
        if !std::path::Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        for width in [640, 900] {
            let mut r = rig(true);
            r.cx = crate::app::Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, std::time::Instant::now());
            r.ui.model.projects[0].path = "/home/someone/projects/a/very/long/path/to/some/project/folder/that/is/much/too/long/for/a/narrow/window/at/all".into();
            r.ui.resize(Size { w: width, h: 942 }, 120, &mut r.cx);
            r.ui.rebuild(&mut r.cx);
            let path = r.ui.laid.get(path_key()).expect("laid path");
            let folder = r.ui.laid.get(folder_key()).expect("laid folder button");
            let gap = rustam_tree::logical_px(8.0, 120);
            // the text's right edge: the box's less the plate's padding, which the box's own room covers
            let text_right = path.inner.x + path.inner.w;            assert_eq!(text_right, folder.rect.x - 2 * gap, "at {width}: the text ends where the path's box ended before the plate (both gaps of the row)");
        }
    }

    #[test]
    fn the_page_is_in_the_tree_when_overview_is_selected_and_gone_with_a_session() {
        let mut r = rig(true);
        for key in [title_key(), pin_key(), archive_key(), path_key(), folder_key(), summary_key(), new_key(), file_key(0), Key::from_text("work-panel"), Key::from_text("ov-regenerate"), Key::from_text("ov-reference"), Key::from_text("ov-send"), Key::from_text("ov-delete")] {
            assert!(r.ui.laid.get(key).is_some(), "{key:?} is on the page");
        }
        assert!(r.ui.laid.get(off_key()).is_none(), "with the right to write there is no line of explanation");
        for key in [regenerate_key(), reference_key(), send_key()] { assert!(!disabled(&r, key), "{key:?} is live"); }
        // Writing is given here, deleting is not: the button looks dimmed, says why and still takes the click.
        let delete = r.ui.laid.get(delete_key()).unwrap();
        assert!(!delete.behave.disabled && delete.behave.click && delete.behave.tooltip.as_deref() == Some("Deleting is off: this window may not change the project list"));
        assert!(!disabled(&r, pin_key()) && !disabled(&r, archive_key()));
        let mut next = r.ui.model.clone();
        next.sessions.push(crate::ui::model::SessionRow { id: 1, project_id: 0, name: "s".into(), subtitle: String::new(), live: false, status: Status::Gone, time: String::new(), terminal: None, card: None, own: None, claude: None, transcript: None, foreign_pid: None });
        r.ui.apply_model(next, &mut r.cx);
        r.ui.state.selected_session = Some(1);
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(title_key()).is_none() && r.ui.laid.get(Key::from_text("dead-title")).is_none(), "a selected session row shows its own work area, not the page");
    }
    #[test]
    fn without_the_right_the_controls_are_dimmed_one_line_says_why_and_a_click_does_nothing() {
        let mut r = rig(false);
        assert!(r.ui.laid.get(off_key()).is_some());
        for key in [pin_key(), archive_key()] { assert!(disabled(&r, key)); }
        assert!(r.ui.laid.get(title_key()).is_some_and(|i| !i.behave.click) && r.ui.laid.get(summary_key()).is_some_and(|i| !i.behave.click));
        for key in [pin_key(), archive_key(), title_key(), summary_key()] { click(&mut r, key); }
        assert!(r.ui.overview.edit.is_none() && calls(&r).is_empty());
        r.ui.run_script(ScriptAction::OverviewPin, &mut r.cx);
        r.ui.run_script(ScriptAction::OverviewTitle("x".into()), &mut r.cx);
        r.ui.run_script(ScriptAction::OverviewSummary("x".into()), &mut r.cx);
        assert!(calls(&r).is_empty() && !r.ui.toasts.is_shown());
        // The sample data has the same state with its own phrase.
        let sample = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        assert_eq!(sample.registry.why_off(), Some("sample data"));
        // Path and key files need no right.
        click(&mut r, path_key()); click(&mut r, file_key(0));
        assert_eq!(r.spawned.borrow().len(), 1);
    }
    #[test]
    fn a_dimmed_button_says_its_reason_and_the_page_has_the_old_hubs_colours() {
        let r = rig(false);
        let why = r.ui.registry.why_off().map(str::to_owned);
        assert!(why.is_some());
        for key in [pin_key(), archive_key(), regenerate_key()] {
            assert_eq!(r.ui.laid.get(key).and_then(|i| i.behave.tooltip.clone()), why, "{key:?} says why it is dimmed");
        }
        // A project with no folder: "Open folder" says so.
        let mut p = r.ui.model.projects[0].clone();
        p.dir = PathBuf::new();
        fn find(n: &Node, key: Key) -> Option<&Node> { if n.key == key { Some(n) } else { n.children.iter().find_map(|c| find(c, key)) } }
        let colour = |n: &Node| match &n.kind { Kind::Leaf(Leaf::Text(spec)) => spec.spans[0].color, _ => panic!("not a text") };
        let page_node = page(&p, &r.ui.overview, None, None);
        assert_eq!(find(&page_node, folder_key()).and_then(|n| n.behave.tooltip.as_deref()), Some(NO_FOLDER));
        // The old hub's icons stand where it had them, at its sizes: the nail (31 px, 45 % unpinned), the red trash, the
        // folder (20 px), the chain link (16 px); no text in place of any.
        let mut q = p.clone(); q.dir = r.ui.model.projects[0].dir.clone(); q.pinned = false;
        let unpinned = page(&q, &r.ui.overview, None, None);
        let icon_of = |key: Key| -> (String, f32, Color) {
            let n = find(&unpinned, key).expect("the button");
            n.children.iter().find_map(|c| match &c.kind {
                Kind::Leaf(Leaf::Image(spec)) => match &spec.source { rustam_tree::ImageSource::Theme(t) => super::super::theme_icons::decode(t).map(|(name, _)| (name.to_owned(), match c.size.w.rule { SizeRule::Fixed(w) => w, _ => 0.0 }, spec.tint.unwrap_or(rustam_style::Role::Text.color()))), _ => None },
                _ => None,
            }).unwrap_or_else(|| panic!("{key:?} has an icon"))
        };
        let (name, side, tint) = icon_of(pin_key());
        assert_eq!((name.as_str(), side, tint.a), (super::super::theme_icons::PIN, 31.0, 115));
        assert_eq!(icon_of(delete_key()), ("user-trash-symbolic".to_owned(), 16.0, rustam_style::Role::Danger.color()));
        assert_eq!(icon_of(folder_key()).0.as_str(), super::super::theme_icons::FOLDER);
        assert_eq!(icon_of(folder_key()).1, 20.0);
        assert_eq!((icon_of(reference_key()).0.as_str(), icon_of(reference_key()).1), (super::super::theme_icons::LINK, 16.0));
        assert_eq!(find(&unpinned, reference_key()).and_then(|n| n.behave.tooltip.as_deref()), Some("Copy reference"));
        // The old hub's pin, a picture alone, says what a click does.
        assert!(find(&page_node, pin_key()).is_some_and(|n| n.behave.tooltip.as_deref() == Some(if p.pinned { "Unpin" } else { "Pin" }) && !n.behave.disabled), "a working button has no reason");
        assert!(find(&page_node, archive_key()).is_some_and(|n| n.behave.tooltip.is_none() && !n.behave.disabled), "a working button has no reason");
        // The summary's text is the window's (#d8d8d8), the labels the old hub's dimmed grey (#8a8a8a).
        p.summary = "s".into();
        let page_node = page(&p, &r.ui.overview, None, None);
        assert_eq!(find(&page_node, summary_key().child_text("text")).map(colour), Some(Color { r: 0xd8, g: 0xd8, b: 0xd8, a: 255 }));
        assert_eq!(find(&page_node, Key::from_text("ov-summary-label")).map(colour), Some(Color { r: 0x8a, g: 0x8a, b: 0x8a, a: 255 }));
    }
    #[test]
    fn pin_and_archive_call_the_registry_with_the_other_value_each_time_the_model_changes() {
        let mut r = rig(true);
        click(&mut r, pin_key());
        assert_eq!(calls(&r), ["pin /tmp/p true"]);
        // The page does not pretend it is saved: it still says Pin until the new model comes.
        assert!(!r.ui.model.projects[0].pinned);
        with_model(&mut r, project(true, "old summary"));
        click(&mut r, pin_key());
        assert_eq!(calls(&r), ["pin /tmp/p true", "pin /tmp/p false"]);
        click(&mut r, archive_key());
        assert_eq!(calls(&r)[2], "archive /tmp/p true");
        // Script and menu are the same acts.
        r.ui.run_script(ScriptAction::OverviewArchive, &mut r.cx);
        assert_eq!(calls(&r)[3], "archive /tmp/p true");
        r.ui.run_script(ScriptAction::Menu(crate::ui::menu::RowKind::Project, 0), &mut r.cx);
        assert!(r.ui.laid.get(menu_key()).is_some() && r.ui.laid.get(item_key(0)).is_some_and(|i| !i.behave.disabled));
        r.ui.run_script(ScriptAction::MenuItem(0), &mut r.cx);
        assert_eq!(calls(&r)[4], "pin /tmp/p false");
        assert!(r.ui.laid.get(project_key(0)).is_some());
    }
    #[test]
    fn the_registry_error_is_a_message() {
        let mut r = rig(true);
        r.ui.registry = Gate::granted(Box::new(|| Err("boom".to_string())));
        click(&mut r, title_key());
        r.ui.event(InputEvent::Key { raw: 1, keysym: 0x78, unshifted: 0x78, base: 0x78, keypad: false, text: Some("x".into()), mods: Modifiers::default(), pressed: true, repeat: false }, &mut r.cx);
        press(&mut r, 0xff0d, None);
        assert_eq!(r.ui.toasts.current(), Some(("Could not save the title: boom", true)));
    }
    /// The overview's field holds the keyboard while it is edited, as one holder among the window's places: Ctrl+Shift+F
    /// gives it to the search field, and the field is left and saved by that move, in the same event.
    #[test]
    fn the_overviews_field_is_one_holder_and_a_combination_that_moves_the_keyboard_leaves_and_saves_it() {
        use crate::ui::{Holder, Keyboard, keyboard::tests::one_holder};
        let mut r = rig(true);
        click(&mut r, title_key());
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Overview));
        typed(&mut r, "Chord");
        let mods = Modifiers { ctrl: true, shift: true, ..Modifiers::default() };
        for pressed in [true, false] { r.ui.event(InputEvent::Key { raw: 6, keysym: 0x46, unshifted: 0x66, base: 0x66, keypad: false, text: None, mods, pressed, repeat: false }, &mut r.cx); }
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Search), "Ctrl+Shift+F: the search field");
        assert_eq!(calls(&r), ["title /tmp/p Some(\"Chord\")"], "the title left by the move is saved");
        click(&mut r, title_key());
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Overview), "a click on the title takes it from the search");
        r.ui.event(InputEvent::KeyboardFocus(false), &mut r.cx);
        assert_eq!(one_holder(&r.ui), Keyboard::Has(Holder::Window), "the window lost the keyboard: the field is left");
    }
    #[test]
    fn the_title_saves_on_enter_and_on_leaving_and_not_on_escape_or_when_empty() {
        let mut r = rig(true);
        click(&mut r, title_key());
        assert!(r.ui.overview.edit.is_some());
        typed(&mut r, "New");
        press(&mut r, 0xff0d, None);
        assert!(r.ui.overview.edit.is_none());
        assert_eq!(calls(&r), ["title /tmp/p Some(\"New\")"]);
        // Esc: nothing is written, the window does not quit.
        click(&mut r, title_key());
        typed(&mut r, "Other");
        press(&mut r, 0xff1b, None);
        assert!(r.ui.overview.edit.is_none() && calls(&r).len() == 1 && !r.cx.take_quit());
        // Empty: ignored.
        click(&mut r, title_key());
        press(&mut r, 0xff08, None);
        press(&mut r, 0xff0d, None);
        assert_eq!(calls(&r).len(), 1);
        // Leaving by a click elsewhere saves.
        click(&mut r, title_key());
        typed(&mut r, "Third");
        click_at(&mut r, 900.0, 900.0);
        assert!(r.ui.overview.edit.is_none());
        assert_eq!(calls(&r)[1], "title /tmp/p Some(\"Third\")");
        // The script: enter, replace, Enter.
        r.ui.run_script(ScriptAction::OverviewTitle("Scripted".into()), &mut r.cx);
        assert_eq!(calls(&r)[2], "title /tmp/p Some(\"Scripted\")");
    }
    /// The page goes while the field has the keyboard (another project chosen without a click: the model, a key, a
    /// command): the field is left and saved at the end of that event, never by a rebuild.
    #[test]
    fn a_rebuild_or_a_new_model_without_a_change_of_the_selection_writes_nothing() {
        let mut r = two_projects();
        editing(&mut r);
        r.ui.rebuild(&mut r.cx);
        let mut model = r.ui.model.clone();
        model.projects[1].subtitle = "changed".into();
        assert!(r.ui.apply_model(model, &mut r.cx));
        r.ui.wake(&mut r.cx);
        assert!(r.ui.overview.edit.is_some() && calls(&r).is_empty(), "the page is shown: nothing left the field");
    }
    /// w116: the dialog of the row menu's "Delete…" takes the keyboard, so the title's field is left and saved as the old hub's
    /// entry on the leave of its focus — Cancel finds the page with its label, the new title written once.
    #[test]
    fn the_delete_dialog_takes_the_keyboard_so_cancel_finds_the_title_saved_and_its_field_gone() {
        let mut r = two_projects();
        let c = r.calls.clone();
        r.ui.registry = Gate::granted(Box::new(move || Ok(Box::new(Rec(c.clone())) as Box<dyn Sink>))).with_delete();
        editing(&mut r);
        r.ui.run_script(ScriptAction::Menu(crate::ui::menu::RowKind::Project, 0), &mut r.cx);
        let delete = r.ui.menu.as_ref().and_then(|m| m.items.iter().position(|i| i.label == "Delete…")).expect("the row's menu has Delete…");
        assert!(r.ui.overview.edit.is_some(), "the menu leaves the field as it is");
        r.ui.run_script(ScriptAction::MenuItem(delete), &mut r.cx);
        assert!(r.ui.dialog.is_some(), "the question is asked");
        assert!(r.ui.overview.edit.is_none(), "the dialog took the keyboard: the field is left");
        assert_eq!(calls(&r).iter().filter(|c| c.starts_with("title ")).cloned().collect::<Vec<_>>(), ["title /tmp/p Some(\"New\")"], "and saved");
        r.ui.run_script(ScriptAction::DialogKey(0xff1b), &mut r.cx);
        assert!(r.ui.dialog.is_none() && r.ui.overview.edit.is_none(), "Cancel: the page shows its label");
        assert_eq!(calls(&r).iter().filter(|c| c.starts_with("title ")).count(), 1, "written once");
    }
    /// Project 0 (`/tmp/p`, a conversation with a transcript, row 9) and project 5 (`/tmp/q`); the page of project 0 shows.
    fn two_projects() -> Rig {
        let mut r = rig(true);
        let mut other = project(false, "");
        (other.id, other.name, other.path, other.dir) = (5, "q".into(), "~/q".into(), "/tmp/q".into());
        let mut model = r.ui.model.clone();
        model.projects.push(other);
        model.index.projects = vec![crate::ui::search::ProjectText { id: 5, name: "q".into(), path: "~/q".into(), title: String::new(), summary: String::new(), tags: Vec::new() }];
        model.sessions.push(crate::ui::model::SessionRow { id: 9, project_id: 0, name: "talk".into(), subtitle: String::new(), live: false, status: Status::Idle,
            time: String::new(), terminal: None, card: None, own: None, claude: Some("c-9".into()), transcript: Some("/tmp/p/c-9.jsonl".into()), foreign_pid: None });
        r.ui.apply_model(model, &mut r.cx);
        r
    }
    /// The page of project 0 again, its title being edited to "New".
    fn editing(r: &mut Rig) {
        (r.ui.state.selected_project, r.ui.state.selected_session, r.ui.state.reading) = (0, None, None);
        r.ui.sync_pane(false);
        r.ui.rebuild(&mut r.cx);
        click(r, title_key());
        typed(r, "New");
        assert!(r.ui.overview.edit.is_some() && calls(r).is_empty());
    }
    /// A5b-13: the field is saved by the change of the selection itself (`Ui::reselect`), on every path that takes its page
    /// away, before any later event, wake or rebuild; its input method goes with it.
    #[test]
    fn every_change_of_the_selection_saves_the_field_at_the_change() {
        let transcript = crate::ui::test_dir::TestDir::new("k3", "overview-read").file("c-9.jsonl");
        std::fs::write(&*transcript, "{}\n").unwrap();
        let saved = |r: &mut Rig, path: &str| {
            assert!(r.ui.overview.edit.is_none(), "{path}: the field is left with its page");
            assert!(calls(r).contains(&"title /tmp/p Some(\"New\")".to_string()), "{path}: saved at the change, {:?}", calls(r));
            assert!(matches!(r.cx.take_ime(), Some(None)), "{path}: its input method goes");
            r.calls.borrow_mut().clear();
        };
        let mut r = two_projects();
        r.ui.model.sessions.iter_mut().find(|s| s.id == 9).unwrap().transcript = Some(transcript.to_path_buf());
        editing(&mut r);
        r.ui.run_script(ScriptAction::SelectProject(1), &mut r.cx);
        saved(&mut r, "script select-project");
        editing(&mut r);
        r.ui.run_script(ScriptAction::SelectSession(0), &mut r.cx);
        saved(&mut r, "script select-session");
        editing(&mut r);
        // The saved conversation is in the keys' ring with its group open.
        r.ui.state.sessions_open = true;
        r.ui.run_script(ScriptAction::StepSession(1), &mut r.cx);
        saved(&mut r, "the keys' next session");
        editing(&mut r);
        r.ui.search.editor.set_text("q");
        r.ui.script_search_pick(0, &mut r.cx);
        assert_eq!(r.ui.state.selected_project, 5, "the search chose project q");
        saved(&mut r, "a search result");
        r.ui.search.editor.set_text("");
        editing(&mut r);
        r.ui.run_script(ScriptAction::Menu(crate::ui::menu::RowKind::Session, 0), &mut r.cx);
        let read = r.ui.menu.as_ref().and_then(|m| m.items.iter().position(|i| i.label == "Read")).expect("the row's menu has Read");
        r.ui.run_script(ScriptAction::MenuItem(read), &mut r.cx);
        assert_eq!(r.ui.state.selected_session, Some(9), "the menu's Read chose the row");
        saved(&mut r, "the menu's Read");
        editing(&mut r);
        r.ui.event(InputEvent::KeyboardFocus(true), &mut r.cx);
        let (x, y) = centre(&r, project_key(5));
        r.ui.event(InputEvent::PointerMove { x, y }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut r.cx);
        saved(&mut r, "a click on another project");
        editing(&mut r);
        let c = r.calls.clone();
        r.ui.registry = Gate::granted(Box::new(move || Ok(Box::new(Rec(c.clone())) as Box<dyn Sink>))).with_delete();
        r.ui.delete_project_now(0, &mut r.cx);
        assert_eq!(r.ui.state.selected_project, 5, "the deletion chose the other project");
        // w104: the deleted project's field is dropped, as Esc drops it — its text is not written to the gone record.
        assert!(r.ui.overview.edit.is_none(), "the deletion: the field is left with its page");
        assert!(!calls(&r).iter().any(|c| c.starts_with("title ")), "the deletion: the title is not written, {:?}", calls(&r));
        assert!(matches!(r.cx.take_ime(), Some(None)), "the deletion: its input method goes");
        r.calls.borrow_mut().clear();
        // The project gone from the model: another one is chosen, or none is left under the same id.
        editing(&mut r);
        let mut model = r.ui.model.clone();
        model.projects.retain(|p| p.id == 0);
        r.ui.apply_model(model, &mut r.cx);
        assert!(r.ui.overview.edit.is_some() && calls(&r).is_empty(), "the other project went: the page stays");
        let mut model = r.ui.model.clone();
        model.projects.clear();
        r.ui.apply_model(model, &mut r.cx);
        assert_eq!(r.ui.state.selected_project, 0, "no project is left to choose: the id stays");
        saved(&mut r, "the project gone from the model");
    }
    #[test]
    fn the_summary_saves_when_the_field_is_left_and_only_if_it_changed() {
        let mut r = rig(true);
        click(&mut r, summary_key());
        assert!(r.ui.overview.edit.is_some());
        click(&mut r, title_key());
        assert!(calls(&r).is_empty(), "left with the text unchanged: nothing is written");
        press(&mut r, 0xff1b, None);
        click(&mut r, summary_key());
        typed(&mut r, " more");
        press(&mut r, 0xff0d, None);
        assert!(r.ui.overview.edit.is_some(), "Enter in the summary is a new line, not the end of the field");
        assert!(calls(&r).is_empty(), "nothing is written before the field is left");
        click_at(&mut r, 900.0, 900.0);
        assert_eq!(calls(&r), ["summary /tmp/p \"old summary more\\n\""]);
        r.ui.run_script(ScriptAction::OverviewSummary("fresh".into()), &mut r.cx);
        assert_eq!(calls(&r)[1], "summary /tmp/p \"fresh\"");
    }
    /// w118: the summary's text of three lines in a window that measures with a real font (DejaVu), or `None` without it.
    const LINES: &str = "first line here\nsecond line of text\nthird";
    fn lines_rig() -> Option<Rig> {
        use std::path::Path;
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return None; }
        let mut r = rig(true);
        r.cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, std::time::Instant::now());
        with_model(&mut r, project(false, LINES));
        r.ui.resize(Size { w: 1405, h: 942 }, 120, &mut r.cx);
        Some(r)
    }
    fn summary_editor(r: &mut Rig) -> &mut Editor { &mut r.ui.overview.edit.as_mut().filter(|e| e.field == Field::Summary).expect("the summary is edited").editor }
    /// The window's point of the place before the character `col` of the line `line` of the summary, as the layout puts the
    /// caret there (the field takes the keyboard for the measure, and is left again: Esc, its text unchanged).
    fn summary_place(r: &mut Rig, line: usize, col: usize) -> (f64, f64) {
        assert!(r.ui.begin_edit(Field::Summary, &mut r.cx));
        summary_editor(r).set_caret(Pos { line, col }, false);
        r.ui.rebuild(&mut r.cx);
        let a = crate::ui::caret::ime_area(&r.ui.root, &r.ui.laid, summary_key().child_text("text"), 120, &r.cx).unwrap().rect;
        r.ui.end_edit(false, &mut r.cx);
        r.ui.rebuild(&mut r.cx);
        (f64::from(a.x0), f64::from(a.y0 + a.y1) / 2.0)
    }
    fn button_at(r: &mut Rig, (x, y): (f64, f64), pressed: bool) { r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed }, &mut r.cx); }
    fn later(r: &mut Rig) { let t = r.cx.now() + std::time::Duration::from_millis(1000); r.cx.set_now(t); }
    /// A click in the middle of the summary's second line, the field not edited: the field takes the keyboard with the caret at
    /// that place (not at the end of the text, where the field's own click puts it), nothing selected.
    #[test]
    fn a_click_in_the_middle_of_the_summarys_second_line_puts_the_caret_there() {
        let Some(mut r) = lines_rig() else { return };
        let at = summary_place(&mut r, 1, 7);
        assert!(r.ui.overview.edit.is_none());
        click_at(&mut r, at.0, at.1);
        let e = summary_editor(&mut r);
        assert_eq!((e.caret(), e.selection()), (Pos { line: 1, col: 7 }, None), "\"second |line\"");
        assert!(r.cx.take_copies().is_empty(), "nothing selected: the primary selection is left alone");
    }
    /// A drag from the first line to the third selects across the lines, the selection is drawn on the selection's ground
    /// under the text (`SELECTION_BG`, as every field), and its text goes to the primary selection when the button goes up.
    #[test]
    fn a_drag_in_the_summary_selects_across_lines_on_the_selection_ground() {
        let Some(mut r) = lines_rig() else { return };
        let (from, to) = (summary_place(&mut r, 0, 6), summary_place(&mut r, 2, 3));
        r.cx.take_copies();
        r.ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut r.cx);
        button_at(&mut r, from, true);
        r.ui.event(InputEvent::PointerMove { x: to.0, y: to.1 }, &mut r.cx);
        assert_eq!(summary_editor(&mut r).selected_text().as_deref(), Some("line here\nsecond line of text\nthi"), "the selection follows the pointer");
        let (spec, _) = crate::ui::caret::laid_text(&r.ui.root, &r.ui.laid, summary_key().child_text("text")).unwrap();
        assert_eq!(spec.caret.as_ref().and_then(|c| c.selection).map(|s| s.2), Some(rustam_style::Role::TextSelection.color()), "drawn on the selection's ground");
        button_at(&mut r, to, false);
        assert_eq!(r.cx.take_copies(), vec![(Board::Primary, "line here\nsecond line of text\nthi".to_string())]);
        r.ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut r.cx);
        assert_eq!(summary_editor(&mut r).selected_text().as_deref(), Some("line here\nsecond line of text\nthi"), "the button is up: a move selects nothing more");
    }
    /// Two clicks select the word, three the line on screen; Shift+click carries the selection from the caret to the place.
    #[test]
    fn two_clicks_in_the_summary_select_the_word_three_the_line_and_shift_click_extends() {
        let Some(mut r) = lines_rig() else { return };
        let (word, shift_to) = (summary_place(&mut r, 1, 2), summary_place(&mut r, 2, 3));
        click_at(&mut r, word.0, word.1);
        click_at(&mut r, word.0, word.1);
        assert_eq!(summary_editor(&mut r).selected_text().as_deref(), Some("second"), "two clicks: the word");
        assert_eq!(r.cx.take_copies(), vec![(Board::Primary, "second".to_string())]);
        click_at(&mut r, word.0, word.1);
        assert_eq!(summary_editor(&mut r).selected_text().as_deref(), Some("second line of text"), "three: the line on screen");
        later(&mut r);
        click_at(&mut r, word.0, word.1);
        assert_eq!(summary_editor(&mut r).selection(), None, "a click later: the caret again");
        later(&mut r);
        r.ui.event(InputEvent::Modifiers(Modifiers { shift: true, ..Modifiers::default() }), &mut r.cx);
        click_at(&mut r, shift_to.0, shift_to.1);
        r.ui.event(InputEvent::Modifiers(Modifiers::default()), &mut r.cx);
        assert_eq!(summary_editor(&mut r).selected_text().as_deref(), Some("cond line of text\nthi"), "Shift: from the caret to the place");
    }
    /// The window letting the gesture go (the pointer leaves it) ends the drag in the summary: its selection goes to the
    /// primary selection and a move after it selects nothing more.
    #[test]
    fn a_leave_ends_the_drag_in_the_summary() {
        let Some(mut r) = lines_rig() else { return };
        let (from, to) = (summary_place(&mut r, 0, 0), summary_place(&mut r, 0, 5));
        r.cx.take_copies();
        button_at(&mut r, from, true);
        r.ui.event(InputEvent::PointerMove { x: to.0, y: to.1 }, &mut r.cx);
        r.ui.event(InputEvent::PointerLeave, &mut r.cx);
        assert_eq!(r.cx.take_copies(), vec![(Board::Primary, "first".to_string())]);
        r.ui.event(InputEvent::PointerMove { x: from.0, y: from.1 + 40.0 }, &mut r.cx);
        assert_eq!(summary_editor(&mut r).selected_text().as_deref(), Some("first"), "the gesture is over");
    }
    /// A summary of 200 lines in a window too low for it, with the press at its first line: the rig, the page's rectangle and the
    /// point of the press (`None` without the fonts).
    fn long_rig() -> Option<(Rig, rustam_tree::RectPx, (f64, f64))> {
        use std::path::Path;
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return None; }
        let mut r = rig(true);
        r.cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, std::time::Instant::now());
        let text = (0..200).map(|i| format!("line number {i}")).collect::<Vec<_>>().join("\n");
        with_model(&mut r, project(false, &text));
        r.ui.resize(Size { w: 1405, h: 600 }, 120, &mut r.cx);
        let from = summary_place(&mut r, 0, 3);
        let area = r.ui.laid.get(scroll_key()).unwrap().rect;
        r.cx.take_copies();
        r.ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut r.cx);
        button_at(&mut r, from, true);
        Some((r, area, from))
    }
    fn page_offset(r: &Rig) -> i32 { r.ui.state.tree.scroll.get(&scroll_key()).map_or(0, |o| o.y) }
    fn selection_end(r: &mut Rig) -> usize { summary_editor(r).caret().line }
    /// The pointer below the page with the button held: the page scrolls by the distance the pointer is out and the selection
    /// runs on to the edge of the page; held still there, every moment of the press (the loop's slot) scrolls on without a pointer
    /// event, until the end of the page, where the moment is gone.
    #[test]
    fn a_pointer_held_below_the_page_scrolls_it_and_runs_the_summary_selection_on() {
        let Some((mut r, area, from)) = long_rig() else { return };
        assert!(r.ui.overview_edge_due().is_none(), "inside: no moment");
        assert_eq!(page_offset(&r), 0);
        // Far out, so that a step is long and the end of the page is a few moments away.
        let below = f64::from(area.bottom()) + 1500.0;
        r.ui.event(InputEvent::PointerMove { x: from.0, y: below }, &mut r.cx);
        let (o1, e1) = (page_offset(&r), selection_end(&mut r));
        assert!(o1 > 0, "the page scrolled after the pointer ({o1})");
        assert!(e1 > 0, "the selection ran on ({e1})");
        let due = r.ui.overview_edge_due().expect("out and scrolled: the moment of the next step");
        assert!(r.ui.due().is_some_and(|t| t <= due), "the moment goes to the loop's slot");
        r.ui.timer(due, &mut r.cx);
        let (o2, e2) = (page_offset(&r), selection_end(&mut r));
        assert!(o2 > o1 && e2 > e1, "the moment scrolls on without a pointer event ({o1} {o2} {e1} {e2})");
        let next = r.ui.overview_edge_due().expect("still out: the next moment");
        assert!(next > due);
        let mut at = next;
        for _ in 0..5000 {
            let Some(t) = r.ui.overview_edge_due() else { break };
            at = t;
            r.ui.timer(t, &mut r.cx);
        }
        assert!(r.ui.overview_edge_due().is_none(), "the end of the page: no moment");
        let end = page_offset(&r);
        assert!(end >= o2 && selection_end(&mut r) >= e2, "the page's end is the farthest it goes");
        r.ui.timer(at + std::time::Duration::from_millis(100), &mut r.cx);
        assert_eq!(page_offset(&r), end, "a slot that comes later does nothing");
    }
    /// The wheel scrolls the page under a still pointer with the button held: the selection's moving end goes to the text now
    /// under the pointer, the anchor stays (the press's line).
    #[test]
    fn the_wheel_under_a_still_pointer_carries_the_summary_selection_on() {
        let Some((mut r, _, from)) = long_rig() else { return };
        let before = selection_end(&mut r);
        r.ui.event(InputEvent::Wheel { x: from.0, y: from.1, horizontal_steps: 0.0, vertical_steps: 10.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut r.cx);
        assert!(page_offset(&r) > 0, "the wheel scrolled the page");
        let (end, anchor) = (selection_end(&mut r), summary_editor(&mut r).selection().map(|(a, b)| a.line.min(b.line)));
        assert!(end > before + 3, "the end followed the text under the pointer ({before} -> {end})");
        assert_eq!(anchor, Some(0), "the anchor stayed at the press (the first line)");
    }
    /// The button up, back inside the page, and the pointer leaving the window each take the moment away.
    #[test]
    fn the_summary_presss_moment_goes_with_the_release_the_return_and_the_leave() {
        let Some((mut r, area, from)) = long_rig() else { return };
        let below = f64::from(area.bottom()) + 60.0;
        r.ui.event(InputEvent::PointerMove { x: from.0, y: below }, &mut r.cx);
        assert!(r.ui.overview_edge_due().is_some());
        r.ui.event(InputEvent::PointerMove { x: from.0, y: from.1 }, &mut r.cx);
        assert!(r.ui.overview_edge_due().is_none(), "back inside: no moment");
        r.ui.event(InputEvent::PointerMove { x: from.0, y: below }, &mut r.cx);
        let due = r.ui.overview_edge_due().expect("out again");
        button_at(&mut r, (from.0, below), false);
        assert!(r.ui.overview_edge_due().is_none(), "the button up: no moment");
        let o = page_offset(&r);
        r.ui.timer(due, &mut r.cx);
        assert_eq!(page_offset(&r), o, "the moment is not kept");
        button_at(&mut r, from, true);
        r.ui.event(InputEvent::PointerMove { x: from.0, y: below }, &mut r.cx);
        assert!(r.ui.overview_edge_due().is_some());
        r.ui.event(InputEvent::PointerLeave, &mut r.cx);
        assert!(r.ui.overview_edge_due().is_none(), "the leave: no moment");
    }
    /// A dialog opens (from the keyboard) while the button is held below the page: the press is the field's, and the field is
    /// left with the dialog's opening (`open_dialog`), so the press and its moment go with it; the release the dialog takes
    /// cannot leave the page scrolling on under it.
    #[test]
    fn a_dialog_opened_during_the_drag_takes_the_press_and_its_moment_with_the_field() {
        use super::super::dialog::{Button, Dialog, DialogAct};
        let Some((mut r, area, from)) = long_rig() else { return };
        let below = f64::from(area.bottom()) + 1500.0;
        r.ui.event(InputEvent::PointerMove { x: from.0, y: below }, &mut r.cx);
        let due = r.ui.overview_edge_due().expect("out and scrolled: the moment of the next step");
        assert!(r.ui.summary_held());
        r.ui.open_dialog(Dialog::alert("t", "b", vec![Button { label: "OK".into(), act: DialogAct::Close, danger: false }]), &mut r.cx);
        assert!(!r.ui.summary_held() && r.ui.overview_edge_due().is_none(), "the press and its moment are gone");
        let offset = page_offset(&r);
        r.ui.timer(due, &mut r.cx);
        button_at(&mut r, (from.0, below), false);
        r.ui.timer(due + std::time::Duration::from_secs(1), &mut r.cx);
        assert_eq!(page_offset(&r), offset, "the page does not scroll on under the dialog");
    }
    /// The right button opens a menu elsewhere in the window: the field does not stay open under it, and its text is saved.
    #[test]
    fn a_right_button_press_outside_the_field_leaves_and_saves_it_as_the_left_one_does() {
        let mut r = rig(true);
        click(&mut r, summary_key());
        typed(&mut r, "ab");
        let (x, y) = centre(&r, summary_key());
        r.ui.event(InputEvent::PointerButton { x, y, button: 0x111, pressed: true }, &mut r.cx);
        assert!(r.ui.overview.edit.is_some(), "a right press inside the field keeps it");
        r.ui.event(InputEvent::PointerButton { x: 900.0, y: 900.0, button: 0x111, pressed: true }, &mut r.cx);
        assert!(r.ui.overview.edit.is_none(), "a right press outside leaves it");
        assert_eq!(calls(&r), ["summary /tmp/p \"old summaryab\""]);
    }
    #[test]
    fn a_new_model_does_not_touch_the_text_of_the_field_that_has_the_keyboard() {
        let mut r = rig(true);
        click(&mut r, summary_key());
        typed(&mut r, "ab");
        with_model(&mut r, project(true, "changed outside"));
        let text = r.ui.overview.edit.as_ref().map(|e| e.editor.text());
        assert_eq!(text.as_deref(), Some("old summaryab"));
        assert!(r.ui.laid.get(summary_key()).is_some());
        // Leaving saves the typed text, not the one that came.
        click_at(&mut r, 900.0, 900.0);
        assert_eq!(calls(&r), ["summary /tmp/p \"old summaryab\""]);
        // Another project selected: the field is left and saved for the project it belonged to.
        click(&mut r, summary_key());
        typed(&mut r, "z");
        let mut next = r.ui.model.clone();
        next.projects.push(ProjectRow { id: 7, dir: "/tmp/q".into(), name: "q".into(), ..project(false, "") });
        r.ui.apply_model(next, &mut r.cx);
        // The choice itself leaves the field (`Ui::reselect`).
        assert!(r.ui.select_project(7, &mut r.cx));
        assert!(r.ui.overview.edit.is_none());
        assert_eq!(calls(&r)[1], "summary /tmp/p \"changed outsidez\"");
    }
    #[test]
    fn the_path_goes_to_the_clipboard_and_the_files_open_with_xdg_open() {
        let mut r = rig(true);
        click(&mut r, path_key());
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, "/tmp/p".to_string())]);
        assert_eq!(r.ui.toasts.current(), Some(("Path copied!", false)));
        click(&mut r, file_key(0));
        click(&mut r, folder_key());
        assert_eq!(*r.spawned.borrow(), vec![("xdg-open".to_string(), vec!["/tmp/p/RESUME.md".to_string()]), ("xdg-open".to_string(), vec!["/tmp/p".to_string()])]);
        r.ui.run_script(ScriptAction::OverviewCopyPath, &mut r.cx);
        assert_eq!(r.cx.take_copies().len(), 1);
    }
    #[test]
    fn the_script_words_parse() {
        let list = parse_script("overview-pin;overview-archive;overview-title New name;overview-summary a\\nb;overview-copy-path").unwrap();
        assert!(matches!(list[0], ScriptAction::OverviewPin) && matches!(list[1], ScriptAction::OverviewArchive) && matches!(list[4], ScriptAction::OverviewCopyPath));
        assert!(matches!(&list[2], ScriptAction::OverviewTitle(t) if t == "New name") && matches!(&list[3], ScriptAction::OverviewSummary(t) if t == "a\nb"));
    }
    #[test]
    fn the_new_script_words_parse() {
        let list = parse_script("overview-regenerate;overview-reference;overview-send").unwrap();
        assert!(matches!(list[..], [ScriptAction::OverviewRegenerate, ScriptAction::OverviewReference, ScriptAction::OverviewSend]));
    }
    #[test]
    fn copy_reference_puts_the_projects_reference_on_the_clipboard_with_the_message() {
        let mut r = rig(false);
        let asked: Calls = Rc::default();
        let log = asked.clone();
        r.ui.link.hooks.reference = Box::new(move |subject| match subject {
            super::super::conversation::Subject::Project(dir) => { log.borrow_mut().push(dir.display().to_string()); Ok(format!("project {}", dir.display())) }
            super::super::conversation::Subject::Session(_) => Err("not a project".into()),
        });
        click(&mut r, reference_key());
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, "project /tmp/p".to_string())]);
        assert_eq!(toast_of(&r), Some(("Reference copied".to_string(), false)));
        assert_eq!(*asked.borrow(), ["/tmp/p"], "no right to write is needed for it");
        r.ui.run_script(ScriptAction::OverviewReference, &mut r.cx);
        assert_eq!(r.cx.take_copies().len(), 1);
        // A reference that cannot be made is the menu's message.
        r.ui.link.hooks.reference = Box::new(|_| Err("the project is not in the list".into()));
        dismiss(&mut r); dismiss(&mut r);
        click(&mut r, reference_key());
        assert!(r.cx.take_copies().is_empty());
        assert_eq!(toast_of(&r), Some(("No reference: the project is not in the list".to_string(), true)));
    }
    #[test]
    fn send_to_session_asks_a_live_session_or_offers_a_list_or_says_there_is_none() {
        let mut r = rig(false);
        let asked: Calls = Rc::default();
        let log = asked.clone();
        r.ui.link.hooks.reference = Box::new(move |subject| match subject {
            super::super::conversation::Subject::Project(dir) => { log.borrow_mut().push(dir.display().to_string()); Ok(format!("project {}", dir.display())) }
            super::super::conversation::Subject::Session(_) => Err("not a project".into()),
        });
        assert!(r.ui.pane.is_none());
        click(&mut r, send_key());
        assert_eq!(toast_of(&r), Some(("No live session tabs".to_string(), true)));
        assert!(asked.borrow().is_empty());
        dismiss(&mut r);
        // The window's observer connections, recorded: which session is asked what.
        let sent: Rc<RefCell<Vec<(String, Message)>>> = Rc::default();
        let log = sent.clone();
        r.ui.link.hooks.send = Some(Box::new(move |id, message| { log.borrow_mut().push((id.to_owned(), message)); Ok(()) }));
        let ask = |id: u64| Message::Paste(rustam_proto::Paste { id, text: "project /tmp/p".into(), wait: false, terminal: false });
        let row = |id: u64, name: &str, terminal: &str| crate::ui::model::SessionRow { id, project_id: 0, name: name.into(), subtitle: String::new(), live: true, status: Status::Idle, time: String::new(), terminal: Some(terminal.into()), card: None, own: None, claude: None, transcript: None, foreign_pid: None };
        // One live session whose terminal is not on screen (the page is shown): it is asked at once.
        r.ui.model.sessions.push(row(1, "Work tab", "s1"));
        click(&mut r, send_key());
        assert!(r.ui.pane.is_none());
        assert_eq!(*sent.borrow(), [("s1".to_string(), ask(1))]);
        assert_eq!(*asked.borrow(), ["/tmp/p"], "the project's reference is the text asked to be pasted");
        assert!(r.cx.take_copies().is_empty(), "it goes to the session, not to the clipboard");
        assert!(!r.ui.toasts.is_shown(), "nothing is told before the session answers");
        // the session took it: the original's message with the original's label of the session
        r.ui.session_event(SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: 1, refused: None }), &mut r.cx);
        assert_eq!(toast_of(&r), Some(("Sent to Work tab — /tmp/p".to_string(), false)));
        dismiss(&mut r);
        // the script's step; the session refuses with its reason (a question is up)
        r.ui.run_script(ScriptAction::OverviewSend, &mut r.cx);
        assert_eq!(sent.borrow().last(), Some(&("s1".to_string(), ask(2))));
        r.ui.session_event(SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: 2, refused: Some(rustam_inputbox::NOT_AT_INPUT.into()) }), &mut r.cx);
        assert_eq!(toast_of(&r), Some((rustam_inputbox::NOT_AT_INPUT.to_string(), true)));
        dismiss(&mut r);
        // an answer nobody waits for (again, or of another session) says nothing
        r.ui.session_event(SessionEvent::Pasted("s1".into(), rustam_proto::Pasted { id: 2, refused: None }), &mut r.cx);
        r.ui.session_event(SessionEvent::Pasted("s9".into(), rustam_proto::Pasted { id: 1, refused: None }), &mut r.cx);
        assert!(!r.ui.toasts.is_shown());
        // Two live sessions: their list opens under the button, nothing is sent until one is chosen.
        r.ui.model.sessions.push(row(2, "Other", "s2"));
        click(&mut r, send_key());
        let shown = r.ui.menu.as_ref().map(|m| m.items.iter().map(|i| i.shown.clone().unwrap_or_default()).collect::<Vec<_>>());
        assert_eq!(shown, Some(vec!["Work tab — /tmp/p".to_string(), "Other — /tmp/p".to_string()]));
        assert_eq!(sent.borrow().len(), 2);
        r.ui.run_script(ScriptAction::MenuItem(1), &mut r.cx);
        assert!(r.ui.menu.is_none());
        assert_eq!(sent.borrow().last(), Some(&("s2".to_string(), ask(3))));
        r.ui.session_event(SessionEvent::Pasted("s2".into(), rustam_proto::Pasted { id: 3, refused: None }), &mut r.cx);
        assert_eq!(toast_of(&r), Some(("Sent to Other — /tmp/p".to_string(), false)));
    }
    #[test]
    fn regenerate_runs_once_at_a_time_and_its_result_goes_to_the_registry() {
        let mut r = rig(true);
        let started = fake_generator(&mut r);
        click(&mut r, regenerate_key());
        assert_eq!(*started.borrow(), [("claude".to_string(), PathBuf::from("/tmp/p"))], "the claude of the settings, in the project's folder");
        assert!(running(&r), "the button is held down and dimmed while Claude writes");
        // Its spinner turns before the label: a 16 px film of the spinner asset at 15 pictures a second.
        let films = rustam_tree::anim_rects(&r.ui.laid);
        let spinner = r.ui.laid.get(regenerate_key().child_text("spinner")).expect("the spinner is in the button");
        let label = r.ui.laid.get(regenerate_key().child_text("label")).expect("the label");
        assert!(spinner.rect.right() <= label.rect.x && spinner.rect.w == spinner.rect.h, "{:?} {:?}", spinner.rect, label.rect);
        assert_eq!(films.iter().filter(|(k, a, _, fps)| *k == regenerate_key().child_text("spinner") && *a == crate::anim::number(crate::anim::SPINNER) && *fps == 15).count(), 1);
        click(&mut r, regenerate_key());
        r.ui.run_script(ScriptAction::OverviewRegenerate, &mut r.cx);
        assert_eq!(started.borrow().len(), 1, "a second click does not start a second generator");
        assert!(calls(&r).is_empty() && !r.ui.toasts.is_shown());
        r.ui.summary_done(Path::new("/tmp/p"), Ok("Generated".into()), &mut r.cx);
        assert_eq!(calls(&r), ["generated /tmp/p \"old summary\" \"Generated\""]);
        assert_eq!(toast_of(&r), Some(("Summary updated".to_string(), false)));
        assert!(!running(&r) && !disabled(&r, regenerate_key()));
        assert!(r.ui.laid.get(regenerate_key().child_text("spinner")).is_none(), "done: the spinner is gone");
        assert!(rustam_tree::anim_rects(&r.ui.laid).iter().all(|(_, a, _, _)| *a != crate::anim::number(crate::anim::SPINNER)), "and its film with it");
        // A result that was not waited for changes nothing.
        r.ui.summary_done(Path::new("/tmp/p"), Ok("Again".into()), &mut r.cx);
        assert_eq!(calls(&r).len(), 1);
        // The next click starts it again.
        click(&mut r, regenerate_key());
        assert_eq!(started.borrow().len(), 2);
    }
    #[test]
    fn what_the_owner_types_meanwhile_stays_under_the_generated_text() {
        let mut r = rig(true);
        let started = fake_generator(&mut r);
        click(&mut r, regenerate_key());
        click(&mut r, summary_key());
        typed(&mut r, " mine");
        r.ui.summary_done(Path::new("/tmp/p"), Ok("Gen\n".into()), &mut r.cx);
        assert_eq!(started.borrow().len(), 1);
        assert_eq!(calls(&r), ["generated /tmp/p \"old summary mine\" \"Gen\\n\""], "the field's text is what the store weighs");
        let edit = r.ui.overview.edit.as_ref().expect("the field keeps the keyboard");
        assert_eq!(edit.editor.text(), "Gen\n\nold summary mine");
        assert_eq!(edit.editor.caret(), Pos { line: 2, col: 16 }, "the caret stays in the owner's text");
        assert_eq!(toast_of(&r), Some(("Summary added above your text".to_string(), false)));
        // Leaving with nothing more typed writes nothing more: the registry holds this text already.
        click_at(&mut r, 900.0, 900.0);
        assert_eq!(calls(&r).len(), 1);
        // A summary the owner did not touch is replaced in the field too.
        click(&mut r, regenerate_key());
        click(&mut r, summary_key());
        r.ui.overview.edit.as_mut().expect("field").editor.set_text("old summary");
        r.ui.summary_done(Path::new("/tmp/p"), Ok("Fresh".into()), &mut r.cx);
        assert_eq!(r.ui.overview.edit.as_ref().map(|e| e.editor.text()).as_deref(), Some("Fresh"));
        click_at(&mut r, 900.0, 900.0);
        assert_eq!(calls(&r).len(), 2, "nothing is written on leaving: the field holds what the registry has");
    }
    #[test]
    fn a_generator_error_is_its_message_and_gives_the_button_back() {
        let mut r = rig(true);
        fake_generator(&mut r);
        click(&mut r, regenerate_key());
        r.ui.summary_done(Path::new("/tmp/p"), Err("Claude timed out".into()), &mut r.cx);
        assert_eq!(toast_of(&r), Some(("Claude timed out".to_string(), true)));
        assert!(calls(&r).is_empty() && !running(&r) && !disabled(&r, regenerate_key()));
        // A generator that cannot start (no loop to bring its result) says so at once and holds nothing.
        dismiss(&mut r);
        r.ui.overview.summaries = Summaries::default();
        click(&mut r, regenerate_key());
        assert_eq!(toast_of(&r), Some(("Summary worker stopped".to_string(), true)));
        assert!(!running(&r) && !r.ui.overview.summaries.is_running(Path::new("/tmp/p")));
    }
    #[test]
    fn a_generator_error_for_a_project_not_shown_is_a_message_with_its_name() {
        let mut r = rig(true);
        fake_generator(&mut r);
        click(&mut r, regenerate_key());
        let name = r.ui.model.projects.iter().find(|p| p.dir == Path::new("/tmp/p")).map(|p| p.name.clone()).unwrap();
        let mut next = r.ui.model.clone();
        next.projects.push(ProjectRow { id: 7, dir: "/tmp/q".into(), name: "q".into(), ..project(false, "q summary") });
        r.ui.apply_model(next, &mut r.cx);
        r.ui.state.selected_project = 7;
        r.ui.rebuild(&mut r.cx);
        r.ui.summary_done(Path::new("/tmp/p"), Err("Claude timed out".into()), &mut r.cx);
        assert_eq!(toast_of(&r), Some((format!("Summary of {name}: Claude timed out"), true)));
        assert!(calls(&r).is_empty(), "nothing is written");
    }
    #[test]
    fn the_result_for_a_project_not_shown_is_written_without_touching_the_shown_page() {
        let mut r = rig(true);
        let started = fake_generator(&mut r);
        click(&mut r, regenerate_key());
        let mut next = r.ui.model.clone();
        next.projects.push(ProjectRow { id: 7, dir: "/tmp/q".into(), name: "q".into(), ..project(false, "q summary") });
        r.ui.apply_model(next, &mut r.cx);
        r.ui.state.selected_project = 7;
        r.ui.rebuild(&mut r.cx);
        assert!(!running(&r) && !disabled(&r, regenerate_key()), "the other project's button is free");
        click(&mut r, summary_key());
        typed(&mut r, "x");
        r.ui.summary_done(Path::new("/tmp/p"), Ok("Gen".into()), &mut r.cx);
        assert_eq!(calls(&r), ["generated /tmp/p \"old summary\" \"Gen\""], "written for its own project, with that project's text");
        assert!(!r.ui.toasts.is_shown(), "no message on another project's page");
        assert_eq!(r.ui.overview.edit.as_ref().map(|e| e.editor.text()).as_deref(), Some("q summaryx"), "the field of the shown project is untouched");
        // Back on the first project: nothing is running for it any more.
        r.ui.overview.edit = None;
        r.ui.state.selected_project = 0;
        r.ui.rebuild(&mut r.cx);
        assert!(!running(&r));
        click(&mut r, regenerate_key());
        assert_eq!(started.borrow().len(), 2);
    }
    #[test]
    fn without_the_right_the_generator_is_not_started() {
        let mut r = rig(false);
        let started = fake_generator(&mut r);
        assert!(disabled(&r, regenerate_key()) && r.ui.laid.get(off_key()).is_some());
        click(&mut r, regenerate_key());
        r.ui.run_script(ScriptAction::OverviewRegenerate, &mut r.cx);
        assert!(started.borrow().is_empty() && !r.ui.toasts.is_shown());
    }
    #[test]
    fn the_caret_and_the_selection_are_drawn_inside_the_text() {
        let mut e = Editor::new();
        e.set_text("ab\ncd");
        let (spans, caret) = edit_spans(&e, 13.0);
        assert_eq!(spans.iter().map(|s| s.text.as_str()).collect::<String>(), "ab\ncd", "the caret adds no text");
        assert_eq!(caret.map(|c| (c.span, c.at, c.color)), Some((spans.len(), 0, rustam_style::Role::Accent.color())), "it stands after the last span");
        e.select_all();
        let (spans, caret) = edit_spans(&e, 13.0);
        let selection = caret.and_then(|c| c.selection);
        let (from, to, ground) = selection.expect("a selection");
        assert_eq!((spans[from..to].iter().map(|s| s.text.as_str()).collect::<String>(), ground), ("ab\ncd".to_string(), rustam_style::Role::TextSelection.color()), "the selected spans, on the ground of a field with the keyboard");
        assert!(spans.iter().all(|s| s.color == rustam_style::Role::Text.color()), "the selected text keeps its colour (GTK's `selection {{ color: transparent }}`)");
        let (_, without) = edit_spans_with(&e, 13.0, Color { r: 0, g: 0, b: 0, a: 0 });
        assert_eq!(without.selection.map(|s| s.2), Some(rustam_style::Role::TextSelectionUnfocused.color()), "without the keyboard: the backdrop ground");
    }
}
