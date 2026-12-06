//! The chat panel: the conversation of the shown session's Claude Code as messages, right of its terminal, in the same
//! third column as the questions (`ask.rs`) and the reports (`report.rs`), one of the three at a time. A click on a
//! message scrolls the terminal to the place where Claude Code drew it.
//!
//! Who owns what:
//! - what the panel shows: the transcript of the shown live session's row (`SessionRow::transcript`), read and then
//!   followed by one thread while the panel is open (`rustam_data::follow::Follow`: an inotify watch of the file, never a
//!   look on a timer). Its news comes through a channel of the window's loop and is taken in `Ui::wake` (`take_chat`). The
//!   blocks are the reader's own reading (`transcript::Parse`): one rule of what a record says. The panel closed, the
//!   follow is dropped, and with it the thread;
//! - which kinds of messages are shown: `Chat.sorts`, one choice for every session, written to the window's state file
//!   (`WindowState::chat_kinds`) when the owner changes it. By default the owner's turns and Claude's text;
//! - whether the panel shows for a session: the window's memory (`Chat.opened`), as the reports'; its button and «×»
//!   open and close it. The questions and the reports stand over it while they are open (`Ui::right_panel`); opening it
//!   closes them, opening them closes it;
//! - what is laid out: only the messages in the view and a margin around it (`rustam_pager::Pager`, as the reader of a
//!   saved conversation): the heights it measured are kept, so a long conversation costs what its view shows;
//! - where a message is in the terminal: found at the click in the lines the window's own copy of the terminal holds
//!   (`find.rs`, `Pane::all_lines`), with no word to the session: the snapshot a session sends carries its history, so a
//!   session started by an older build is found the same way. The terminal scrolls there and the lines are selected
//!   (`Pane::show_lines`); when there is no such place the panel says why in its note line (`Chat.note`);
//! - the keyboard: the panel takes none. A press on it or on its button leaves the terminal the keyboard it had.
use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use calloop::{LoopHandle, channel};
use chrono::Local;
use rustam_data::follow::{Follow, News};
use rustam_data::store::transcript::{self, Block, Role, Transcript};
use rustam_pager::{Item, Pager};
use rustam_tree::{Align, AxisRule, Behave, Cursor, Edges, Fills, Flex, Justify, Key, Kind, Leaf, Measure, Node, Offset, ScrollAxis, ScrollSpec, SizeRule, Span, Stroke, TextSpec, logical_px};
use super::{Holder, Ui};
use super::markdown::{self, Doc};
use super::read_select::{CopyOf, Join, ReadSelect};
use super::report::Right;
use super::text::{MeasureCache, TextMeasure};
use super::icons::Chevron;
use super::widgets::{fill, fixed, chevron, icon_button, panel, text};
use crate::app::Cx;
use crate::i18n::{tr, tr_key, trf};
use crate::wl::Win;
use crate::wl::input::InputEvent;

mod find;

pub fn panel_key() -> Key { Key::from_text("chat-panel") }
pub fn button_key() -> Key { Key::from_text("chat-button") }
pub fn scroll_key() -> Key { Key::from_text("chat-scroll") }
fn close_key() -> Key { Key::from_text("chat-close") }
fn sort_key(sort: Sort) -> Key { Key::from_text("chat-kind").child_number(sort as u64) }
fn message_key(id: u64) -> Key { Key::from_text("chat-message").child_number(id) }
fn more_key(id: u64) -> Key { message_key(id).child_text("more") }
fn note_key() -> Key { Key::from_text("chat-note") }
fn newer_key() -> Key { Key::from_text("chat-newer") }

/// The panel's sizes, logical points.
const PAD: f32 = 10.0;
const CARD_PAD: f32 = 8.0;
const HEAD: f32 = 40.0;
/// A switch of a kind: its height, the gap between two switches, the padding over and under their rows.
const CHIP: f32 = 24.0;
const CHIP_GAP: f32 = 6.0;
const KINDS_PAD: f32 = 8.0;
/// A switch's padding left and right of its words.
const CHIP_SIDES: f32 = 19.0;
/// The padding over and under the note line's words.
const NOTE_PAD: f32 = 6.0;
const GAP: f32 = 8.0;
const ESTIMATE: f32 = 60.0;
const MARGIN: f32 = 240.0;
const SIZE: f32 = 13.0;
/// The «Show all» line under a folded message.
const MORE: f32 = 24.0;
/// The «↓ N new messages» line under the messages while new ones came out of the view.
const NEWER: f32 = 32.0;
/// A message longer than this many characters shows its start until it is unfolded.
const FOLD: usize = 1200;
/// What the note of a message that is only in the panel adds: how to take its text (`Ui::chat_event`).
const SELECT_HINT: &str = tr_key("Hold Shift and drag to select its text.");
/// The most blocks the panel keeps: the newest (a conversation of days has tens of thousands).
const KEEP: usize = 20_000;

/// The kinds of messages the switches tell apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort { You, Claude, Thinking, Tools, Output, Other }
const SORTS: [Sort; 6] = [Sort::You, Sort::Claude, Sort::Thinking, Sort::Tools, Sort::Output, Sort::Other];
impl Sort {
    fn of(role: Role) -> Self {
        match role {
            Role::User => Sort::You,
            Role::Assistant => Sort::Claude,
            Role::Thinking => Sort::Thinking,
            Role::Tool => Sort::Tools,
            Role::ToolResult | Role::Output => Sort::Output,
            Role::System | Role::Summary => Sort::Other,
        }
    }
    fn bit(self) -> u8 { 1 << self as u8 }
    /// Its word in the window's state file.
    fn name(self) -> &'static str {
        match self { Sort::You => "you", Sort::Claude => "claude", Sort::Thinking => "thinking", Sort::Tools => "tools", Sort::Output => "output", Sort::Other => "other" }
    }
    /// Its switch's label and the label over a message of it.
    fn label(self) -> &'static str {
        match self { Sort::You => tr_key("You"), Sort::Claude => "Claude", Sort::Thinking => tr_key("Thinking"), Sort::Tools => tr_key("Tool calls"), Sort::Output => tr_key("Tool output"), Sort::Other => tr_key("Other") }
    }
    /// What its switch shows or hides.
    fn what(self) -> &'static str {
        match self {
            Sort::You => tr_key("your messages"), Sort::Claude => tr_key("Claude's answers"), Sort::Thinking => tr_key("Claude's thinking (when the transcript keeps it)"),
            Sort::Tools => tr_key("the commands and tools Claude ran"), Sort::Output => tr_key("what the commands and tools printed"), Sort::Other => tr_key("Claude Code's notes and summaries"),
        }
    }
}
const DEFAULT_SORTS: u8 = 1 << Sort::You as u8 | 1 << Sort::Claude as u8;

/// What the panel has of its conversation.
#[derive(Debug, PartialEq)]
enum Body { Reading, Ready, Failed(String) }

/// One message laid out: its block's id and its height (device px, without the gap).
struct Card { id: u64, height: i32 }
#[derive(Default)]
struct Frame { scale: u32, first_y: i64, total: i64, cards: Vec<Card> }

pub struct Chat {
    /// The sessions the panel is open for.
    opened: BTreeSet<String>,
    /// The panel stands right of the terminal at this layout (`Ui::chat_prepare`).
    pub(super) showing: bool,
    /// The kinds shown, one bit each (`Sort::bit`).
    sorts: u8,
    /// The transcript shown and followed, and its follow (none in a window without a loop: read in place).
    source: Option<PathBuf>,
    follow: Option<Follow>,
    /// The number of the follow: news of a follow that was dropped is not taken.
    generation: u64,
    tx: Option<channel::Sender<(u64, News)>>,
    inbox: Rc<RefCell<Vec<(u64, News)>>>,
    body: Body,
    /// The blocks of the conversation, oldest first; the id of `blocks[i]` is `first + i`.
    blocks: Vec<Block>,
    first: u64,
    pager: Pager,
    /// The ids of the long messages the owner unfolded.
    unfolded: BTreeSet<u64>,
    /// Why the last click found no place in the terminal.
    note: Option<String>,
    /// Why the transcript can no longer be read, once blocks were shown: kept as the reason, said in the note line where it is drawn.
    lost: Option<String>,
    /// The message clicked last (outlined).
    marked: Option<u64>,
    /// The view goes to the end at the next layout (the conversation was just read).
    to_end: bool,
    frame: Frame,
    scale: u32,
    width: i32,
    viewport: i32,
    /// The terminal had the keyboard when the pointer pressed on the panel or its button: the click gives it back.
    keys_at_press: Option<bool>,
    /// The last press of the left button on the messages was with Shift held: it only selects, so its click is no click on
    /// a message, a link or «Show all» (`Ui::chat_click` takes it).
    select_only: bool,
    /// The note line's height, device px (0: no note), measured in `prepare`.
    note_h: i32,
    /// How many messages of each kind the conversation kept has (`Sort as usize`): a kind it has none of has no switch.
    counts: [usize; SORTS.len()],
    /// The switches as the panel's width packs them, row by row (`Chat::prepare`).
    rows: Vec<Vec<Sort>>,
    /// The selection of the messages' text (`read_select.rs`, as the Reports panel's).
    pub(super) select: ReadSelect,
    /// The Markdown of the messages measured or built (only the pager's window), by (id, folded), with the plates under
    /// their code; emptied where the blocks go (`show`, `park`, `replace`, `keep_newest`).
    parsed: Parsing,
    /// The session whose conversation the fields above hold (`Chat::show`).
    session: Option<String>,
    /// The conversations of the other sessions the panel was open for, each with its follow, kept while the session's
    /// tab lives (`Ui::chat_prepare` lets go of the others): the panel shows one again at once, without reading it anew.
    parked: HashMap<String, Parked>,
    /// The blocks are only the end of the file (`News::Preview`): its whole read is on its way.
    partial: bool,
    /// How many new messages came while the view was not at the end (the «↓ N new» button under the messages).
    unseen: usize,
}

/// A conversation the panel does not show now, as `Chat::park` left it. News of its follow waits in `queued` and is
/// taken when it is shown again.
struct Parked {
    source: Option<PathBuf>, follow: Option<Follow>, generation: u64, body: Body, blocks: Vec<Block>, first: u64, pager: Pager,
    unfolded: BTreeSet<u64>, counts: [usize; SORTS.len()], partial: bool, scale: u32, width: i32, queued: Vec<News>,
}

impl Default for Chat {
    fn default() -> Self {
        Self { opened: BTreeSet::new(), showing: false, sorts: DEFAULT_SORTS, source: None, follow: None, generation: 0, tx: None, inbox: Rc::default(),
            body: Body::Reading, blocks: Vec::new(), first: 0, pager: Pager::new(0, 0), unfolded: BTreeSet::new(), note: None, lost: None, marked: None,
            to_end: false, frame: Frame::default(), scale: 0, width: 0, viewport: 0, keys_at_press: None, select_only: false, note_h: 0, counts: [0; SORTS.len()], rows: Vec::new(),
            select: ReadSelect::default(), parsed: RefCell::default(), session: None, parked: HashMap::new(), partial: false, unseen: 0 }
    }
}

/// The height of `rows` rows of switches (none: no room is taken).
fn kinds_h(rows: usize) -> f32 { if rows == 0 { 0.0 } else { rows as f32 * CHIP + (rows - 1) as f32 * CHIP_GAP + KINDS_PAD } }
/// A count as a switch shows it: whole up to 9999, then in thousands.
fn count_words(n: usize) -> String { if n < 10_000 { n.to_string() } else { format!("{}k", n / 1000) } }

fn px(logical: f32, scale: u32) -> i32 { logical_px(logical, scale) }
fn logical(device: i32, scale: u32) -> f32 { device as f32 * 120.0 / scale.max(1) as f32 }
fn content_w() -> AxisRule { AxisRule { rule: SizeRule::Content, min: None, max: None } }

/// The text a message shows: the whole of it, or its start when it is long and folded, and how many characters are hidden.
fn shown_text(block: &Block, unfolded: bool) -> (String, usize) {
    let count = block.text.chars().count();
    if unfolded || count <= FOLD { return (block.text.clone(), 0); }
    let mut cut: String = block.text.chars().take(FOLD).collect();
    if let Some(blank) = cut.rfind(char::is_whitespace).filter(|&b| b > FOLD / 2) { cut.truncate(blank); }
    let hidden = count - cut.chars().count();
    cut.push('…');
    (cut, hidden)
}
fn long(block: &Block) -> bool { block.text.chars().count() > FOLD }
/// The label line of a message: who, and the local time.
fn label_of(block: &Block) -> String {
    let sort = Sort::of(block.role);
    match block.time {
        Some(t) => format!("{} · {}\n", tr(sort.label()), t.with_timezone(&Local).format("%H:%M")),
        None => format!("{}\n", tr(sort.label())),
    }
}
/// The text of a message: its label line and its body's Markdown rendered (`markdown.rs`, as the reader shows it).
fn spec_of(block: &Block, doc: &Doc) -> TextSpec {
    let (label_color, color, italic) = match Sort::of(block.role) {
        Sort::You => (rustam_style::Role::Accent.color(), rustam_style::Role::Text.color(), false),
        Sort::Claude => (rustam_style::Role::Text.color(), rustam_style::Role::Text.color(), false),
        Sort::Thinking => (rustam_style::Role::TextMuted.color(), rustam_style::Role::TextMuted.color(), true),
        Sort::Tools | Sort::Output => (rustam_style::Role::TextMuted.color(), rustam_style::Role::TextMuted.color(), false),
        Sort::Other => (rustam_style::Role::TextMuted.color(), rustam_style::Role::TextMuted.color(), true),
    };
    let mut spans = vec![Span { text: label_of(block), color: label_color, size: SIZE, weight: 700, italic: false, image: None, family: None }];
    spans.extend(markdown::spans(doc, &markdown::Base { size: SIZE, color, family: None, italic }));
    TextSpec { spans, wrap: true, ellipsis: false, selectable: false, caret: None }
}
/// A message's body as the panel shows it: its text (the start of it while folded), its Markdown, and the plates under its
/// code at a text width and scale (device px).
struct Parsed { body: Rc<str>, doc: Rc<Doc>, plates: Option<(i32, u32, Rc<Vec<Plate>>)> }
/// A plate under code, device px inside the message's text: a code block's spans the text's width.
#[derive(Clone, Copy)]
struct Plate { x: i32, y: i32, w: i32, h: i32, block: bool }
/// The bodies parsed, by (message id, folded).
type Parsing = RefCell<HashMap<(u64, bool), Parsed>>;
/// The body of message `id` (`folded`: its start) and its Markdown: parsed the first time it is measured or built, then
/// kept while the panel keeps its blocks.
fn parsed(cache: &Parsing, id: u64, block: &Block, folded: bool) -> (Rc<str>, Rc<Doc>) {
    let mut cache = cache.borrow_mut();
    let p = cache.entry((id, folded)).or_insert_with(|| {
        let body: Rc<str> = shown_text(block, !folded).0.into();
        let doc = Rc::new(markdown::parse(&body));
        Parsed { body, doc, plates: None }
    });
    (p.body.clone(), p.doc.clone())
}
/// The plates under the code of a message's text `spec` (its label `at` bytes long) `width` device px wide.
fn plates_of(spec: &TextSpec, at: usize, doc: &Doc, (width, scale): (i32, u32), cx: &Cx) -> Vec<Plate> {
    let blocks = doc.code_blocks().len();
    let ranges: Vec<(usize, usize)> = doc.code_blocks().iter().cloned().chain(doc.inline_code()).map(|r| (r.start + at, r.end + at)).collect();
    if ranges.is_empty() { return Vec::new(); }
    let boxes = super::reader::range_boxes(spec, (width, scale), cx, &ranges);
    let mut plates = Vec::new();
    for k in 0..blocks {
        let lines = boxes.iter().filter(|b| b.0 == k);
        if let (Some(top), Some(bottom)) = (lines.clone().map(|b| b.2).min(), lines.map(|b| b.2 + b.4).max()) { plates.push(Plate { x: 0, y: top, w: width, h: bottom - top, block: true }); }
    }
    plates.extend(boxes.iter().filter(|b| b.0 >= blocks).map(|&(_, x, y, w, h)| Plate { x: (x - 2).max(0), y, w: w + 4, h, block: false }));
    plates
}
/// The words of a kind's switch: a tick when it is on, its label, and how many messages of it there are (dimmer).
fn chip_spec(sort: Sort, on: bool, count: usize) -> TextSpec {
    let label = if on { format!("✓ {} ", tr(sort.label())) } else { format!("{} ", tr(sort.label())) };
    let span = |text: String, color| Span { text, color, size: 12.0, weight: 400, italic: false, image: None, family: None };
    TextSpec { spans: vec![span(label, if on { rustam_style::Role::Text.color() } else { rustam_style::Role::TextMuted.color() }), span(count_words(count), rustam_style::Role::TextMuted.color())], wrap: false, ellipsis: false, selectable: false, caret: None }
}
/// The words of the note line (why a click found no place), wrapped whole.
fn note_spec(note: &str) -> TextSpec {
    TextSpec { spans: vec![Span { text: note.to_owned(), color: rustam_style::Role::ChatNote.color(), size: 12.0, weight: 400, italic: false, image: None, family: None }], wrap: true, ellipsis: false, selectable: false, caret: None }
}
/// The plate under a message: the owner's turns stand out from the rest.
fn plate_of(sort: Sort) -> rustam_tree::Color {
    match sort { Sort::You => rustam_style::Role::ChatPlateYou.color(), Sort::Claude => rustam_style::Role::ChatPlateClaude.color(), _ => rustam_style::Role::ChatPlateOther.color() }
}

impl Chat {
    /// The kinds from the window's state file (unknown words are passed over); none: the default.
    pub fn set_kinds(&mut self, kinds: Option<&[String]>) {
        self.sorts = kinds.map_or(DEFAULT_SORTS, |names| SORTS.iter().filter(|s| names.iter().any(|n| n == s.name())).fold(0, |bits, s| bits | s.bit()));
    }
    fn kinds(&self) -> Vec<String> { SORTS.iter().filter(|s| self.shows(**s)).map(|s| s.name().to_owned()).collect() }
    fn shows(&self, sort: Sort) -> bool { self.sorts & sort.bit() != 0 }
    pub(super) fn open_for(&self, session: &str) -> bool { self.opened.contains(session) }
    fn block(&self, id: u64) -> Option<&Block> { id.checked_sub(self.first).and_then(|i| self.blocks.get(usize::try_from(i).ok()?)) }
    fn item(&self, i: usize) -> Item {
        let id = self.first + i as u64;
        let block = &self.blocks[i];
        let (text, _) = shown_text(block, self.unfolded.contains(&id));
        Item { id, kind: Sort::of(block.role) as u8, text: text.into() }
    }
    /// The pager's messages for the kinds shown now; the first message in the view stays where it is.
    fn reshow(&mut self) {
        let items = (0..self.blocks.len()).filter(|&i| self.shows(Sort::of(self.blocks[i].role))).map(|i| self.item(i)).collect();
        self.pager.set_items(items);
    }
    /// The panel is to show the conversation of `session`, the file `path` (none: Claude Code has not written its first
    /// record yet), or nothing. The conversation shown before is parked with its follow (`park`); one parked for this
    /// session from the same file is shown again as it was, at its end; else the file is read (on the follow's thread
    /// when the window has a loop, else here).
    fn show(&mut self, wanted: Option<(String, Option<PathBuf>)>) {
        let same = match (&wanted, &self.session) {
            (Some((session, path)), Some(shown)) => session == shown && *path == self.source,
            (None, None) => true,
            _ => false,
        };
        if same { return; }
        self.park();
        let Some((session, path)) = wanted else { return };
        self.session = Some(session.clone());
        // Parked from another file (a new conversation in the same tab): it goes, its follow with it.
        if let Some(parked) = self.parked.remove(&session).filter(|p| p.source == path) { self.unpark(parked); return; }
        self.generation += 1;
        self.source.clone_from(&path);
        self.body = if path.is_some() { Body::Reading } else { Body::Ready };
        let Some(path) = path else { return };
        match self.tx.clone() {
            Some(tx) => {
                let generation = self.generation;
                match Follow::start(path, move |news| tx.send((generation, news)).is_ok()) {
                    Ok(follow) => self.follow = Some(follow),
                    Err(e) => self.body = Body::Failed(e.to_string()),
                }
            }
            None => { self.news(match transcript::read(&path, usize::MAX) { Ok(t) => News::Read(t), Err(e) => News::Failed(e.to_string()) }); }
        }
    }
    /// The conversation shown goes aside with its follow, under its session; the panel holds none after it.
    fn park(&mut self) {
        let Some(session) = self.session.take() else { return };
        let fresh = Pager::new(px(ESTIMATE, self.scale.max(1)), px(GAP, self.scale.max(1)));
        let parked = Parked {
            source: self.source.take(), follow: self.follow.take(), generation: self.generation, body: std::mem::replace(&mut self.body, Body::Reading),
            blocks: std::mem::take(&mut self.blocks), first: std::mem::take(&mut self.first), pager: std::mem::replace(&mut self.pager, fresh),
            unfolded: std::mem::take(&mut self.unfolded), counts: std::mem::take(&mut self.counts), partial: std::mem::take(&mut self.partial),
            scale: self.scale, width: std::mem::take(&mut self.width), queued: Vec::new(),
        };
        // The parses are of this conversation's ids: another one's are other messages.
        self.parsed.get_mut().clear();
        self.note = None;
        self.lost = None;
        self.marked = None;
        self.unseen = 0;
        self.to_end = false;
        self.select.clear();
        // Only a conversation with a follow is worth keeping (one without a file has nothing to read again).
        if parked.follow.is_some() || !parked.blocks.is_empty() { self.parked.insert(session, parked); }
    }
    /// A parked conversation is shown again: as it was, with what its follow read meanwhile, at its end.
    fn unpark(&mut self, parked: Parked) {
        let Parked { source, follow, generation, body, blocks, first, pager, unfolded, counts, partial, scale, width, queued } = parked;
        (self.source, self.follow, self.generation, self.body, self.blocks, self.first, self.pager) = (source, follow, generation, body, blocks, first, pager);
        (self.unfolded, self.counts, self.partial, self.scale, self.width) = (unfolded, counts, partial, scale, width);
        for news in queued { self.news(news); }
        self.to_end = true;
        self.unseen = 0;
    }
    /// News of follow `generation`: the shown conversation takes it; a parked one keeps it until it is shown. True when
    /// the panel has something new to lay out.
    fn news_of(&mut self, generation: u64, news: News) -> bool {
        if generation == self.generation && self.source.is_some() { return self.news(news); }
        if let Some(parked) = self.parked.values_mut().find(|p| p.generation == generation) { parked.queued.push(news); }
        false
    }
    /// The sessions whose tabs went: their parked conversations go, and their follows with them.
    fn keep_parked(&mut self, live: impl Fn(&str) -> bool) { self.parked.retain(|session, _| live(session)); }
    /// What the follow read. True when the panel has something new to lay out.
    fn news(&mut self, news: News) -> bool {
        match news {
            // The end of a long file, then its whole read: both replace what the panel has and put the view at the end.
            News::Preview(Transcript { blocks, .. }) => self.replace(blocks, true),
            News::Read(Transcript { blocks, .. }) => self.replace(blocks, false),
            News::Added(blocks) => {
                let from = self.blocks.len();
                self.blocks.extend(blocks);
                if self.keep_newest() { self.reshow(); } else {
                    let items = (from..self.blocks.len()).filter(|&i| self.shows(Sort::of(self.blocks[i].role))).map(|i| self.item(i)).collect::<Vec<_>>();
                    // A view at the end stays at the end (`Pager::append`); one the owner scrolled up stays where he put
                    // it, and the button under the messages counts what came. Even with none shown the switches' counts
                    // changed: the panel is laid out again.
                    if !items.is_empty() {
                        if !self.pager.at_end(self.viewport) { self.unseen += items.len(); }
                        self.pager.append(items);
                    }
                }
            }
            News::Failed(why) if self.blocks.is_empty() => self.body = Body::Failed(why),
            News::Failed(why) => self.lost = Some(why),
        }
        self.recount();
        true
    }
    /// The blocks read from the file's start (`partial`: only from near its end) take the place of the ones the panel had;
    /// the view goes to the end.
    fn replace(&mut self, blocks: Vec<Block>, partial: bool) {
        self.blocks = blocks;
        self.parsed.get_mut().clear();
        self.first = 0;
        self.keep_newest();
        self.unfolded.clear();
        self.marked = None;
        self.body = Body::Ready;
        self.partial = partial;
        self.unseen = 0;
        self.to_end = true;
        self.reshow();
    }
    /// The counts of the kinds, from the blocks kept.
    fn recount(&mut self) {
        self.counts = [0; SORTS.len()];
        for block in &self.blocks { self.counts[Sort::of(block.role) as usize] += 1; }
    }
    /// The kinds this conversation has messages of: only they have switches. A kind chosen but absent stays chosen.
    fn present(&self) -> impl Iterator<Item = Sort> + '_ { SORTS.into_iter().filter(|s| self.counts[*s as usize] > 0) }
    /// Only the newest `KEEP` blocks stay. True when some went.
    fn keep_newest(&mut self) -> bool {
        let over = self.blocks.len().saturating_sub(KEEP);
        if over == 0 { return false; }
        self.blocks.drain(..over);
        self.parsed.get_mut().clear();
        self.first += over as u64;
        true
    }
    /// The heights, the place of the view and the messages in it, for a panel `width` logical points wide and `height`
    /// device px high (`ViewState::body_h`).
    fn prepare(&mut self, width: f32, height: i32, scale: u32, cx: &Cx, cache: &MeasureCache, scroll: &mut rustam_tree::ScrollOffsets) {
        let scale = scale.max(1);
        if self.scale != scale { self.scale = scale; self.pager.set_metrics(px(ESTIMATE, scale), px(GAP, scale)); }
        let text_w = px(width - 2.0 * PAD - 2.0 * CARD_PAD, scale).max(1);
        if text_w != self.width { self.width = text_w; self.pager.set_width(text_w); }
        let m = TextMeasure::new(cx, cache);
        // The note line is as high as its words wrapped at the panel's width: all of it is read.
        let note = self.note_words().map_or(0, |note| m.text(&note_spec(&note), Some(px(width - 2.0 * PAD - 2.0, scale).max(1)), scale).h + px(NOTE_PAD, scale));
        self.note_h = note;
        // The switches of the kinds present, packed into rows as wide as the panel (each as wide as its words).
        let room = px(width - 2.0 * PAD, scale);
        let mut rows: Vec<Vec<Sort>> = Vec::new();
        let mut used = 0;
        for sort in self.present() {
            let w = m.text(&chip_spec(sort, self.shows(sort), self.counts[sort as usize]), None, scale).w + px(CHIP_SIDES, scale);
            match rows.last_mut() {
                Some(row) if used + px(CHIP_GAP, scale) + w <= room => { row.push(sort); used += px(CHIP_GAP, scale) + w; }
                _ => { rows.push(vec![sort]); used = w; }
            }
        }
        self.rows = rows;
        // The owner scrolled down to the end himself: what came is seen.
        if self.unseen > 0 && self.pager.at_end(self.viewport) { self.unseen = 0; }
        let newer = if self.unseen > 0 { px(NEWER, scale) } else { 0 };
        self.viewport = (height - px(HEAD + kinds_h(self.rows.len()), scale) - note - newer).max(1);
        if std::mem::take(&mut self.to_end) { self.pager.scroll_to_end(self.viewport); }
        let (blocks, first) = (&self.blocks, self.first);
        let (pad, more) = (px(2.0 * CARD_PAD, scale), px(MORE, scale));
        // A message's text is its item's (folded or whole, `Chat::item`) with its Markdown rendered: the height of the text
        // shown. Only the messages measured are parsed (the pager's window), each once (`Chat::parsed`).
        let (docs, unfolded) = (&self.parsed, &self.unfolded);
        let mut measure = |item: &Item, w: i32| {
            let Some(block) = item.id.checked_sub(first).and_then(|i| usize::try_from(i).ok()).and_then(|i| blocks.get(i)) else { return 0 };
            let (_, doc) = parsed(docs, item.id, block, long(block) && !unfolded.contains(&item.id));
            m.text(&spec_of(block, &doc), Some(w), scale).h + pad + if long(block) { more } else { 0 }
        };
        let window = self.pager.window(self.viewport, px(MARGIN, scale), &mut measure);
        scroll.insert(scroll_key(), Offset { x: 0, y: i32::try_from(window.offset).unwrap_or(i32::MAX) });
        let cards = window.items.iter().map(|p| Card { id: self.pager.item(p.index).id, height: p.height }).collect();
        self.frame = Frame { scale, first_y: window.items.first().map_or(0, |p| p.y), total: window.total, cards };
        // The plates under the code of the messages laid out, made once for a width and scale.
        for card in &self.frame.cards {
            let Some(block) = self.block(card.id) else { continue };
            let folded = self.folded(card.id, block);
            let (_, doc) = parsed(&self.parsed, card.id, block, folded);
            if doc.code_blocks().is_empty() && doc.inline_code().is_empty() { continue; }
            let mut docs = self.parsed.borrow_mut();
            let Some(entry) = docs.get_mut(&(card.id, folded)) else { continue };
            if entry.plates.as_ref().is_some_and(|(w, s, _)| (*w, *s) == (self.width, scale)) { continue; }
            let plates = plates_of(&spec_of(block, &doc), label_of(block).len(), &doc, (self.width, scale), cx);
            entry.plates = Some((self.width, scale, Rc::new(plates)));
        }
    }
    /// Whether message `id` shows only its start.
    fn folded(&self, id: u64, block: &Block) -> bool { long(block) && !self.unfolded.contains(&id) }
    /// The address of the link the last press on message `id`'s text was on (`ReadSelect::pressed`).
    fn link_pressed(&self, id: u64) -> Option<String> {
        let end = self.select.pressed().filter(|e| e.key == message_key(id).child_text("text"))?;
        let block = self.block(id)?;
        let at = end.at.checked_sub(label_of(block).len())?;
        let (_, doc) = parsed(&self.parsed, id, block, self.folded(id, block));
        doc.link_at(at).map(str::to_owned)
    }
    /// The path word (or address written as text) the last press on message `id`'s text was on, read as the terminal
    /// reads its line (`term::open::path_text_in`), for a Ctrl+click.
    fn word_pressed(&self, id: u64) -> Option<crate::term::open::PathText> {
        let end = self.select.pressed().filter(|e| e.key == message_key(id).child_text("text"))?;
        let block = self.block(id)?;
        let at = end.at.checked_sub(label_of(block).len())?;
        let (_, doc) = parsed(&self.parsed, id, block, self.folded(id, block));
        crate::term::open::path_text_in(doc.text(), at)
    }
    /// The wheel or the bar moved the panel's scroll: the pager follows the tree.
    fn scrolled(&mut self, y: i32) {
        let delta = i64::from(y) - self.pager.offset();
        self.pager.scroll_by(delta, self.viewport);
    }

    fn head(&self) -> Node {
        let mut head = Node::new(Key::from_text("chat-head"), Kind::Row);
        head.size.w = fill(); head.size.h = fixed(HEAD);
        head.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
        head.style.padding = Edges { left: PAD + 2.0, top: 0.0, right: PAD + CARD_PAD, bottom: 0.0 };
        let mut title = text(Key::from_text("chat-title"), tr("Chat"), rustam_style::Role::Text.color(), 14.0, true);
        title.size.w = content_w();
        title.behave.tooltip = Some(tr("The conversation with Claude Code without the work between. Click a message to see it in the terminal.").into_owned());
        head.children.push(title);
        // The newest messages of a long conversation are shown while the older ones are read.
        let mut more = text(Key::from_text("chat-reading"), if self.partial { tr("reading the earlier messages…") } else { std::borrow::Cow::Borrowed("") }, rustam_style::Role::TextMuted.color(), 12.0, false);
        more.size.w = fill();
        head.children.push(more);
        let mut close = icon_button(close_key(), "×");
        close.size.w = fixed(28.0); close.size.h = fixed(28.0); close.flex.justify = Justify::Center;
        close.behave.tooltip = Some(tr("Hide the chat").into_owned());
        head.children.push(close);
        head
    }
    /// The switches of the kinds this conversation has, in the rows `prepare` packed. None: it has no message yet.
    fn switches(&self) -> Option<Node> {
        if self.rows.is_empty() { return None; }
        let mut rows = Node::new(Key::from_text("chat-kinds"), Kind::Col);
        rows.size.w = fill(); rows.size.h = fixed(kinds_h(self.rows.len()));
        rows.flex.gap = CHIP_GAP;
        rows.style.padding = Edges { left: PAD, top: 2.0, right: PAD, bottom: KINDS_PAD - 2.0 };
        for (r, sorts) in self.rows.iter().enumerate() {
            let mut row = Node::new(Key::from_text("chat-kinds-row").child_number(r as u64), Kind::Row);
            row.size.w = fill(); row.size.h = fixed(CHIP);
            row.flex = Flex { gap: CHIP_GAP, align: Align::Center, ..Flex::default() };
            for &sort in sorts {
                let (on, count) = (self.shows(sort), self.counts[sort as usize]);
                let key = sort_key(sort);
                let mut chip = Node::new(key, Kind::Row);
                chip.size.w = content_w(); chip.size.h = fixed(CHIP);
                chip.flex = Flex { gap: 4.0, align: Align::Center, ..Flex::default() };
                chip.style.padding = Edges { left: 9.0, top: 0.0, right: CHIP_SIDES - 9.0, bottom: 0.0 };
                chip.style.radius = CHIP / 2.0;
                chip.style.fill = Some(super::widgets::toggle_fill(on));
                let what = tr(sort.what());
                let tooltip = if on { trf("Hide {0} ({1} in this conversation)", &[&what, &count]) } else { trf("Show {0} ({1} in this conversation)", &[&what, &count]) };
                chip.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tooltip: Some(tooltip), ..Behave::default() };
                chip.children.push(Node::new(key.child_text("label"), Kind::Leaf(Leaf::Text(chip_spec(sort, on, count)))));
                row.children.push(chip);
            }
            rows.children.push(row);
        }
        Some(rows)
    }
    /// Under the messages while new ones came below the view the owner scrolled up to: how many, and a press takes the
    /// view to the newest.
    fn newer_line(&self) -> Option<Node> {
        if self.unseen == 0 { return None; }
        let mut line = Node::new(newer_key().child_text("line"), Kind::Row);
        line.size.w = fill(); line.size.h = fixed(NEWER);
        line.flex = Flex { align: Align::Center, justify: Justify::Center, ..Flex::default() };
        let words = if self.unseen == 1 { tr("↓ 1 new message").into_owned() } else { trf("↓ {0} new messages", &[&self.unseen]) };
        let mut button = Node::new(newer_key(), Kind::Row);
        button.size.w = content_w(); button.size.h = fixed(24.0);
        button.flex.align = Align::Center;
        button.style.radius = 12.0;
        button.style.padding = Edges { left: 12.0, top: 0.0, right: 12.0, bottom: 0.0 };
        button.style.fill = Some(Fills { normal: rustam_style::Role::ChatButton.color(), hover: Some(rustam_style::Role::ChatButtonHover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
        button.behave = Behave { hover: true, click: true, cursor: Cursor::Hand, tooltip: Some(tr("Go to the newest message").into_owned()), ..Behave::default() };
        button.children.push(text(newer_key().child_text("label"), words, rustam_style::Role::Text.color(), 12.0, false));
        line.children.push(button);
        Some(line)
    }
    /// The words of the note line: the note a click made (already said), else the reason the transcript is lost, said now.
    fn note_words(&self) -> Option<String> {
        self.note.clone().or_else(|| self.lost.as_deref().map(|why| trf("The transcript can no longer be read: {0}", &[&why])))
    }
    /// The window's language changed: the note a click made is dropped (a new click makes it again, in the new language).
    pub(super) fn language_changed(&mut self) { self.note = None; }
    fn note_line(&self) -> Option<Node> {
        let note = self.note_words()?;
        let mut line = Node::new(note_key(), Kind::Col);
        line.size.w = fill(); line.size.h = fixed(logical(self.note_h, self.frame.scale.max(1)));
        line.style.padding = Edges { left: PAD + 2.0, top: 2.0, right: PAD, bottom: NOTE_PAD - 2.0 };
        let mut words = Node::new(note_key().child_text("text"), Kind::Leaf(Leaf::Text(note_spec(&note))));
        words.size.w = fill(); words.size.h = fill();
        line.children.push(words);
        Some(line)
    }
    fn card(&self, card: &Card, gap: i32, scale: u32) -> Option<Node> {
        let block = self.block(card.id)?;
        let sort = Sort::of(block.role);
        let key = message_key(card.id);
        let unfolded = self.unfolded.contains(&card.id);
        let folded = self.folded(card.id, block);
        let (body, doc) = parsed(&self.parsed, card.id, block, folded);
        // `shown_text`: the characters cut, the "…" put after the start.
        let hidden = if folded { (block.text.chars().count() + 1).saturating_sub(body.chars().count()) } else { 0 };
        let mut slot = Node::new(key.child_text("slot"), Kind::Col);
        slot.size.w = fill(); slot.size.h = fixed(logical(card.height + gap, scale));
        slot.style.padding.bottom = logical(gap, scale);
        let mut n = Node::new(key, Kind::Col);
        n.size.w = fill(); n.size.h = fill();
        n.style.padding = Edges { left: CARD_PAD, top: CARD_PAD, right: CARD_PAD, bottom: CARD_PAD };
        n.style.radius = 6.0;
        n.style.fill = Some(Fills { normal: plate_of(sort), hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
        if self.marked == Some(card.id) { n.style.stroke = Some(Stroke { color: rustam_style::Role::Accent.color(), width: 1.5 }); }
        n.behave = Behave { hover: true, click: true, cursor: Cursor::Hand, tooltip: Some(tr("Click: show in the terminal. Shift+drag: select the text").into_owned()), ..Behave::default() };
        let mut words = Node::new(key.child_text("text"), Kind::Leaf(Leaf::Text(spec_of(block, &doc))));
        words.size.w = fill(); words.size.h = fill();
        // Named to the selection in the panel's order: a drag selects over messages, a copy puts a line between them. The
        // places count in the text shown; a copy gives the label as shown and the message as written (its Markdown).
        let label = label_of(block);
        let copy: CopyOf = { let doc = doc.clone(); Rc::new(move |from, to| markdown::copy_with_label(&label, &doc, &body, from, to)) };
        let words = self.select.text_mapped(words, Join::Line, copy);
        // The plates under its code (`prepare`), in layers under the text as the reader's boxes (`reader/page.rs`).
        let plates = self.parsed.borrow().get(&(card.id, folded)).and_then(|p| p.plates.clone()).filter(|(w, s, plates)| (*w, *s) == (self.width, scale) && !plates.is_empty());
        match plates {
            Some((_, _, plates)) => {
                let mut stack = Node::new(key.child_text("code"), Kind::Stack);
                stack.size.w = fill(); stack.size.h = fill();
                for (i, p) in plates.iter().enumerate() {
                    let mut layer = Node::new(key.child_text("plate").child_number(i as u64), Kind::Col);
                    layer.size.w = fill(); layer.size.h = fill();
                    layer.flex.align = Align::Start;
                    layer.style.padding = Edges { left: logical(p.x, scale), top: logical(p.y, scale), right: 0.0, bottom: 0.0 };
                    let mut plate = Node::new(key.child_text("plate-box").child_number(i as u64), Kind::Col);
                    plate.size.w = fixed(logical(p.w, scale)); plate.size.h = fixed(logical(p.h, scale));
                    plate.style.radius = if p.block { 4.0 } else { 3.0 };
                    plate.style.fill = Some(Fills { normal: if p.block { rustam_style::Role::CodeBlock.color() } else { rustam_style::Role::CodeInline.color() }, hover: None, pressed: None, disabled: None, selected: None });
                    layer.children.push(plate);
                    stack.children.push(layer);
                }
                stack.children.push(words);
                n.children.push(stack);
            }
            None => n.children.push(words),
        }
        if long(block) {
            let mut more = Node::new(more_key(card.id), Kind::Row);
            more.size.w = content_w(); more.size.h = fixed(MORE);
            more.flex.align = Align::Center;
            more.style.radius = 4.0;
            more.style.padding = Edges { left: 4.0, top: 0.0, right: 6.0, bottom: 0.0 };
            more.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
            more.behave = Behave { hover: true, click: true, cursor: Cursor::Hand, ..Behave::default() };
            let label = if unfolded { tr("Show less").into_owned() } else { trf("Show all ({0} more characters)", &[&hidden]) };
            more.flex.gap = 4.0;
            more.children.push(chevron(more_key(card.id).child_text("chevron"), if unfolded { Chevron::Up } else { Chevron::Down }, 12.0, rustam_style::Role::Accent.color()));
            more.children.push(text(more_key(card.id).child_text("label"), label, rustam_style::Role::Accent.color(), 12.0, false));
            n.children.push(more);
        }
        slot.children.push(n);
        Some(slot)
    }
    /// The panel, `width` logical points wide.
    fn panel(&self, width: f32) -> Node {
        let mut parts = vec![self.head()];
        parts.extend(self.switches());
        parts.extend(self.note_line());
        let mut content = Node::new(Key::from_text("chat-content"), Kind::Col);
        content.size.w = fill();
        content.style.padding = Edges { left: PAD, top: 0.0, right: PAD, bottom: 0.0 };
        let words = match &self.body {
            Body::Reading => Some(tr("Reading the conversation…").into_owned()),
            Body::Failed(why) => Some(trf("Could not read the conversation: {0}", &[&why])),
            Body::Ready if self.blocks.is_empty() => Some(tr("No messages yet.").into_owned()),
            Body::Ready if self.pager.is_empty() => Some(tr("Every kind of message here is hidden: choose one above.").into_owned()),
            Body::Ready => None,
        };
        if let Some(words) = words {
            let mut line = Node::new(Key::from_text("chat-empty"), Kind::Leaf(Leaf::Text(TextSpec { spans: vec![Span { text: words, color: rustam_style::Role::TextMuted.color(), size: 12.0, weight: 400, italic: false, image: None, family: None }], wrap: true, ellipsis: false, selectable: false, caret: None })));
            line.size.w = fill();
            line.style.padding = Edges { left: 2.0, top: 6.0, right: 0.0, bottom: 0.0 };
            content.children.push(line);
        } else {
            let scale = self.frame.scale.max(1);
            let gap = px(GAP, scale);
            let spacer = |name: &str, device: i64| { let mut s = Node::new(Key::from_text(name), Kind::Col); s.size.w = fill(); s.size.h = fixed(logical(i32::try_from(device).unwrap_or(i32::MAX), scale)); s };
            if self.frame.first_y > 0 { content.children.push(spacer("chat-before", self.frame.first_y)); }
            let mut end = self.frame.first_y;
            for card in &self.frame.cards {
                content.children.extend(self.card(card, gap, scale));
                end += i64::from(card.height + gap);
            }
            if end < self.frame.total { content.children.push(spacer("chat-after", self.frame.total - end)); }
        }
        let mut scroll = Node::new(scroll_key(), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
        scroll.size.w = fill(); scroll.size.h = fill();
        scroll.children.push(content);
        parts.push(scroll);
        parts.extend(self.newer_line());
        self.select.built();
        panel(panel_key(), Some(width), parts)
    }
}

/// The button over the terminal beside «Questions» and «Reports».
pub fn button(open: bool) -> Node {
    let mut n = icon_button(button_key(), &tr("Chat"));
    n.size.w = content_w();
    n.size.h = fixed(22.0);
    n.style.padding = Edges { left: 8.0, top: 0.0, right: 8.0, bottom: 0.0 };
    n.style.fill = Some(super::widgets::toggle_fill(open));
    n.behave.tooltip = Some(if open { tr("Hide the chat") } else { tr("Show only the conversation: your messages and Claude's answers") }.into_owned());
    if let Some(label) = n.children.first_mut() && let Kind::Leaf(Leaf::Text(spec)) = &mut label.kind { for s in &mut spec.spans { s.color = rustam_style::Role::Text.color(); s.size = 12.0; } }
    n
}

/// The steps of `--script` for the panel. Messages are counted from 0 in the panel's order (0: the oldest shown).
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// `chat-toggle`: the button over the terminal.
    Toggle,
    /// `chat-kind K`: the switch of kind K (0 You, 1 Claude, 2 Thinking, 3 Tool calls, 4 Tool output, 5 Other).
    Kind(usize),
    /// `chat-click N`: a click on message N.
    Click(usize),
    /// `chat-more N`: «Show all» / «Show less» of message N; `chat-more last`: of the newest long message shown.
    More(usize),
    /// `chat-scroll DY`: the panel scrolls by DY logical points (negative: up).
    Scroll(i32),
    /// `chat-newest`: the «↓ N new messages» button under the messages.
    Newest,
}

pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let part = part.trim();
    let (word, rest) = part.split_once(' ').map_or((part, ""), |(w, r)| (w, r.trim()));
    let number = || rest.parse::<usize>().map_err(|_| format!("{word}: a number expected"));
    Some(match word {
        "chat-toggle" => Ok(Step::Toggle),
        "chat-newest" => Ok(Step::Newest),
        "chat-kind" => number().and_then(|k| if k < SORTS.len() { Ok(Step::Kind(k)) } else { Err(format!("chat-kind: 0..{} expected", SORTS.len() - 1)) }),
        "chat-click" => number().map(Step::Click),
        "chat-more" if rest == "last" => Ok(Step::More(usize::MAX)),
        "chat-more" => number().map(Step::More),
        "chat-scroll" => rest.parse::<i32>().map(Step::Scroll).map_err(|_| "chat-scroll: a number expected".to_owned()),
        _ => return None,
    })
}

impl Ui {
    /// The live session shown and its row's transcript: the conversation the panel shows. A session of Claude Code has it
    /// from its start, before Claude Code wrote its first record (no file yet: «No messages yet»), so its «Chat» button
    /// stands from the start and does not push the buttons beside it when the first message comes. None for a session
    /// that has no conversation (a shell, a program the reader does not know): it has no button.
    /// In the reader of a saved conversation: its own key (`ask/kept.rs`) and the file the reader shows, so the panel shows
    /// the conversation the reader does, whatever session ran it (none at all for one that never ran in this window).
    fn chat_source(&self) -> Option<(String, Option<PathBuf>)> {
        if let Some(key) = self.questions.shown_session().filter(|k| super::ask::reader_conversation(k).is_some()) {
            return self.reader.shown_file().map(|file| (key.to_owned(), Some(file.to_path_buf())));
        }
        let session = super::view::selected_terminal(&self.model, &self.state)?;
        let row = self.model.sessions.iter().find(|r| r.terminal.as_deref() == Some(session))?;
        (row.transcript.is_some() || self.runs_claude(session)).then(|| (session.to_owned(), row.transcript.clone()))
    }
    /// Join the loop: the follows' news comes through a channel of it.
    pub(super) fn chat_attach(&mut self, handle: &LoopHandle<'static, Win>) {
        let (tx, rx) = channel::channel();
        let inbox = self.chat.inbox.clone();
        match handle.insert_source(rx, move |event, _, _| { if let channel::Event::Msg(news) = event { inbox.borrow_mut().push(news); } }) {
            Ok(_) => self.chat.tx = Some(tx),
            Err(e) => eprintln!("rustam: chat channel: {e}"),
        }
    }
    /// What the follow read since the loop last woke; news of a follow that was dropped is not taken.
    pub(super) fn take_chat(&mut self, cx: &mut Cx) {
        let news = std::mem::take(&mut *self.chat.inbox.borrow_mut());
        let mut changed = false;
        for (from, news) in news { changed |= self.chat.news_of(from, news); }
        if changed && self.chat.showing { self.rebuild(cx); }
    }
    /// Before each layout, after the reports' (`ask_prepare`): the panel stands when it is the session's right panel and
    /// the session has a conversation; what it shows follows that. The conversations parked for sessions whose tabs went
    /// go with their follows.
    pub(super) fn chat_prepare(&mut self, session: Option<&str>) {
        let wanted = session.filter(|s| self.right_panel(s) == Some(Right::Chat)).and_then(|s| self.chat_source().filter(|(shown, _)| shown == s));
        self.chat.showing = wanted.is_some();
        self.chat.show(wanted);
        if !self.chat.parked.is_empty() {
            let sessions = &self.model.sessions;
            self.chat.keep_parked(|s| sessions.iter().any(|r| r.terminal.as_deref() == Some(s)));
        }
    }
    /// The panel's layout of the messages, once it is known to stand (`ask_prepare`).
    pub(super) fn chat_frame(&mut self, cx: &Cx) {
        if !self.chat.showing { return; }
        let (width, height, scale) = (self.state.shown_ask(), self.right_panel_h(), self.state.scale120);
        self.chat.prepare(width, height, scale, cx, &self.measures, &mut self.state.tree.scroll);
    }
    pub(super) fn chat_panel(&self) -> Option<Node> { self.chat.showing.then(|| self.chat.panel(self.state.shown_ask())) }
    /// The button, for a session with a conversation.
    pub(super) fn chat_button(&self) -> Option<Node> { self.chat_source().map(|_| button(self.chat.showing)) }
    /// The questions' or the reports' button opens them: the chat closes for the session.
    pub(super) fn chat_close(&mut self, session: &str) { self.chat.opened.remove(session); }
    /// The button and «×»: the panel closes, or opens in place of the questions and the reports (closing them).
    fn chat_toggle(&mut self) -> bool {
        let Some(session) = self.questions.shown_session().map(str::to_owned) else { return false };
        let open = self.chat.opened.contains(&session);
        // Open where the window had no room for it: the click is the owner's asking, it stands.
        if open && self.right_panel(&session) == Some(Right::Chat) && !self.chat.showing { self.ask_insist(&session); return true; }
        if open && self.chat.showing { self.chat.opened.remove(&session); return true; }
        self.ask_close_for_reports(&session);
        self.report_close(&session);
        self.ask_insist(&session);
        self.chat.opened.insert(session);
        true
    }
    /// A press of the pointer on the panel or its button: whether the terminal had the keyboard, so the click gives it
    /// back (`chat_click`); and whether it is a press of the left button with Shift on the messages, which only selects
    /// (`select_only`). Takes nothing.
    pub(super) fn chat_press(&mut self, ev: &InputEvent) {
        let InputEvent::PointerButton { x, y, button, pressed: true } = ev else { return };
        let hit = rustam_tree::hit(&self.laid, self.point(*x, *y));
        // The window's own nodes holding it (a selection of the panel took it for Ctrl+C) count as the terminal's: a
        // click on a message gives it back.
        self.chat.keys_at_press = (hit.contains(&panel_key()) || hit.contains(&button_key())).then(|| self.term_keys() || self.keys == Holder::Window);
        // On the messages: in their scroll, not on its bar's thumb (a press there drags the bar, Shift or not).
        let thumb = hit.first().and_then(|k| self.laid.get(*k)).is_some_and(|i| i.kind_tag == rustam_tree::KindTag::ScrollThumb);
        self.chat.select_only = *button == 0x110 && self.chat.showing && self.fields.shift() && hit.contains(&scroll_key()) && !thumb;
    }
    /// The selection of the messages' text, by the Reports panel's code (`read_select.rs`, `report_event`): the left
    /// button presses, drags and lets go (the tree still gets each, so a click without a move is a click on the message;
    /// a drag lets the tree's press go, so its release scrolls the terminal nowhere). A drag that selected puts the text
    /// on PRIMARY and takes the keyboard from the terminal, so Ctrl+C copies it there and not into the program; the
    /// right button opens the text's menu (Copy, Select All). With Shift held a press on the messages only selects
    /// (`chat_press`): it starts at the nearest place of their text (in a message's margin too), and its click scrolls the
    /// terminal nowhere, marks nothing and opens nothing (`chat_click`). True when taken.
    pub(super) fn chat_event(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        if !self.chat.showing { return false; }
        let scale = self.state.scale120;
        match ev {
            InputEvent::PointerButton { x, y, button, pressed: true } => {
                let p = self.point(*x, *y);
                if !rustam_tree::hit(&self.laid, p).contains(&panel_key()) { return false; }
                match *button {
                    0x110 => { if self.chat.select.press(&self.laid, p, ((*x, *y), cx.now(), self.press_kind()), scale, self.chat.select_only, cx) { self.rebuild(cx); } false }
                    0x111 => { self.open_report_menu(p, cx); true }
                    _ => false,
                }
            }
            InputEvent::PointerMove { x, y } if self.chat.select.held() => {
                let p = self.point(*x, *y);
                if self.chat.select.drag_to(&self.laid, p, scale, cx) { self.state.tree.pressed = None; self.rebuild(cx); }
                false
            }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if self.chat.select.held() => {
                let (changed, text) = self.chat.select.release();
                if let Some(text) = text {
                    cx.copy(crate::app::Board::Primary, text);
                    self.chat.keys_at_press = None;
                    self.keys_off_terminal();
                }
                if changed { self.rebuild(cx); }
                false
            }
            InputEvent::Key { unshifted: 0x63, mods, pressed: true, .. } if mods.ctrl && !mods.alt && !mods.logo && !self.term_keys() => {
                let Some(text) = self.chat.select.selected() else { return false };
                cx.copy(crate::app::Board::Clipboard, text);
                true
            }
            _ => false,
        }
    }
    /// One selection in the window (as `report_select_elsewhere`): a press outside the panel, or a key other than Ctrl+C
    /// and the modifiers, takes the panel's selection away. Takes nothing.
    pub(super) fn chat_select_elsewhere(&mut self, ev: &InputEvent, cx: &mut Cx) {
        if self.menu.as_ref().is_some_and(|m| m.target == super::menu::Target::Report) { return; }
        let elsewhere = match ev {
            InputEvent::PointerButton { x, y, pressed: true, .. } => !(self.chat.showing && rustam_tree::hit(&self.laid, self.point(*x, *y)).contains(&panel_key())),
            InputEvent::Key { keysym, unshifted, mods, pressed: true, .. } => {
                let modifier = matches!(keysym, 0xffe1..=0xffee | 0xfe01..=0xfe0f);
                !modifier && !(*unshifted == 0x63 && mods.ctrl && !mods.alt && !mods.logo)
            }
            _ => false,
        };
        if elsewhere && self.chat.select.clear() { self.rebuild(cx); }
    }
    /// A click on the panel or its button. `None`: not the panel's key.
    pub(super) fn chat_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        // A press with Shift only selected: the click of a message, its link or its «Show all» does nothing more.
        let message = self.chat.showing && self.chat.frame.cards.iter().any(|c| [message_key(c.id), message_key(c.id).child_text("text"), more_key(c.id), more_key(c.id).child_text("label")].contains(&key));
        let done = if self.chat.select_only && message { Some(false) } else { self.chat_click_key(key, cx) };
        // The panel takes no keyboard: the terminal keeps what it had at the press.
        if done.is_some() && self.chat.keys_at_press.take() == Some(true) { self.give_keys(Holder::Terminal); }
        done
    }
    fn chat_click_key(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        if key == button_key() || key == close_key() { return Some(self.chat_toggle()); }
        if !self.chat.showing { return None; }
        if key == newer_key() || key == newer_key().child_text("label") { return Some(self.chat_newest()); }
        if let Some(&sort) = SORTS.iter().find(|s| key == sort_key(**s) || key == sort_key(**s).child_text("label")) {
            // A kind the conversation has none of has no switch (its choice is kept as it was).
            if self.chat.counts[sort as usize] == 0 { return Some(false); }
            self.chat.sorts ^= sort.bit();
            self.chat.reshow();
            let kinds = self.chat.kinds();
            self.persist_chat_kinds(kinds);
            return Some(true);
        }
        let ids: Vec<u64> = self.chat.frame.cards.iter().map(|c| c.id).collect();
        for id in ids {
            if key == more_key(id) || key == more_key(id).child_text("label") {
                if !self.chat.unfolded.remove(&id) { self.chat.unfolded.insert(id); }
                self.chat.reshow();
                return Some(true);
            }
            if key == message_key(id) || key == message_key(id).child_text("text") {
                // A click on a link of the message opens its address; the terminal stays where it is.
                if let Some(url) = self.chat.link_pressed(id) {
                    let mut command = std::process::Command::new("xdg-open");
                    command.arg(&url);
                    if let Err(e) = (self.link.hooks.spawn)(self.handle.as_ref(), command) { self.toast_error(trf("Could not open the link: {0}", &[&e]), cx); }
                    return Some(true);
                }
                // A click with Ctrl on a path or an address of the message opens it, as Ctrl+click in the terminal does,
                // resolved in the tab's project folder; the terminal stays where it is.
                if self.fields.ctrl() && let Some(word) = self.chat.word_pressed(id) {
                    let dir = super::view::selected_row(&self.model, &self.state).map(|row| row.project_id).and_then(|p| self.project_dir(p));
                    self.open_text_job(crate::term::open::Job::Open(word), dir);
                    return Some(true);
                }
                self.chat_jump(id, cx);
                return Some(true);
            }
        }
        None
    }
    /// The click on message `id`: the terminal scrolls to where Claude Code drew it and marks it there, or the note says
    /// why it cannot.
    fn chat_jump(&mut self, id: u64, cx: &mut Cx) {
        let Some(i) = id.checked_sub(self.chat.first).and_then(|i| usize::try_from(i).ok()).filter(|&i| i < self.chat.blocks.len()) else { return };
        self.chat.marked = Some(id);
        // In the reader: the reader scrolls to the paragraph of the message and marks it as a hit of its search.
        if self.shown_reader().is_some() {
            let block = &self.chat.blocks[i];
            self.chat.note = match self.reader.show_message(id, block.role, &block.text) {
                Ok(()) => None,
                Err(super::reader::NotShown::Thinking) => Some(tr("The reader does not show Claude's thinking.").into_owned()),
                Err(super::reader::NotShown::NotRead) => Some(tr("This message is not in the reader's text yet: Refresh reads the file again.").into_owned()),
            };
            return;
        }
        let shown = self.chat_source().map(|(s, _)| s);
        let Some(lines) = self.pane.as_ref().filter(|open| Some(&open.session) == shown.as_ref()).map(|open| open.pane.all_lines()) else {
            self.chat.note = Some(tr("The terminal of this session is not shown.").into_owned());
            return;
        };
        let messages: Vec<(Role, &str)> = self.chat.blocks.iter().map(|b| (b.role, b.text.as_str())).collect();
        let found = find::find(&lines, &messages, i);
        crate::timing::mark(format_args!("chat jump: message {i} of {}, {} terminal rows: {found:?}", messages.len(), lines.len()));
        let sort = Sort::of(self.chat.blocks[i].role);
        // A new click takes the last one's mark away, whether or not it finds its own place.
        if found.is_err() { self.with_pane(cx, |pane, cx| pane.clear_mark(cx)); }
        self.chat.note = match found {
            Ok(place) => if self.with_pane(cx, |pane, cx| pane.show_lines(place.first, place.last, cx)) == Some(true) { None } else { Some(tr("The terminal changed before it could scroll there.").into_owned()) },
            // The message is only here: the note says how to take its text.
            Err(find::Missing::NotDrawn) => Some(trf("Claude Code does not draw {0} in the terminal. {1}", &[&tr(sort.what()), &tr(SELECT_HINT)])),
            Err(find::Missing::NotFound) => {
                let why = match sort {
                    Sort::Tools | Sort::Output => tr("Claude Code drew it folded, or the history begins after it"),
                    _ => tr("the history begins after it (the conversation was resumed, cleared or compacted, or the history is shorter)"),
                };
                Some(trf("This message is not in the terminal's history: {0}. {1}", &[&why, &tr(SELECT_HINT)]))
            }
        };
    }
    /// «↓ N new messages»: the view goes to the newest message.
    fn chat_newest(&mut self) -> bool {
        self.chat.pager.scroll_to_end(self.chat.viewport);
        self.chat.unseen = 0;
        true
    }
    /// The panel's scroll moved in the tree (the wheel, the bar).
    pub(super) fn chat_scrolled(&mut self) {
        let y = self.state.tree.scroll.get(&scroll_key()).map_or(0, |o| o.y);
        self.chat.scrolled(y);
    }
    /// A step of `--script`.
    pub(super) fn script_chat(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        let nth = |ui: &Ui, n: usize| {
            // `last`: the newest long message of the ones laid out now.
            if n == usize::MAX { return ui.chat.frame.cards.iter().rev().map(|c| c.id).find(|&id| ui.chat.block(id).is_some_and(long)); }
            (n < ui.chat.pager.len()).then(|| ui.chat.pager.item(n).id)
        };
        let done = match step {
            Step::Toggle => self.chat_toggle(),
            Step::Kind(k) => self.chat_click_key(sort_key(SORTS[k]), cx).unwrap_or(false),
            Step::Click(n) => match nth(self, n) {
                Some(id) => { self.chat_jump(id, cx); true }
                None => false,
            },
            Step::More(n) => match nth(self, n) {
                Some(id) if self.chat.block(id).is_some_and(long) => { if !self.chat.unfolded.remove(&id) { self.chat.unfolded.insert(id); } self.chat.reshow(); true }
                _ => false,
            },
            Step::Scroll(dy) => { self.chat.pager.scroll_by(i64::from(px(dy as f32, self.state.scale120)), self.chat.viewport); true }
            Step::Newest => self.chat.unseen > 0 && self.chat_newest(),
        };
        if done { self.rebuild(cx) } else { (0, 0) }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::foreign::tests::{Rig, click, rig};
    use super::super::model::SessionRow;
    use super::super::view::session_key;
    use rustam_proto::frame::Message;
    use crate::app::Content;

    fn line(v: serde_json::Value) -> String { format!("{v}\n") }
    fn user(text: &str) -> String { line(serde_json::json!({"type": "user", "timestamp": "2026-12-01T10:00:00Z", "message": {"content": text}})) }
    fn said(items: serde_json::Value) -> String { line(serde_json::json!({"type": "assistant", "timestamp": "2026-12-01T10:00:01Z", "message": {"content": items}})) }
    fn answer(text: &str) -> String { said(serde_json::json!([{"type": "text", "text": text}])) }
    /// A small conversation with every kind of message in it.
    fn conversation() -> String {
        [user("first question"),
            said(serde_json::json!([{"type": "thinking", "thinking": "pondering"}, {"type": "text", "text": "first answer"}, {"type": "tool_use", "name": "Bash", "input": {"command": "ls"}}])),
            line(serde_json::json!({"type": "user", "message": {"content": [{"type": "tool_result", "content": "a.txt"}]}})),
            answer("second answer"),
            line(serde_json::json!({"type": "system", "subtype": "compact_boundary", "content": "Conversation compacted"})),
            user("second question"), answer("last answer")].concat()
    }
    /// The rig's window: session 1 ("s1") runs Claude Code with the conversation `text`, session 4 ("s4") a shell.
    fn window(name: &str, text: &str) -> Rig {
        let mut r = rig(name);
        let path = r.scratch.join("conversation.jsonl");
        std::fs::write(&path, text).unwrap();
        let mut model = r.ui.model.clone();
        model.sessions[0].transcript = Some(path);
        let shell = SessionRow { id: 4, name: "shell".into(), terminal: Some("s4".into()), claude: None, transcript: None, ..model.sessions[0].clone() };
        model.sessions.push(shell);
        r.ui.apply_model(model, &mut r.cx);
        click(&mut r, session_key(1));
        r
    }
    /// The texts of the messages laid out now, in order.
    fn cards(r: &Rig) -> Vec<String> {
        r.ui.chat.frame.cards.iter().filter(|c| r.ui.laid.get(message_key(c.id)).is_some()).map(|c| r.ui.chat.block(c.id).unwrap().text.clone()).collect()
    }
    fn open(r: &mut Rig) { click(r, button_key()); }
    /// The drawn chevron under `chevron_key` and every text leaf under `control`, which must carry no triangle glyph.
    fn chevron_and_texts(r: &Rig, control: Key, chevron_key: Key) -> (Option<Chevron>, Vec<String>) {
        fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
        fn texts(n: &Node, out: &mut Vec<String>) {
            if let Kind::Leaf(Leaf::Text(spec)) = &n.kind { out.push(spec.spans.iter().map(|s| s.text.as_str()).collect()); }
            for c in &n.children { texts(c, out); }
        }
        let kind = match find(&r.ui.root, chevron_key).map(|n| &n.kind) { Some(Kind::Leaf(Leaf::Image(spec))) => Chevron::of(&spec.source), _ => None };
        let mut out = Vec::new();
        texts(find(&r.ui.root, control).expect("the control is in the tree"), &mut out);
        assert!(out.iter().all(|t| !t.contains(['▸', '▾', '▴', '◂', '▼', '▶', '▲', '◀'])), "a triangle glyph in {out:?}");
        (kind, out)
    }
    fn at_end(r: &Rig) -> bool { r.ui.chat.pager.at_end(r.ui.chat.viewport) }

    #[test]
    fn the_button_shows_the_owners_turns_and_claudes_answers_in_order_and_keeps_the_terminals_keyboard() {
        let mut r = window("chat-open", &conversation());
        assert!(r.ui.laid.get(button_key()).is_some(), "a session with a conversation has the button");
        assert!(r.ui.laid.get(panel_key()).is_none());
        assert!(r.ui.term_keys(), "the terminal has the keyboard");
        open(&mut r);
        assert!(r.ui.laid.get(panel_key()).is_some());
        assert_eq!(cards(&r), ["first question", "first answer", "second answer", "second question", "last answer"]);
        assert!(at_end(&r), "the newest message is in the view");
        assert!(r.ui.term_keys(), "opening the panel leaves the keyboard in the terminal");
        let you = r.ui.laid.get(message_key(0)).unwrap().rect;
        let last = r.ui.laid.get(message_key(7)).unwrap().rect;
        assert!(you.y < last.y, "the oldest above, the newest below");
        // A shell has no conversation: no button, no panel.
        click(&mut r, session_key(4));
        assert!(r.ui.laid.get(button_key()).is_none() && r.ui.laid.get(panel_key()).is_none());
        // Back on the session the panel is open as it was left; «×» closes it.
        click(&mut r, session_key(1));
        assert!(r.ui.laid.get(panel_key()).is_some());
        click(&mut r, close_key());
        assert!(r.ui.laid.get(panel_key()).is_none() && r.ui.chat.follow.is_none() && r.ui.chat.source.is_none(), "closed, the panel follows nothing");
    }

    #[test]
    fn the_switches_choose_the_kinds_for_every_session_and_the_choice_is_kept_in_the_state_file() {
        let mut r = window("chat-kinds", &conversation());
        open(&mut r);
        click(&mut r, sort_key(Sort::Tools));
        click(&mut r, sort_key(Sort::Output));
        assert_eq!(cards(&r), ["first question", "first answer", "⚙ Bash — ls", "a.txt", "second answer", "second question", "last answer"]);
        click(&mut r, sort_key(Sort::You));
        click(&mut r, sort_key(Sort::Thinking));
        click(&mut r, sort_key(Sort::Other));
        assert_eq!(cards(&r), ["pondering", "first answer", "⚙ Bash — ls", "a.txt", "second answer", "Conversation compacted", "last answer"]);
        r.ui.flush_state();
        let saved = rustam_state::Store::open(r.scratch.join("window.json")).0.state().chat_kinds.clone();
        assert_eq!(saved, Some(["claude", "thinking", "tools", "output", "other"].map(String::from).to_vec()));
        // A window started on that file shows the same kinds; a file without the field, the default.
        let mut chat = Chat::default();
        chat.set_kinds(saved.as_deref());
        assert_eq!(chat.sorts, r.ui.chat.sorts);
        chat.set_kinds(None);
        assert_eq!(chat.kinds(), ["you", "claude"]);
        // Every kind hidden: the panel says how to bring them back.
        for sort in [Sort::Claude, Sort::Thinking, Sort::Tools, Sort::Output, Sort::Other] { click(&mut r, sort_key(sort)); }
        assert!(r.ui.laid.get(Key::from_text("chat-empty")).is_some());
    }

    /// The follow's news (an event of the file's watch) puts the new messages at the end; a view at the end stays there,
    /// one the owner scrolled up stays where he put it.
    #[test]
    fn new_messages_come_at_the_end_and_a_view_scrolled_up_stays() {
        let many: String = (0..40).map(|i| user(&format!("question {i}")) + &answer(&format!("answer {i} with some words to wrap over a line or two of the panel"))).collect();
        let mut r = window("chat-news", &many);
        open(&mut r);
        assert!(at_end(&r));
        let generation = r.ui.chat.generation;
        let block = |text: &str| Block { role: Role::User, time: None, text: text.into() };
        r.ui.chat.inbox.borrow_mut().push((generation, News::Added(vec![block("one more")])));
        r.ui.take_chat(&mut r.cx);
        assert_eq!(cards(&r).last().map(String::as_str), Some("one more"));
        assert!(at_end(&r), "the view followed the new message");
        r.ui.run_script(crate::ui::ScriptAction::Chat(Step::Scroll(-600)), &mut r.cx);
        let offset = r.ui.chat.pager.offset();
        assert!(!at_end(&r));
        r.ui.chat.inbox.borrow_mut().push((generation, News::Added(vec![block("and another")])));
        // News of a follow that was dropped is not taken.
        r.ui.chat.inbox.borrow_mut().push((generation - 1, News::Added(vec![block("stale")])));
        r.ui.take_chat(&mut r.cx);
        assert_eq!(r.ui.chat.pager.offset(), offset, "the owner's place stays");
        assert_eq!(r.ui.chat.blocks.last().map(|b| b.text.as_str()), Some("and another"));
        // The button under the messages says what came; a press goes to the newest and the button goes.
        assert_eq!(r.ui.chat.unseen, 1);
        assert!(r.ui.laid.get(newer_key()).is_some(), "the «new messages» button is shown");
        click(&mut r, newer_key());
        assert!(at_end(&r) && r.ui.chat.unseen == 0 && r.ui.laid.get(newer_key()).is_none());
        assert_eq!(cards(&r).last().map(String::as_str), Some("and another"));
    }

    /// A session of Claude Code has the button before its first record: the panel says there is nothing yet, and the
    /// conversation shows once its file comes. A shell has none.
    #[test]
    fn a_claude_session_has_the_button_before_its_first_message() {
        let mut r = window("chat-early", &conversation());
        let mut model = r.ui.model.clone();
        model.sessions[0].transcript = None;
        r.ui.apply_model(model, &mut r.cx);
        assert!(r.ui.laid.get(button_key()).is_none(), "the rig's tab is no Claude Code yet");
        let tab = rustam_state::Tab { session: "s1".into(), project: "/home/someone/p".into(), launch_name: "s1".into(), program: "claude".into(), claude_session_id: None, kind: rustam_state::TabKind::New, position: 0 };
        r.ui.link.store_mut().expect("the rig's state file").put_tab(tab).unwrap();
        r.ui.rebuild(&mut r.cx);
        assert!(r.ui.laid.get(button_key()).is_some(), "a Claude Code tab has the button from its start");
        open(&mut r);
        assert!(r.ui.laid.get(Key::from_text("chat-empty")).is_some() && r.ui.chat.body == Body::Ready && r.ui.chat.blocks.is_empty(), "«No messages yet»");
        // The first record: the row names the file, the panel reads it.
        let mut model = r.ui.model.clone();
        model.sessions[0].transcript = Some(r.scratch.join("conversation.jsonl"));
        r.ui.apply_model(model, &mut r.cx);
        assert_eq!(cards(&r).first().map(String::as_str), Some("first question"));
    }

    /// Closed and opened again, the panel shows the conversation it had, at its end, with what its follow read meanwhile,
    /// without reading the file again; another session's panel keeps its own; a tab that went takes its conversation.
    #[test]
    fn a_panel_opened_again_shows_its_conversation_without_reading_it_again() {
        let many: String = (0..40).map(|i| user(&format!("question {i}")) + &answer(&format!("answer {i}"))).collect();
        let mut r = window("chat-again", &many);
        open(&mut r);
        let generation = r.ui.chat.generation;
        r.ui.run_script(crate::ui::ScriptAction::Chat(Step::Scroll(-600)), &mut r.cx);
        open(&mut r);
        assert!(r.ui.laid.get(panel_key()).is_none());
        assert!(r.ui.chat.parked.contains_key("s1"), "closed, the conversation is kept");
        // The file is written anew: a panel that read it again would show this.
        std::fs::write(r.scratch.join("conversation.jsonl"), user("not read")).unwrap();
        // What the follow tells while the panel is closed waits for it.
        r.ui.chat.inbox.borrow_mut().push((generation, News::Added(vec![Block { role: Role::Assistant, time: None, text: "said meanwhile".into() }])));
        r.ui.take_chat(&mut r.cx);
        open(&mut r);
        assert_eq!(r.ui.chat.generation, generation, "the same follow, no new read");
        assert_eq!(r.ui.chat.blocks.len(), 81);
        assert_eq!(cards(&r).last().map(String::as_str), Some("said meanwhile"));
        assert!(at_end(&r), "opened again at the end");
        // The tab goes: its conversation goes with it.
        open(&mut r);
        let mut model = r.ui.model.clone();
        model.sessions.retain(|s| s.terminal.as_deref() != Some("s1"));
        r.ui.apply_model(model, &mut r.cx);
        assert!(!r.ui.chat.parked.contains_key("s1"));
    }

    /// A long file shows its end at once (`News::Preview`) and says the rest is being read; the whole read takes its place.
    #[test]
    fn the_end_of_a_long_conversation_shows_while_the_rest_is_read() {
        let mut r = window("chat-preview", &conversation());
        open(&mut r);
        let generation = r.ui.chat.generation;
        let t = |texts: &[&str]| Transcript { blocks: texts.iter().map(|t| Block { role: Role::User, time: None, text: (*t).into() }).collect(), previous: None, truncated: false, total_lines: texts.len() };
        r.ui.chat.inbox.borrow_mut().push((generation, News::Preview(t(&["newest"]))));
        r.ui.take_chat(&mut r.cx);
        assert_eq!(cards(&r), ["newest"]);
        assert!(r.ui.chat.partial, "the head says the earlier messages are being read");
        r.ui.chat.inbox.borrow_mut().push((generation, News::Read(t(&["oldest", "newest"]))));
        r.ui.take_chat(&mut r.cx);
        assert_eq!(cards(&r), ["oldest", "newest"]);
        assert!(!r.ui.chat.partial && at_end(&r));
    }

    /// Hundreds of messages: only the view's and a margin are laid out.
    #[test]
    fn a_long_conversation_lays_out_only_what_is_in_view() {
        let many: String = (0..600).map(|i| user(&format!("question {i}")) + &answer(&format!("answer {i}"))).collect();
        let mut r = window("chat-long", &many);
        open(&mut r);
        assert_eq!(r.ui.chat.pager.len(), 1200);
        let laid = cards(&r).len();
        assert!(laid > 5 && laid < 80, "{laid} messages laid out");
        assert_eq!(cards(&r).last().map(String::as_str), Some("answer 599"));
    }

    /// A long message shows its start and «Show all», which shows the whole text.
    #[test]
    fn a_long_message_folds_and_unfolds_without_losing_text() {
        let long = (0..300).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
        let mut r = window("chat-fold", &(user(&long) + &answer("short")));
        open(&mut r);
        let (shown, hidden) = shown_text(r.ui.chat.block(0).unwrap(), false);
        assert!(hidden > 0 && shown.ends_with('…'));
        assert_eq!(shown.trim_end_matches('…').chars().count() + hidden, long.chars().count(), "nothing is lost: what is hidden is counted");
        assert_eq!(*r.ui.chat.pager.item(0).text, shown, "the panel lays out the start");
        click(&mut r, more_key(0));
        assert!(r.ui.chat.unfolded.contains(&0));
        assert_eq!(*r.ui.chat.pager.item(0).text, long, "unfolded, the whole text is laid out (and measured again)");
        assert!(r.ui.laid.get(more_key(0)).is_some(), "«Show less» folds it back");
        r.ui.run_script(crate::ui::ScriptAction::Chat(Step::More(usize::MAX)), &mut r.cx);
        assert!(r.ui.chat.unfolded.is_empty(), "`chat-more last` is the newest long message laid out");
    }

    /// «Show all (N more characters)» ends in a drawn chevron down, «Show less» in one up; neither text has a glyph.
    #[test]
    fn show_all_and_show_less_carry_a_drawn_chevron_and_no_glyph() {
        let long = (0..300).map(|i| format!("word{i}")).collect::<Vec<_>>().join(" ");
        let mut r = window("chat-fold-chevron", &(user(&long) + &answer("short")));
        open(&mut r);
        let hidden = shown_text(r.ui.chat.block(0).unwrap(), false).1;
        let (more, chevron) = (more_key(0), more_key(0).child_text("chevron"));
        let (kind, texts) = chevron_and_texts(&r, more, chevron);
        assert_eq!(kind, Some(Chevron::Down), "folded: the chevron down");
        assert_eq!(texts, [format!("Show all ({hidden} more characters)")]);
        click(&mut r, more);
        let (kind, texts) = chevron_and_texts(&r, more, chevron);
        assert_eq!(kind, Some(Chevron::Up), "unfolded: the chevron up");
        assert_eq!(texts, ["Show less"]);
    }

    /// The terminal holds what Claude Code drew; a click on a message scrolls the terminal to it and selects its lines,
    /// with the keyboard left in the terminal. A message Claude Code does not draw, or one the history does not hold,
    /// says so in the panel.
    #[test]
    fn a_click_scrolls_the_terminal_to_the_message_or_says_why_it_cannot() {
        let text = user("an older turn") + &conversation();
        let mut r = window("chat-jump", &text);
        let welcome: rustam_proto::Welcome = serde_json::from_str(&format!("{{\"proto\":{}}}", rustam_proto::PROTO)).unwrap();
        let mut screen = String::from("❯ first question\r\n\r\n● first answer\r\n\r\n● Bash(ls)\r\n  ⎿  a.txt\r\n\r\n● second answer\r\n\r\n");
        for i in 0..200 { screen.push_str(&format!("output line {i}\r\n")); }
        screen.push_str("❯ second question\r\n\r\n● last answer\r\n\r\n❯ ");
        {
            let pane = &mut r.ui.pane.as_mut().expect("the session's terminal").pane;
            for message in [Message::Welcome(welcome), Message::SnapshotEnd, Message::Output(screen.into_bytes())] { pane.test_receive(message, &mut r.cx); }
        }
        open(&mut r);
        click(&mut r, sort_key(Sort::Thinking));
        click(&mut r, sort_key(Sort::You));
        click(&mut r, sort_key(Sort::You));
        r.ui.run_script(crate::ui::ScriptAction::Chat(Step::Scroll(-100_000)), &mut r.cx);
        // Block 1 is "first question" (block 0 is the older turn the terminal does not hold).
        click(&mut r, message_key(1));
        let (marked, selected, offset) = r.ui.pane.as_ref().unwrap().pane.marked_for_tests();
        assert_eq!(marked.as_deref().map(str::trim_end), Some("❯ first question"));
        assert_eq!(selected, None, "the mark is not a selection");
        assert!(offset > 0, "the terminal scrolled up into its history");
        assert!(r.ui.chat.note.is_none());
        assert!(r.ui.term_keys(), "the keyboard stays in the terminal");
        assert_eq!(r.ui.chat.marked, Some(1));
        click(&mut r, message_key(2));
        assert!(r.ui.chat.note.as_deref().is_some_and(|n| n.contains("does not draw")), "{:?}", r.ui.chat.note);
        assert!(r.ui.laid.get(note_key()).is_some(), "the note is in the panel");
        click(&mut r, message_key(0));
        assert!(r.ui.chat.note.as_deref().is_some_and(|n| n.contains("not in the terminal's history")), "{:?}", r.ui.chat.note);
        click(&mut r, message_key(3));
        let (marked, _, _) = r.ui.pane.as_ref().unwrap().pane.marked_for_tests();
        assert_eq!(marked.as_deref().map(str::trim_end), Some("● first answer"), "a new click moves the mark");
        assert!(r.ui.chat.note.is_none(), "a place found takes the note away");
    }

    /// The mark of a click is not a selection: the next Ctrl+C in the terminal interrupts the program, the owner's own
    /// selection in the terminal stays as it was, and his next input or scroll takes the mark away.
    #[test]
    fn after_a_click_ctrl_c_goes_to_the_program_and_the_owners_selection_stays() {
        use crate::wl::input::Modifiers;
        let text = conversation();
        let mut r = window("chat-ctrl-c", &text);
        let welcome: rustam_proto::Welcome = serde_json::from_str(&format!("{{\"proto\":{}}}", rustam_proto::PROTO)).unwrap();
        let mut screen = String::from("❯ first question\r\n\r\n● first answer\r\n\r\n");
        for i in 0..200 { screen.push_str(&format!("output line {i}\r\n")); }
        screen.push_str("❯ second question\r\n\r\n● last answer\r\n\r\n❯ ");
        {
            let pane = &mut r.ui.pane.as_mut().expect("the session's terminal").pane;
            for message in [Message::Welcome(welcome), Message::SnapshotEnd, Message::Output(screen.into_bytes())] { pane.test_receive(message, &mut r.cx); }
            pane.record_live();
        }
        open(&mut r);
        // Block 0 is "first question", block 2 "first answer" (1 is the thinking, hidden).
        click(&mut r, message_key(0));
        let (marked, selected, _) = r.ui.pane.as_ref().unwrap().pane.marked_for_tests();
        assert!(marked.is_some() && selected.is_none(), "{marked:?} {selected:?} {:?}", r.ui.chat.note);
        assert!(r.ui.term_keys());
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        for pressed in [true, false] {
            r.ui.event(InputEvent::Key { raw: 46, keysym: 0x63, unshifted: 0x63, base: 0x63, keypad: false, text: None, mods: ctrl, pressed, repeat: false }, &mut r.cx);
        }
        // Ctrl is let go (the compositor says so), so the next click is a plain one.
        r.ui.event(InputEvent::Modifiers(Modifiers::default()), &mut r.cx);
        let pane = &r.ui.pane.as_ref().unwrap().pane;
        assert_eq!(pane.recorded_inputs(), vec![vec![0x03]], "Ctrl+C interrupts the program");
        assert_eq!(pane.marked_for_tests().0, None, "the owner's input took the mark away");
        // The owner's own selection before a click stays after it.
        let pane = &mut r.ui.pane.as_mut().unwrap().pane;
        pane.select_all_for_tests();
        let before = pane.marked_for_tests().1;
        assert!(before.is_some());
        click(&mut r, message_key(2));
        let (marked, selected, _) = r.ui.pane.as_ref().unwrap().pane.marked_for_tests();
        assert!(marked.is_some(), "the click marked its lines");
        assert_eq!(selected, before, "and left the owner's selection as it was");
    }

    /// One panel at a time: the chat closes when the reports open and the other way round.
    #[test]
    fn the_chat_and_the_reports_take_each_others_place() {
        let mut r = window("chat-reports", &conversation());
        open(&mut r);
        click(&mut r, super::super::report::button_key());
        assert!(r.ui.laid.get(panel_key()).is_none() && r.ui.laid.get(super::super::report::panel_key()).is_some());
        open(&mut r);
        assert!(r.ui.laid.get(panel_key()).is_some() && r.ui.laid.get(super::super::report::panel_key()).is_none());
    }

    /// The panel's parts fit its height: the view the pager is given is the scroll's own.
    #[test]
    fn the_view_the_pager_is_given_is_the_scrolls_height_at_every_width() {
        let many: String = (0..80).map(|i| user(&format!("question {i}")) + &answer(&format!("answer {i}"))).collect();
        let mut r = window("chat-height", &many);
        open(&mut r);
        for w in [1500, 900, 500] {
            r.ui.resize(crate::app::Size { w, h: 1000 }, 120, &mut r.cx);
            let Some(scroll) = r.ui.laid.get(scroll_key()) else { continue };
            assert_eq!(scroll.inner.h, r.ui.chat.viewport, "{w} px");
        }
    }

    /// Only the kinds the conversation has get a switch, each with its count; a kind chosen but absent stays chosen, and
    /// gets its switch when its first message comes.
    #[test]
    fn only_the_kinds_present_have_switches_with_their_counts_and_an_absent_choice_is_kept() {
        let mut r = window("chat-present", &(user("one") + &answer("two") + &user("three")));
        r.ui.chat.set_kinds(Some(&["you".to_owned(), "claude".to_owned(), "thinking".to_owned()]));
        open(&mut r);
        let words = |r: &Rig, sort: Sort| -> Option<String> {
            fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
            match &find(&r.ui.root, sort_key(sort).child_text("label"))?.kind { Kind::Leaf(Leaf::Text(s)) => Some(s.spans.iter().map(|s| s.text.as_str()).collect()), _ => None }
        };
        assert_eq!(words(&r, Sort::You).as_deref(), Some("✓ You 2"));
        assert_eq!(words(&r, Sort::Claude).as_deref(), Some("✓ Claude 1"));
        for sort in [Sort::Thinking, Sort::Tools, Sort::Output, Sort::Other] { assert!(r.ui.laid.get(sort_key(sort)).is_none(), "{sort:?} has no switch"); }
        assert_eq!(r.ui.chat.rows.len(), 1, "two switches take one row");
        // A script's click on a switch that is not there changes nothing.
        r.ui.run_script(crate::ui::ScriptAction::Chat(Step::Kind(2)), &mut r.cx);
        assert!(r.ui.chat.shows(Sort::Thinking), "the choice of an absent kind is kept");
        let generation = r.ui.chat.generation;
        r.ui.chat.inbox.borrow_mut().push((generation, News::Added(vec![Block { role: Role::Thinking, time: None, text: "hmm".into() }])));
        r.ui.take_chat(&mut r.cx);
        assert_eq!(words(&r, Sort::Thinking).as_deref(), Some("✓ Thinking 1"));
        assert_eq!(cards(&r).last().map(String::as_str), Some("hmm"));
        // Every kind there hidden: the panel says so.
        for sort in [Sort::You, Sort::Claude, Sort::Thinking] { click(&mut r, sort_key(sort)); }
        assert!(r.ui.laid.get(Key::from_text("chat-empty")).is_some());
    }

    /// A drag over the messages selects their text (the Reports panel's code): the release puts it on PRIMARY and clicks
    /// no message, Ctrl+C copies it; a click on a message then scrolls the terminal and gives it the keyboard back.
    #[test]
    fn a_drag_over_the_messages_selects_their_text_and_a_click_still_jumps() {
        use crate::app::Board;
        use crate::wl::input::Modifiers;
        let mut r = window("chat-select", &conversation());
        open(&mut r);
        let centre = |r: &Rig, key: Key| { let i = r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is laid")).inner; (f64::from(i.x + i.w / 2), f64::from(i.y + i.h / 2)) };
        let (ax, ay) = centre(&r, message_key(7).child_text("text"));
        let (bx, by) = centre(&r, message_key(0).child_text("text"));
        r.ui.event(InputEvent::PointerMove { x: ax, y: ay }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x: ax, y: ay, button: 0x110, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerMove { x: bx, y: by }, &mut r.cx);
        assert!(r.ui.state.tree.pressed.is_none(), "the drag lets the tree's press go");
        r.cx.take_copies();
        r.ui.event(InputEvent::PointerButton { x: bx, y: by, button: 0x110, pressed: false }, &mut r.cx);
        let copies = r.cx.take_copies();
        let [(Board::Primary, text)] = copies.as_slice() else { panic!("one copy to PRIMARY: {copies:?}") };
        // In the rig a place in a text is its end: from the end of message 0 to the end of message 7.
        assert!(!text.contains("first question") && text.contains("first answer") && text.contains("second answer") && text.ends_with("second question"), "{text:?}");
        assert_eq!(r.ui.chat.marked, None, "the drag scrolled the terminal nowhere");
        assert!(!r.ui.term_keys(), "the selection has the keyboard, so Ctrl+C copies it");
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        for pressed in [true, false] {
            r.ui.event(InputEvent::Key { raw: 46, keysym: 0x63, unshifted: 0x63, base: 0x63, keypad: false, text: None, mods: ctrl, pressed, repeat: false }, &mut r.cx);
        }
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, text.clone())], "Ctrl+C copies it");
        // Ctrl is let go (the compositor says so), so the next click is a plain one.
        r.ui.event(InputEvent::Modifiers(Modifiers::default()), &mut r.cx);
        click(&mut r, message_key(2).child_text("text"));
        assert_eq!(r.ui.chat.marked, Some(2), "a click is still a click on the message");
        assert_eq!(r.ui.chat.select.selected(), None, "and takes the selection away");
        assert!(r.ui.term_keys(), "the terminal has the keyboard again");
    }

    /// With Shift held a press on the messages only selects: its click scrolls the terminal nowhere, marks nothing and
    /// writes no note; a drag selects (PRIMARY, then Ctrl+C), from a message's margin too; two and three clicks select
    /// the word and the line. Without Shift a click is still a click on the message, and its note says how to select.
    #[test]
    fn with_shift_a_press_on_the_messages_only_selects_and_without_it_a_click_jumps() {
        use crate::app::Board;
        use crate::wl::input::Modifiers;
        let mut r = window("chat-shift", &(conversation() + &user("one more\nthe last line")));
        open(&mut r);
        let shift = |r: &mut Rig, on: bool| r.ui.event(InputEvent::Modifiers(Modifiers { shift: on, ..Modifiers::default() }), &mut r.cx);
        let centre = |r: &Rig, key: Key| { let i = r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is laid")).inner; (f64::from(i.x + i.w / 2), f64::from(i.y + i.h / 2)) };
        let button = |r: &mut Rig, (x, y): (f64, f64), pressed: bool| r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed }, &mut r.cx);
        // A click with Shift: nothing but the (empty) selection.
        shift(&mut r, true);
        click(&mut r, message_key(0).child_text("text"));
        assert_eq!((r.ui.chat.marked, r.ui.chat.note.as_deref()), (None, None), "no jump, no mark, no note");
        // A drag with Shift from the margin of message 7 (beside its text, on no text) to message 0.
        let card = r.ui.laid.get(message_key(7)).unwrap().rect;
        let margin = (f64::from(card.x + 2), f64::from(card.y + card.h / 2));
        let (bx, by) = centre(&r, message_key(0).child_text("text"));
        r.ui.event(InputEvent::PointerMove { x: margin.0, y: margin.1 }, &mut r.cx);
        button(&mut r, margin, true);
        r.ui.event(InputEvent::PointerMove { x: bx, y: by }, &mut r.cx);
        r.cx.take_copies();
        button(&mut r, (bx, by), false);
        let copies = r.cx.take_copies();
        let [(Board::Primary, text)] = copies.as_slice() else { panic!("one copy to PRIMARY: {copies:?}") };
        // In the rig a place in a text is its end: from the end of message 0 to the end of message 7.
        assert!(!text.contains("first question") && text.contains("first answer") && text.contains("second answer"), "{text:?}");
        assert_eq!((r.ui.chat.marked, r.ui.chat.note.as_deref()), (None, None), "the drag scrolled the terminal nowhere");
        shift(&mut r, false);
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        for pressed in [true, false] {
            r.ui.event(InputEvent::Key { raw: 46, keysym: 0x63, unshifted: 0x63, base: 0x63, keypad: false, text: None, mods: ctrl, pressed, repeat: false }, &mut r.cx);
        }
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, text.clone())], "Ctrl+C copies it");
        r.ui.event(InputEvent::Modifiers(Modifiers::default()), &mut r.cx);
        // Without Shift a press in the margin selects nothing: the drag is no selection.
        let card = r.ui.laid.get(message_key(7)).unwrap().rect;
        let margin = (f64::from(card.x + 2), f64::from(card.y + card.h / 2));
        r.ui.event(InputEvent::PointerMove { x: margin.0, y: margin.1 }, &mut r.cx);
        button(&mut r, margin, true);
        r.ui.event(InputEvent::PointerMove { x: bx, y: by }, &mut r.cx);
        button(&mut r, (bx, by), false);
        assert_eq!(r.ui.chat.select.selected(), None);
        // Two and three clicks with Shift on the last message (in the rig a place in a text is its end): its last word,
        // then its last line; the terminal is not scrolled.
        let last = message_key(9).child_text("text");
        shift(&mut r, true);
        click(&mut r, last);
        click(&mut r, last);
        assert_eq!(r.ui.chat.select.selected().as_deref(), Some("line"), "two clicks: the word");
        click(&mut r, last);
        assert_eq!(r.ui.chat.select.selected().as_deref(), Some("the last line"), "three clicks: the line");
        assert_eq!((r.ui.chat.marked, r.ui.chat.note.as_deref()), (None, None));
        shift(&mut r, false);
        // Without Shift: a click on the message, and the note of a message the history does not hold says how to select.
        click(&mut r, message_key(0).child_text("text"));
        assert_eq!(r.ui.chat.marked, Some(0), "a click is a click on the message");
        assert!(r.ui.chat.note.as_deref().is_some_and(|n| n.ends_with("Hold Shift and drag to select its text.")), "{:?}", r.ui.chat.note);
    }

    #[test]
    fn the_script_names_the_steps() {
        assert_eq!(parse_step("chat-toggle"), Some(Ok(Step::Toggle)));
        assert_eq!(parse_step("chat-kind 3"), Some(Ok(Step::Kind(3))));
        assert!(matches!(parse_step("chat-kind 9"), Some(Err(_))));
        assert_eq!(parse_step("chat-click 2"), Some(Ok(Step::Click(2))));
        assert_eq!(parse_step("chat-scroll -40"), Some(Ok(Step::Scroll(-40))));
        assert_eq!(parse_step("chat-more last"), Some(Ok(Step::More(usize::MAX))));
        assert_eq!(parse_step("chat-newest"), Some(Ok(Step::Newest)));
        assert_eq!(parse_step("report-toggle"), None);
    }

    /// A message's Markdown is shown rendered: no markers in its text, its strong words bold and its code monospace; a
    /// selection of all of it copies the message as written, markers and all.
    #[test]
    fn a_message_shows_its_markdown_rendered_and_a_copy_gives_it_as_written() {
        let source = "**Bold** and `code`";
        let mut r = window("chat-md", &user(source));
        open(&mut r);
        fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
        let Some(Kind::Leaf(Leaf::Text(spec))) = find(&r.ui.root, message_key(0).child_text("text")).map(|n| &n.kind) else { panic!("the message's text is laid out") };
        let shown: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
        assert!(shown.ends_with("\nBold and code") && !shown.contains("**") && !shown.contains('`'), "{shown:?}");
        assert!(spec.spans.iter().any(|s| s.text == "Bold" && s.weight == 700), "a bold span");
        assert!(spec.spans.iter().any(|s| s.text == "code" && s.family.as_deref() == Some("monospace")), "a monospace span");
        assert!(r.ui.chat.select.select_all());
        let copied = r.ui.chat.select.selected().expect("all of it is selected");
        assert!(copied.starts_with("You") && copied.ends_with(&format!("\n{source}")), "{copied:?}");
        // A part of the text shown copies the part of the message it came from.
        let key = message_key(0).child_text("text");
        let bold = shown.find("Bold").unwrap();
        r.ui.chat.select.select(read_select_end(key, bold), read_select_end(key, bold + 4));
        assert_eq!(r.ui.chat.select.selected().as_deref(), Some("**Bold**"));
    }
    fn read_select_end(key: Key, at: usize) -> super::super::read_select::End { super::super::read_select::End { key, at } }

    /// A click on a link of a message opens its address with `xdg-open` and leaves the terminal where it is; a click on a
    /// message elsewhere is still a click on the message.
    #[test]
    fn a_click_on_a_link_opens_it_and_leaves_the_terminal_alone() {
        let mut r = window("chat-link", &(user("a question") + &answer("see [the docs](https://example.com/a)")));
        open(&mut r);
        // In the rig a place in a text is its end: the press is on the link's last letter.
        click(&mut r, message_key(1).child_text("text"));
        assert_eq!(*r.spawned.borrow(), vec![("xdg-open".to_string(), vec!["https://example.com/a".to_string()])]);
        assert_eq!(r.ui.chat.marked, None, "the terminal was not scrolled");
        assert!(r.ui.chat.note.is_none());
        click(&mut r, message_key(0).child_text("text"));
        assert_eq!(r.ui.chat.marked, Some(0), "no link under the press: a click on the message");
        assert_eq!(r.spawned.borrow().len(), 1);
    }
    /// A click with Ctrl on a path written in a message asks the worker of `term::open` to open it, as Ctrl+click in the
    /// terminal does, and leaves the terminal where it is; without Ctrl it is a click on the message.
    #[test]
    fn a_ctrl_click_on_a_path_in_a_message_opens_it_and_a_plain_click_jumps() {
        use crate::term::open::{Job, PathText};
        use crate::wl::input::Modifiers;
        let mut r = window("chat-path", &(user("a question") + &answer("see /tmp/x.txt")));
        open(&mut r);
        r.ui.event(InputEvent::Modifiers(Modifiers { ctrl: true, ..Modifiers::default() }), &mut r.cx);
        // In the rig a place in a text is its end: the press is on the path's last letter.
        click(&mut r, message_key(1).child_text("text"));
        let word = PathText { text: "/tmp/x.txt".into(), glued: Vec::new(), spaced: vec!["see /tmp/x.txt".into()] };
        assert_eq!(std::mem::take(&mut r.ui.reader.open_jobs), [Job::Open(word)]);
        assert_eq!(r.ui.chat.marked, None, "the terminal was not scrolled");
        r.ui.event(InputEvent::Modifiers(Modifiers::default()), &mut r.cx);
        click(&mut r, message_key(1).child_text("text"));
        assert!(r.ui.reader.open_jobs.is_empty(), "without Ctrl nothing is opened");
        assert_eq!(r.ui.chat.marked, Some(1), "a click on the message");
    }
    /// Critic 4 (C5): Ctrl held while the keyboard leaves the window (Alt+Tab with Ctrl down, a shortcut of the desktop)
    /// is let go with it: the release never comes to a window without the keyboard, and a click when it is back was a
    /// Ctrl+click that opened the path.
    #[test]
    fn ctrl_held_when_the_keyboard_left_is_let_go_with_it() {
        use crate::wl::input::{Modifiers, keyboard_gone};
        let mut r = window("chat-ctrl-left", &(user("a question") + &answer("see /tmp/x.txt")));
        open(&mut r);
        let mut mods = Modifiers { ctrl: true, ..Modifiers::default() };
        r.ui.event(InputEvent::Modifiers(mods), &mut r.cx);
        let mut events = Vec::new();
        keyboard_gone(&mut mods, &mut events);
        for ev in events { r.ui.event(ev, &mut r.cx); }
        r.ui.event(InputEvent::KeyboardFocus(true), &mut r.cx);
        assert!(!mods.ctrl && !r.ui.fields.ctrl(), "the window's copy and the window's places let Ctrl go");
        click(&mut r, message_key(1).child_text("text"));
        assert!(r.ui.reader.open_jobs.is_empty(), "a plain click opens nothing");
        assert_eq!(r.ui.chat.marked, Some(1), "a click on the message");
    }
}
