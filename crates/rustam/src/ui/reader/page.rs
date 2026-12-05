//! The conversation read (`Ready`) and what is in the tree of it (`Frame`): its paragraphs, the pager, the "Tool output"
//! switch, the search, and the nodes of the reader's work area.
use super::*;
use crate::i18n::{tr, tr_key, trf};
use crate::ui::markdown::{self, Doc};

fn name_of(role: Role) -> Option<&'static str> {
    match role { Role::User => Some(tr_key("You")), Role::Assistant => Some("Claude"), Role::ToolResult => Some(tr_key("Tool output")), Role::System => Some(tr_key("System")), Role::Summary => Some(tr_key("Summary")), Role::Output => Some(tr_key("Output")), Role::Thinking => Some(tr_key("Thinking")), Role::Tool => None }
}
fn label_color(role: Role) -> Color {
    match role { Role::User => rustam_style::Role::Accent.color(), Role::Assistant => rustam_style::Role::Text.color(), _ => rustam_style::Role::TextMuted.color() }
}
/// The label line of a paragraph as the old hub's text has it: the role and the local time, then a new line; none for a tool call.
fn label_of(block: &Block) -> Option<String> {
    let name = tr(name_of(block.role)?);
    Some(block.time.map_or_else(|| format!("{name}\n"), |t| format!("{name} · {}\n", t.with_timezone(&Local).format("%H:%M"))))
}
/// A paragraph as shown: its label line (empty for a tool call) and its text's Markdown rendered (`markdown.rs`, as the chat
/// panel shows it).
pub(super) fn shown_parts(block: &Block) -> (String, Doc) { (label_of(block).unwrap_or_default(), markdown::parse(&block.text)) }
/// The whole text of a paragraph as shown, its label line and its rendered text: what the selection counts its places in and
/// the search finds in. A copy gives the text as written (`Ready::selected_text`).
pub(super) fn full_of(block: &Block) -> String {
    let (mut full, doc) = shown_parts(block);
    full.push_str(doc.text());
    full
}
/// The tool output is smaller: the old hub's `tool_result` tag has the scale 0.9.
const TOOL_SCALE: f32 = 0.9;
/// One line of the reader's text as a multiple of its size (what the arrow keys scroll by, and what a page keeps of the one before).
pub(super) const LINE: f32 = 1.4;
/// The size of the reader's text, logical px: the size of the config's `font` (pt, at 96 dpi, as GTK takes it) times the zoom.
pub(super) fn text_px(pt: f64, zoom: f32) -> f32 { (pt * 96.0 / 72.0) as f32 * zoom }
/// The text of a paragraph at the size `size` (logical px): the label line (role and local time; none for a tool call) and the
/// text, both of the paragraph's size, as one tag of the old hub covers both. The second number is where the text begins in the
/// joined string (what the hits count from). `family`: the config's font family (the old hub's text view is monospace in it); `None`:
/// the interface font.
pub(super) fn spec_of(block: &Block, size: f32, family: Option<&Arc<str>>) -> (TextSpec, usize) {
    let size = if block.role == Role::ToolResult { size * TOOL_SCALE } else { size };
    let mut spans = Vec::new();
    let mut body_at = 0;
    if let Some(line) = label_of(block) {
        body_at = line.len();
        spans.push(Span { text: line, color: label_color(block.role), size, weight: 700, italic: false, image: None, family: family.cloned() });
    }
    let color = match block.role { Role::User | Role::Assistant => rustam_style::Role::Text.color(), _ => rustam_style::Role::TextMuted.color() };
    let base = markdown::Base { size, color, family: family.cloned(), italic: matches!(block.role, Role::System | Role::Summary) };
    spans.extend(markdown::spans(&markdown::parse(&block.text), &base));
    // The conversation's text may be selected (a finger held on it takes a word, `touch_text.rs`).
    (TextSpec { spans, wrap: true, ellipsis: false, selectable: true, caret: None }, body_at)
}


/// A paragraph of this many bytes of text or more is laid out on the reader's worker the first time it is measured: its first
/// layout on the loop cost about 1.3 µs a byte of prose (26 ms for 18 KB, a stall as it came into the view, 26.11), and 2 to 9
/// µs a byte of a tool's output (monospace, tables, many short words: 13 ms for 3.3 KB, 12.8 ms for 1.5 KB; 2.12, release, a
/// 19 MB conversation), so a bound of 4 KB still let a paragraph take most of a frame on the loop.
const LONG: usize = 1024;
/// How much of the text such a paragraph shows until its layout comes (laid out on the loop: 3 ms at most at the cost above).
const PREVIEW: usize = 768;
/// The text whose width per character gives the estimate of a long paragraph's lines.
const SAMPLE: &str = "The quick brown fox jumps over the lazy dog, 0123456789.";
/// The height of a long paragraph until its layout comes: each line of its text as many lines of the width as its characters
/// fill at the width per character of `SAMPLE` in its style, each a line of its size high (as `text::layout` lays them).
fn estimate(spec: &TextSpec, width: i32, cx: &Cx) -> i32 {
    let (mut lines, mut line_h, mut run) = (0i64, 0i32, 0usize);
    let mut per_line = 1usize;
    for span in &spec.spans {
        let st = text::style(span, 1.0);
        let sample = cx.measure_text(SAMPLE, &st);
        line_h = line_h.max(cx.measure_text("Mg", &st).h as i32);
        let char_w = (f64::from(sample.w) / SAMPLE.chars().count() as f64).max(1.0);
        per_line = ((f64::from(width.max(1)) / char_w) as usize).max(1);
        for c in span.text.chars() {
            if c == '\n' { lines += run.div_ceil(per_line).max(1) as i64; run = 0; } else { run += 1; }
        }
    }
    lines += run.div_ceil(per_line).max(1) as i64;
    i32::try_from(lines * i64::from(line_h)).unwrap_or(i32::MAX)
}
/// The text engine loads a face the first time a text asks for it, on the window's loop: a family and size its own
/// (a fontconfig query and a FreeType face: 3-4 ms for the reader's monospace, 3 ms for its bold) and a font for a sign the
/// family lacks (a fontconfig sort: 2-5 ms for the tool call's "⚙"). Loaded by the first paragraph of each style that came
/// into the view, they were a step of 7 ms when a tool call scrolled in (26.11). Here each role's label and text style asks
/// for them once, with the signs the reader's own lines carry (`label_of`, the transcript's "⚙ name — " of a tool call).
pub(super) fn load_faces(size: f32, family: Option<&Arc<str>>, cx: &Cx) {
    for role in [Role::User, Role::Assistant, Role::Tool, Role::ToolResult, Role::System, Role::Summary, Role::Output] {
        let block = Block { role, time: None, text: "⚙ Mg · — 0123456789".into() };
        for span in &spec_of(&block, size, family).0.spans { cx.measure_text(&span.text, &text::style(span, 1.0)); }
    }
}
/// The start of a long paragraph's text (`PREVIEW` bytes, cut after a blank), what it shows until its layout comes: its first
/// lines are the lines of the whole text.
fn preview_of(spec: &TextSpec) -> TextSpec {
    let mut left = PREVIEW;
    let spans = spec.spans.iter().map(|s| {
        let mut cut = s.text.len().min(left);
        while !s.text.is_char_boundary(cut) { cut -= 1; }
        if cut < s.text.len() && let Some(blank) = s.text[..cut].rfind(char::is_whitespace) { cut = blank + 1; }
        left -= cut.min(left);
        Span { text: s.text[..cut].to_owned(), color: s.color, size: s.size, weight: s.weight, italic: s.italic, image: s.image.clone(), family: s.family.clone() }
    }).collect();
    TextSpec { spans, wrap: spec.wrap, ellipsis: spec.ellipsis, selectable: spec.selectable, caret: spec.caret }
}
/// A layout asked of the reader's worker: the paragraph of block `id`, its spec at `width` and `scale`, and its key (`text_key`).
pub(super) struct Ask { pub(super) id: u64, pub(super) key: u64, pub(super) spec: TextSpec, pub(super) width: i32, pub(super) scale: u32 }

/// One paragraph in the tree: its text, its height, the boxes of the hits and of the selection under its text.
/// `body_at`: where the text begins in the spec's joined string (`spec_of`). `preview`: a long paragraph whose layout is on its
/// way: the spec is the start of its text (`preview_of`), and the boxes come with the layout.
pub(super) struct Para { pub(super) id: u64, pub(super) spec: TextSpec, body_at: usize, height: i32, boxes: Vec<Box4>, pub(super) chosen: Vec<(i32, i32, i32, i32)>, pub(super) preview: bool }
/// What is in the tree now: the paragraphs of the window and the room before and after them. `texts`: the `Ready::texts` its
/// paragraphs' specs were made for; the next layout takes the spec of a paragraph still in the window from here.
#[derive(Default)]
pub(super) struct Frame { scale: u32, first_y: i64, total: i64, texts: u64, pub(super) paras: Vec<Para> }

/// Where the next layout puts the view of a conversation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Place {
    /// Where the pager stands.
    Kept,
    /// At the end of the conversation.
    End,
    /// The paragraph of block `id` at `screen` device px (at most zero) from the top of the view, as measured at `scale`.
    At { id: u64, screen: i64, scale: u32 },
}
/// The pager to `place` (`shown`: the blocks that are its paragraphs; `scale`: the scale now).
fn put(pager: &mut Pager, shown: &[usize], place: Place, viewport: i32, scale: u32) {
    match place {
        Place::Kept => {}
        Place::End => pager.scroll_to_end(viewport),
        Place::At { id, screen, scale: was } => {
            // The block, or the first one shown after it when the switch hides it now.
            let index = shown.partition_point(|&b| (b as u64) < id);
            if index >= pager.len() { pager.scroll_to_end(viewport); return; }
            let screen = screen * i64::from(scale) / i64::from(was.max(1));
            pager.scroll_by(pager.y_of(index) - screen - pager.offset(), viewport);
        }
    }
}
/// What a reader keeps of its conversation while its row is not shown (the text itself is read again when the row comes back):
/// the "Tool output" switch, the search field and its current hit, the selection with the fingerprint of the blocks it
/// covers, and the place of the view.
pub(super) struct Held { tools: bool, find: Editor, hit: Option<usize>, chosen: Option<((Spot, Spot), u64)>, place: Place }
/// The fingerprint of `blocks`: the selection given back to a text read again stays only on the same blocks.
fn fingerprint(blocks: &[Block]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for b in blocks { (b.role as u8).hash(&mut h); b.time.hash(&mut h); b.text.hash(&mut h); }
    h.finish()
}
/// The text searched for: the first line of the search field.
fn query_of(find: &Editor) -> String { find.text().split(['\r', '\n']).next().unwrap_or("").to_string() }

pub(super) struct Ready {
    pub(super) blocks: Vec<Block>,
    /// What the search finds in each block: its Markdown rendered, made with the reading (`Read`). Parsed on the loop at
    /// every new search list, 6420 blocks were a frame of 11.5 ms when "Tool output" was switched (3.12).
    searched: Vec<Arc<str>>,
    truncated: bool,
    total_lines: usize,
    /// "Tool output" is shown. Off at the opening, as in the old hub.
    pub(super) tools: bool,
    /// The blocks that are paragraphs now (indices into `blocks`).
    pub(super) shown: Vec<usize>,
    pub(super) pager: Pager,
    /// The text searched for (the first line of the field), and the field it is typed in; the pager holds the hits.
    pub(super) query: String,
    pub(super) find: Editor,
    /// The left button in the search field (where it puts the caret, the clicks counted, the drag).
    pub(super) find_pointer: FieldPointer,
    /// The selection of the text, as (where it began, where it ends); none when nothing is selected. A press of the button on the
    /// text that is waiting for its release, and the last press (for double and triple clicks).
    pub(super) chosen: Option<(Spot, Spot)>,
    pub(super) drag: Option<Drag>,
    pub(super) clicks: Option<Clicks>,
    /// The size of the config's font the heights were measured at, pt.
    pt: f64,
    /// The family of the config's font the heights were measured at.
    family: Option<Arc<str>>,
    /// What the pager was made for (0: not yet).
    scale: u32,
    width: i32,
    pub(super) viewport: i32,
    /// Where the next layout puts the view: the reader just opened goes to the end of the conversation; one given back to its
    /// row, or at another scale, to the paragraph that was at the top.
    place: Place,
    pub(super) frame: Frame,
    /// The file this conversation says it continues, when that is an existing file other than the one shown.
    pub(super) previous: Option<PathBuf>,
    /// The zoom the heights of the pager were measured at.
    pub(super) zoom: f32,
    /// How many paragraphs the layouts have measured (the pager asks for the heights it does not have).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) measured: u64,
    /// Which texts the paragraphs have: one more each time the blocks are read again or the font's size or family changes. A spec
    /// made for other texts is not taken again.
    texts: u64,
    /// How many paragraph specs the layouts have made (`spec_of`, its text cloned).
    #[cfg_attr(not(test), allow(dead_code))]
    pub(super) specs_made: u64,
    /// The long paragraphs (`LONG`) whose layout the worker makes: block id → the key of the layout asked for. Until it comes
    /// (`laid`) the paragraph has its estimated height and shows the start of its text.
    pub(super) pending: HashMap<u64, u64>,
    /// The layouts the last `prepare` asked for, for the host to give to the worker.
    pub(super) asks: Vec<Ask>,
    /// The block the chat panel's click went to (`show_block`): its paragraph is marked as the current hit of a search is,
    /// until a search or another click takes its place.
    pub(super) marked: Option<u64>,
}
/// A conversation read, with the text the search finds in each of its blocks (`Ready::searched`): made on the thread that
/// read the file (the reader's worker), not on the window's loop.
pub struct Read { t: Transcript, searched: Vec<Arc<str>> }
impl From<Transcript> for Read {
    fn from(t: Transcript) -> Self {
        let searched = t.blocks.iter().map(|b| Arc::from(markdown::parse(&b.text).into_text())).collect();
        Self { t, searched }
    }
}
impl Read {
    /// The file read before this one (`Transcript::previous`).
    pub(super) fn previous_mut(&mut self) -> &mut Option<PathBuf> { &mut self.t.previous }
}
impl Ready {
    pub(super) fn new(read: impl Into<Read>, zoom: f32, (pt, family): (f64, Option<Arc<str>>)) -> Self {
        let Read { t, searched } = read.into();
        let mut ready = Self { blocks: t.blocks, searched, truncated: t.truncated, total_lines: t.total_lines, tools: false, shown: Vec::new(), pager: Pager::new(0, 0), query: String::new(), find: Editor::new(), find_pointer: FieldPointer::default(), chosen: None, drag: None, clicks: None, pt, family, scale: 0, width: 0, viewport: 0, place: Place::End, frame: Frame::default(), previous: t.previous, zoom, measured: 0, texts: 1, specs_made: 0, pending: HashMap::new(), asks: Vec::new(), marked: None };
        ready.reshow();
        ready
    }
    /// The same file, read again: the paragraphs are the new ones, the switch and the search stay, the first visible paragraph stays
    /// where it is on the screen, and a reader that was at the end stays at the end. The selection stays when the paragraphs it
    /// covers are the same; else it goes.
    pub(super) fn update(&mut self, read: impl Into<Read>) {
        let Read { t, searched } = read.into();
        let at_end = self.viewport > 0 && self.pager.at_end(self.viewport);
        if let Some((a, b)) = self.chosen {
            let (from, to) = (a.block.min(b.block), a.block.max(b.block));
            let same = to < t.blocks.len() && (from..=to).all(|i| { let (old, new) = (&self.blocks[i], &t.blocks[i]); old.role == new.role && old.time == new.time && old.text == new.text });
            if !same { self.chosen = None; self.drag = None; }
        }
        // A layout on its way stays wanted only for a block that is the same.
        let blocks = &self.blocks;
        self.pending.retain(|&id, _| { let i = id as usize; i < t.blocks.len() && { let (old, new) = (&blocks[i], &t.blocks[i]); old.role == new.role && old.time == new.time && old.text == new.text } });
        self.blocks = t.blocks; self.searched = searched; self.truncated = t.truncated; self.total_lines = t.total_lines; self.previous = t.previous;
        self.texts += 1;
        self.reshow();
        if at_end { self.pager.scroll_to_end(self.viewport); }
    }
    /// The window's language changed: the label line of each paragraph ("You", "Output", …, `label_of`) is made of other words,
    /// so the specs and heights made before are not taken again (as for another font) and the selection, which counts its
    /// places in the label and the text together, goes.
    pub(super) fn language_changed(&mut self) {
        self.texts += 1;
        self.pager.forget_heights();
        self.pending.clear();
        self.chosen = None;
        self.drag = None;
    }
    /// The logical px of the text now.
    fn size(&self) -> f32 { text_px(self.pt, self.zoom) }
    /// The reader shows no thinking (the chat panel's filter does): a block of it is never a paragraph here.
    pub(super) fn shown_block(&self, block: usize) -> bool { self.blocks.get(block).is_some_and(|b| b.role != Role::Thinking && (self.tools || b.role != Role::ToolResult)) }
    /// A key that moves the view (the keyboard being in the text): Up and Down by a line, Page Up and Page Down by what is seen less
    /// a line, Home and End (with or without Ctrl) to the ends, as the scrolled text view of the old hub moves on them. True when
    /// the key is one of these (it is the reader's even when the view stands at its end).
    pub(super) fn scroll_key(&mut self, keysym: u32, mods: Modifiers) -> bool {
        if mods.alt || mods.logo || mods.shift { return false; }
        let line = i64::from(px(self.size() * LINE, self.scale.max(1))).max(1);
        let page = (i64::from(self.viewport) - line).max(line);
        let dy = match keysym {
            0xff52 if !mods.ctrl => -line, 0xff54 if !mods.ctrl => line,
            0xff55 if !mods.ctrl => -page, 0xff56 if !mods.ctrl => page,
            0xff50 => i64::MIN / 2, 0xff57 => i64::MAX / 2,
            _ => return false,
        };
        self.pager.scroll_by(dy, self.viewport);
        true
    }
    /// The search text follows the field: when the first line of the field changed, the hits are found again and the first one shown.
    pub(super) fn sync_query(&mut self, m: &dyn Measure, scale: u32) {
        let line = query_of(&self.find);
        if line == self.query { return; }
        self.query = line;
        self.marked = None;
        if self.query.is_empty() { self.pager.search("", false); } else { self.research(m, scale); }
    }
    /// The paragraphs for the switch as it is now; the anchor stays, the search runs again.
    pub(super) fn reshow(&mut self) {
        self.shown = (0..self.blocks.len()).filter(|&i| self.shown_block(i)).collect();
        // The search finds in the text shown (its Markdown rendered): its hits are on the words seen.
        let began = crate::timing::on().then(std::time::Instant::now);
        let items: Vec<Item> = self.shown.iter().map(|&i| Item { id: i as u64, kind: self.blocks[i].role as u8, text: self.searched[i].clone() }).collect();
        if let Some(at) = began { crate::timing::mark(format_args!("reader search list: {} paragraphs in {:.1} ms", items.len(), at.elapsed().as_secs_f64() * 1000.0)); }
        self.pager.set_items(items);
        if !self.query.is_empty() { self.pager.search(&self.query, false); }
    }
    fn research(&mut self, m: &dyn Measure, scale: u32) {
        self.pager.search(&self.query, false);
        self.step(1, m, scale);
    }
    /// The next (`dir` 1) or previous (-1) hit, round the ring, and the scroll to it.
    pub(super) fn step(&mut self, dir: i32, m: &dyn Measure, scale: u32) {
        let found = if dir >= 0 { self.pager.next_hit().is_some() } else { self.pager.prev_hit().is_some() };
        let Some(hit) = self.pager.current_hit().filter(|_| found) else { return };
        let (blocks, size, family) = (&self.blocks, self.size(), self.family.as_ref());
        let mut measure = |item: &Item, w: i32| m.text(&spec_of(&blocks[item.id as usize], size, family).0, Some(w), scale).h;
        self.pager.reveal_hit(hit, self.viewport, &mut measure);
    }
    /// The chat panel's click on the message of `block`: its paragraph comes to the top of the view and is marked. A
    /// tool's output hidden by the switch is shown (the switch turns on).
    pub(super) fn show_block(&mut self, block: usize) {
        if !self.shown_block(block) && self.blocks.get(block).is_some_and(|b| b.role == Role::ToolResult) { self.tools = true; self.reshow(); }
        self.marked = Some(block as u64);
        self.place = Place::At { id: block as u64, screen: 0, scale: self.scale.max(1) };
    }
    pub(super) fn counter(&self) -> String { trf("{0} of {1}", &[&self.pager.current_hit().map_or(0, |c| c + 1), &self.pager.hits().len()]) }
    /// The place of the view now: the end when it stands at the end (a conversation that grew meanwhile is seen at its new end),
    /// else the paragraph at the top. A place not laid out yet stays what it is.
    fn place_now(&self) -> Place {
        if self.scale == 0 || self.place != Place::Kept { return self.place; }
        if self.viewport > 0 && self.pager.at_end(self.viewport) { return Place::End; }
        self.pager.first_visible().map_or(Place::End, |(index, screen)| Place::At { id: self.pager.item(index).id, screen, scale: self.scale })
    }
    /// What the reader keeps while its row is not shown.
    pub(super) fn held(&self) -> Held {
        let chosen = self.chosen.and_then(|(a, b)| self.blocks.get(a.block.min(b.block)..=a.block.max(b.block)).map(|covered| ((a, b), fingerprint(covered))));
        Held { tools: self.tools, find: self.find.clone(), hit: self.pager.current_hit(), chosen, place: self.place_now() }
    }
    /// The text of a row read again when the row came back: what the reader kept goes on it. The selection comes back only when
    /// the blocks it covers are the same.
    pub(super) fn give_back(&mut self, held: Held) {
        self.tools = held.tools;
        self.query = query_of(&held.find);
        self.find = held.find;
        self.reshow();
        if let Some(hit) = held.hit { self.pager.set_current_hit(hit); }
        self.chosen = held.chosen.filter(|((a, b), print)| self.blocks.get(a.block.min(b.block)..=a.block.max(b.block)).is_some_and(|covered| fingerprint(covered) == *print)).map(|(c, _)| c);
        self.place = held.place;
    }
    /// The worker's layout of the long paragraph of block `id` came (its size is in the measure cache and its lines wait for the
    /// painter): the paragraph gets its height in place of the estimate, the text in the view staying where it is
    /// (`Pager::refine`). A layout asked for heights that went (another width, scale or font) is not taken. True when the
    /// paragraph was waiting for it.
    pub(super) fn laid(&mut self, id: u64, key: u64, height: i32) -> bool {
        if self.pending.get(&id) != Some(&key) { return false; }
        self.pending.remove(&id);
        let index = self.shown.partition_point(|&b| (b as u64) < id);
        if index < self.pager.len() && self.pager.item(index).id == id { self.pager.refine(index, height); }
        true
    }
    /// Everything that depends on the window: scale, width, the font, the position, the paragraphs of the view.
    pub(super) fn prepare(&mut self, state: &mut ViewState, cx: &Cx, cache: &MeasureCache, composer: i32, (zoom, pt, family): (f32, f64, &Option<Arc<str>>)) {
        let scale = state.scale120.max(1);
        if self.scale != scale {
            // Another scale: the estimate and the gap are other device px. The pager keeps its paragraphs, the search and its hit;
            // the paragraph at the top of the view stays at the top (the end stays the end).
            self.place = self.place_now();
            self.scale = scale;
            self.pager.set_metrics(px(ESTIMATE, scale), px(GAP, scale));
        }
        if self.zoom != zoom || self.pt != pt || self.family != *family {
            // A text of another size or font has other heights at the same width: the pager forgets them and keeps the first visible
            // paragraph.
            self.zoom = zoom; self.pt = pt; self.family.clone_from(family);
            self.texts += 1;
            self.pager.forget_heights();
            self.pending.clear();
        }
        let width = (state.work_width_px() - 2 * px(PAD, scale)).max(1);
        let size = self.size();
        // The heights are forgotten at another scale, size, family or width: a layout on its way is for the heights that went.
        if width != self.width || self.frame.scale != scale { self.pending.clear(); }
        if width != self.width { self.width = width; self.pager.set_width(width); }
        let note = if self.truncated { px(NOTE, scale) } else { 0 };
        let viewport = (state.body_h() - px(BAR + HEAD, scale) - note - composer).max(1);
        self.viewport = viewport;
        let place = std::mem::replace(&mut self.place, Place::Kept);
        put(&mut self.pager, &self.shown, place, viewport, scale);
        let m = TextMeasure::new(cx, cache);
        // The spec of each paragraph is made once while it stays in the window: the one of the frame before, or the one made to
        // measure it. Before, every layout cloned the text of each paragraph of the window (a pasted file of a megabyte
        // included) to make its spec again.
        let mut kept: HashMap<u64, (TextSpec, usize)> = if self.frame.texts == self.texts {
            std::mem::take(&mut self.frame.paras).into_iter().filter(|p| !p.preview).map(|p| (p.id, (p.spec, p.body_at))).collect()
        } else { HashMap::new() };
        let mut made: HashMap<u64, (TextSpec, usize)> = HashMap::new();
        let (blocks, mut asked, family) = (&self.blocks, 0u64, self.family.as_ref());
        let (pending, asks) = (&mut self.pending, &mut self.asks);
        let mut measure = |item: &Item, w: i32| {
            asked += 1;
            let spec = spec_of(&blocks[item.id as usize], size, family);
            // A long paragraph not measured yet is laid out on the worker: until its layout comes it has the estimate.
            let long = cx.can_measure() && blocks[item.id as usize].text.len() >= LONG;
            let key = long.then(|| text::text_key(&spec.0, Some(w), scale));
            let h = match key.map(|key| (key, cache.size_of(key))) {
                Some((key, None)) => {
                    if pending.insert(item.id, key) != Some(key) { asks.push(Ask { id: item.id, key, spec: spec.0.clone(), width: w, scale }); }
                    estimate(&spec.0, w, cx)
                }
                Some((_, Some(laid))) => laid.h,
                None => { pending.remove(&item.id); m.text(&spec.0, Some(w), scale).h }
            };
            made.insert(item.id, spec);
            h
        };
        let mut window = self.pager.window(viewport, px(MARGIN, scale), &mut measure);
        // A paragraph put at its place by estimated heights is put there again once the paragraphs around it are measured.
        if matches!(place, Place::At { .. }) {
            put(&mut self.pager, &self.shown, place, viewport, scale);
            window = self.pager.window(viewport, px(MARGIN, scale), &mut measure);
        }
        self.measured += asked;
        self.specs_made += asked;
        state.tree.scroll.insert(READER_SCROLL, Offset { x: 0, y: i32::try_from(window.offset).unwrap_or(i32::MAX) });
        let current = self.pager.current_hit();
        let chosen = self.ordered();
        let paras = window.items.iter().map(|p| {
            let item = self.pager.item(p.index);
            let block = item.id as usize;
            let (spec, body_at) = kept.remove(&item.id).or_else(|| made.remove(&item.id)).unwrap_or_else(|| {
                self.specs_made += 1;
                spec_of(&self.blocks[block], size, self.family.as_ref())
            });
            // A long paragraph whose layout is on its way shows the start of its text; its boxes come with the layout (each
            // would lay the whole text out here).
            if self.pending.get(&item.id).is_some_and(|key| cache.size_of(*key).is_none()) {
                return Para { id: item.id, spec: preview_of(&spec), body_at, height: p.height, boxes: Vec::new(), chosen: Vec::new(), preview: true };
            }
            let hits = self.pager.hits_in(p.index);
            let first = self.pager.hits().partition_point(|h| h.item < p.index);
            let mut boxes = if hits.is_empty() { Vec::new() } else { hit_boxes(&spec, body_at, (width, scale), cx, hits, (first, current)) };
            // The paragraph the chat's click went to: its whole text, as the current hit is.
            if self.marked == Some(item.id) {
                let len = spec.spans.iter().map(|s| s.text.len()).sum::<usize>();
                boxes.extend(range_boxes(&spec, (width, scale), cx, &[(body_at.min(len), len)]).into_iter().map(|(_, x, y, w, h)| (x, y, w, h, true)));
            }
            // The part of this paragraph the selection covers: only a paragraph it touches gets boxes (and is drawn again).
            let range = chosen.filter(|(a, b)| (a.block..=b.block).contains(&block)).map(|(a, b)| {
                let len = spec.spans.iter().map(|s| s.text.len()).sum::<usize>();
                (if a.block == block { a.at.min(len) } else { 0 }, if b.block == block { b.at.min(len) } else { len })
            }).filter(|(from, to)| to > from);
            let chosen = range.map(|r| range_boxes(&spec, (width, scale), cx, &[r]).into_iter().map(|(_, x, y, w, h)| (x, y, w, h)).collect()).unwrap_or_default();
            Para { id: item.id, spec, body_at, height: p.height, boxes, chosen, preview: false }
        }).collect();
        self.frame = Frame { scale, first_y: window.items.first().map_or(0, |p| p.y), total: window.total, texts: self.texts, paras };
    }
}

impl Host {
    /// The work area for the open reader; `None` when none is open. `held`: the reader's part that has the keyboard, when the
    /// reader holds it (`Holder::Reader`, `keyboard.rs`); without it neither its find field nor its composer is drawn with it.
    pub fn node(&self, state: &ViewState, head: Option<&Head>, held: Option<Focus>) -> Option<Node> {
        let reader = self.open.as_ref()?;
        let focus = held.unwrap_or(Focus::Text);
        let (find, counter, tools, note) = match &reader.body {
            Body::Ready(r) => (Some(&r.find), (!r.query.is_empty()).then(|| r.counter()), r.tools, r.truncated.then(|| trf("Showing the first {0} blocks of {1} lines", &[&spaced(LIMIT), &r.total_lines]))),
            _ => (None, None, false, None),
        };
        let ready = match &reader.body { Body::Ready(r) => Some(&**r), _ => None };
        let controls = Controls { find, counter, tools, searching: focus == Focus::Search, previous: ready.is_some_and(|r| r.previous.is_some()), resumable: head.is_some_and(|h| h.resumable), ready: ready.is_some(), buttons: head.map_or_else(Vec::new, |h| h.buttons.clone()),
            narrow: state.work_width_px() < rustam_tree::logical_px(NARROW_BAR, state.scale120) };
        let mut work = panel(Key::from_text("reader"), None, vec![]);
        if let Some(head) = head { work.children.push(header(head, ready)); }
        // The old hub's `Clip` around a row of buttons (`clip.rs`, as the columns' heads here): the bar asks the page for
        // no width and is cut at its edge. Without it the page was as wide as the buttons (about 500 px) in a narrower
        // work area, while the pager measured the paragraphs at the work area's width: the lines ran past the edge and
        // the paragraphs, as tall as at the narrow width, left an empty hole under the text.
        let mut clipped = Node::new(Key::from_text("reader-bar-clip"), Kind::Clip);
        clipped.size.w = fill(); clipped.size.h = fixed(BAR);
        clipped.children.push(bar(&controls));
        work.children.push(clipped);
        work.style.fill.as_mut()?.normal = rustam_style::Role::WorkGround.color();
        if let Some(note) = note {
            let mut line = text_node(Key::from_text("reader-note"), note, rustam_style::Role::TextMuted.color(), 11.0, true);
            line.size.h = fixed(NOTE); line.style.padding = Edges { left: PAD, top: 4.0, right: PAD, bottom: 0.0 };
            work.children.push(line);
        }
        match &reader.body {
            Body::Loading => work.children.push(message(&tr("Loading…"))),
            Body::Failed(error) => work.children.push(message(&trf("Could not read transcript: {0}", &[&error]))),
            Body::Ready(ready) => work.children.push(scroll(&ready.frame, state)),
        }
        if !matches!(reader.body, Body::Ready(_)) {
            // The composer stays at the bottom: the room between is a node of its own.
            let mut room = Node::new(Key::from_text("reader-room"), Kind::Col);
            room.size.w = fill(); room.size.h = fill();
            work.children.push(room);
        }
        work.children.push(composer(&reader.compose, focus == Focus::Compose, state.launching, head.is_some_and(|h| h.running)));
        Some(work)
    }
}
fn spaced(n: usize) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) { out.push(' '); }
        out.push(c);
    }
    out
}
fn message(line: &str) -> Node {
    let mut n = text_node(Key::from_text("reader-message"), line, rustam_style::Role::TextMuted.color(), 13.0, true);
    n.style.padding = Edges { left: PAD, top: 16.0, right: PAD, bottom: 0.0 };
    n
}
/// What the bar shows: the search, and which buttons work now.
/// `narrow`: the work area is narrower than `NARROW_BAR`.
/// `buttons`: «Reports» of the session that ran the conversation, after the flow of buttons that give way.
struct Controls<'a> { find: Option<&'a Editor>, counter: Option<String>, tools: bool, searching: bool, previous: bool, resumable: bool, ready: bool, narrow: bool, buttons: Vec<Node> }
/// The title of the conversation and the line under it: where it ran, the day it ended, how many messages the owner and Claude wrote.
fn header(head: &Head, ready: Option<&Ready>) -> Node {
    let mut n = Node::new(Key::from_text("reader-head"), Kind::Col);
    n.size.w = fill(); n.size.h = fixed(HEAD);
    n.style.padding = Edges { left: PAD, top: 8.0, right: PAD, bottom: 0.0 };
    // A conversation shown by a name keeps Claude Code's title in sight: it leads the line under the name.
    let mut parts: Vec<String> = head.claude_title.iter().cloned().chain([head.cwd.clone()]).collect();
    if let Some(r) = ready {
        if let Some(time) = r.blocks.iter().rev().find_map(|b| b.time) { parts.push(time.with_timezone(&Local).format("%Y-%m-%d").to_string()); }
        parts.push(trf("{0} messages", &[&r.blocks.iter().filter(|b| matches!(b.role, Role::User | Role::Assistant)).count()]));
    }
    n.children.push(text_node(Key::from_text("reader-title"), head.title.clone(), rustam_style::Role::Text.color(), 15.0, true));
    n.children.push(text_node(Key::from_text("reader-subtitle"), subtitle(&parts), rustam_style::Role::TextMuted.color(), 11.0, true));
    n
}
/// The line under the title: the parts that have something in them, joined; a part without text (a project without a folder) leaves no stray separator.
fn subtitle(parts: &[String]) -> String { parts.iter().map(|p| p.trim()).filter(|p| !p.is_empty()).collect::<Vec<_>>().join(" · ") }
/// A button of the bar: a label on a filled box; dimmed when it has nothing to do now.
fn button(key: Key, label: &'static str, width: f32, selected: bool, works: bool) -> Node {
    let button = Node::new(key, Kind::Row);
    // At least `width`, wider when the label is (another language): the label is never cut.
    let mut button = super::super::widgets::fit_label(button, width); button.size.h = fixed(32.0);
    button.flex.align = Align::Center;
    button.style.radius = 6.0;
    button.style.fill = Some(Fills { normal: rustam_style::Role::Choice.color(), hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: Some(rustam_style::Role::Selected.color()) });
    button.behave = Behave { hover: true, click: true, selected, cursor: Cursor::Arrow, ..Behave::default() };
    button.children.push(text_node(key.child_text("label"), tr(label), rustam_style::Role::Text.color(), 12.0, false));
    if works { button } else { dimmed(button) }
}
/// The width of the search's counter ("1082 of 1090" at 12 px, and its room while there is no query).
const COUNT_W: f32 = 100.0;
/// A work area narrower than this (logical px) shows no search field and no counter in the reader's bar: Resume and the
/// session actions (⋯) keep the room (the search field has a least width, so a clip cannot give it up before ⋯).
const NARROW_BAR: f32 = 300.0;
/// What the reader's bar needs so that no button that stays in it goes past the work area's edge, as one row of its own
/// content width: the bar as a narrow work area shows it (Resume, `buttons` — «Reports» of the session that ran the
/// conversation — and ⋯), the flow of buttons that give way empty. The window lays it out to keep the work area at least
/// this wide beside the right panel and the columns (`ViewState::bar_least`), as the terminal's bar (`bar::least_row`).
pub(in crate::ui) fn least_row(buttons: Vec<Node>) -> Node {
    let mut n = bar(&Controls { find: None, counter: None, tools: false, searching: false, previous: false, resumable: true, ready: true, narrow: true, buttons });
    n.key = Key::from_text("reader-bar-least");
    n.size.w = rustam_tree::AxisRule::new(rustam_tree::SizeRule::Content);
    for child in &mut n.children { if child.key == Key::from_text("reader-bar-lead-clip") { child.children.clear(); } }
    n
}
fn bar(c: &Controls) -> Node {
    let mut n = Node::new(Key::from_text("reader-bar"), Kind::Row);
    n.size.w = fill(); n.size.h = fixed(BAR);
    n.flex = Flex { gap: 8.0, align: Align::Center, ..Flex::default() };
    n.style.padding = Edges { left: PAD, top: 6.0, right: PAD, bottom: 6.0 };
    let (counter, searching) = (c.counter.clone(), c.searching);
    n.children.push(button(resume_key(), tr_key("Resume"), 72.0, false, c.resumable));
    // The old hub's refresh, previous and top are the theme's icons alone with these tooltips (`transcript_page.rs:34-39`).
    let icon = |button: Node, name: &str, tip: &'static str| {
        let mut n = super::theme_icons::with_symbol(button, name);
        n.size.w = fixed(32.0); n.style.padding.left = 0.0; n.behave.tooltip = Some(tr(tip).into_owned());
        n
    };
    // The labels are the glyphs that stand in where no theme has the icon.
    n.children.push(icon(button(refresh_key(), "↻", 32.0, false, true), "view-refresh-symbolic", tr_key("Read the conversation from disk again")));
    if c.previous { n.children.push(icon(button(previous_key(), "←", 32.0, false, true), "go-previous-symbolic", tr_key("Previous transcript"))); }
    n.children.push(button(Key::from_text(READER_TOOLS), tr_key("Tool output"), 112.0, c.tools, true));
    n.children.push(icon(button(top_key(), "⤒", 32.0, false, c.ready), "go-top-symbolic", tr_key("Scroll to the beginning")));
    // The buttons between Resume and the search are a flow one line high in a clip (as the terminal bar's icons, `bar.rs`):
    // in a narrow page they give way from the last (the beginning, Tool output, previous, refresh), and Resume, the search,
    // its counter and the session actions stay in the bar while they fit.
    let mut lead = Node::new(Key::from_text("reader-bar-lead"), Kind::Row);
    lead.flex = Flex { gap: 8.0, align: Align::Start, wrap: Some(rustam_tree::Wrap { cell_w: 0.0, columns: 0, own_widths: true, whole: true }), ..Flex::default() };
    lead.children = n.children.split_off(1);
    let mut lead_clip = Node::new(Key::from_text("reader-bar-lead-clip"), Kind::Clip);
    lead_clip.size.h = fixed(32.0);
    lead_clip.children.push(lead);
    n.children.push(lead_clip);
    n.children.extend(c.buttons.iter().cloned());
    // The old hub's session actions are a menu button with the theme's `view-more-symbolic` alone (`transcript_page.rs:41`).
    let actions = icon(button(actions_key(), "⋯", 32.0, false, true), "view-more-symbolic", tr_key("Session actions"));
    // A narrow page keeps ⋯ instead of the search; while the search has the keyboard (Ctrl+F) the field takes the whole
    // bar (Resume, the buttons and ⋯ give way: beside them it would be too narrow to show a letter), so the keys are typed
    // where they show. Esc gives the bar back as it was.
    if c.narrow && !searching {
        n.children.push(actions);
        return n;
    }
    if c.narrow { n.children.clear(); }
    let mut field = Node::new(find_key(), Kind::Row);
    field.size.w = fill(); field.size.h = fixed(32.0);
    field.flex.align = Align::Center;
    field.style.radius = 5.0; field.style.padding.left = FIND_PAD;
    // The room on the right as on the left (a GTK entry's): the caret at the end of a text scrolled to it stands inside the frame.
    field.style.padding.right = FIND_PAD;
    field.style.fill = Some(Fills { normal: rustam_style::Role::Field.color(), hover: None, pressed: None, disabled: None, selected: None });
    if searching { field.style.stroke = Some(Stroke { color: rustam_style::Role::Accent.color(), width: 2.0 }); }
    // The old hub's field is a GTK search entry: the theme's magnifier before the text (`transcript_page.rs:40`).
    field.flex.gap = 6.0;
    field.children.push(super::super::theme_icons::symbol(find_key().child_text("icon"), "system-search-symbolic", "⌕", rustam_style::Role::TextMuted.color()));
    // The field's text with its caret (drawn while it has the keyboard) and its selection, as the composer's; the hint while it is empty.
    match c.find.filter(|e| searching || !e.is_empty() || e.preedit().is_some()) {
        Some(editor) => {
            let (spans, caret) = edit_spans_with(editor, FIND_SIZE, if searching { rustam_style::Role::Accent.color() } else { CLEAR });
            // Shortened with "…" without the keyboard, scrolled to the caret with it (`Caret::scroll`), as the window's other
            // fields: a long text never makes the field (and the page with it) wider than the room it has.
            let mut line = Node::new(find_text_key(), Kind::Leaf(Leaf::Text(TextSpec { spans, wrap: false, ellipsis: true, selectable: false, caret: Some(caret) })));
            line.size.w = fill();
            field.children.push(line);
        }
        // The old hub's hint (`transcript_page.rs`: `set_placeholder_text(Some("Find"))`).
        None => field.children.push(text_node(find_text_key(), tr("Find"), rustam_style::Role::TextMuted.color(), FIND_SIZE, true)),
    }
    // A GTK search entry's clear icon (`edit-clear-symbolic`) at its right end while it holds text; a click empties it.
    // It sits inside the field, whose width does not change: only the text's room narrows, as in the entry.
    if c.find.is_some_and(|e| !e.is_empty()) {
        let mut clear = super::super::theme_icons::symbol(find_clear_key(), "edit-clear-symbolic", "✕", rustam_style::Role::TextMuted.color());
        clear.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tooltip: Some(tr("Clear").into_owned()), ..Behave::default() };
        field.children.push(clear);
    }
    n.children.push(field);
    if c.narrow { return n; }
    // The counter's room is kept while there is no query: the first typed letter does not narrow the field under the
    // caret. Wide enough for "1082 of 1090" (a long conversation's counts).
    let mut count = match counter {
        Some(counter) => text_node(Key::from_text("reader-count"), counter, rustam_style::Role::TextMuted.color(), 12.0, false),
        None => Node::new(Key::from_text("reader-count-room"), Kind::Row),
    };
    count.size.w = fixed(COUNT_W);
    // In a clip: a narrow page gives up the counter's room (after the buttons before the search) before the session actions.
    let mut count_clip = Node::new(Key::from_text("reader-count-clip"), Kind::Clip);
    count_clip.children.push(count);
    n.children.push(count_clip);
    n.children.push(actions);
    n
}
/// The scrolling text: the room before, the paragraphs of the window (each with its boxes under the text), the room after.
fn scroll(frame: &Frame, state: &ViewState) -> Node {
    let scale = frame.scale.max(1);
    let spacer = |name: &str, device: i64| { let mut s = Node::new(Key::from_text(name), Kind::Col); s.size.h = fixed(logical(i32::try_from(device).unwrap_or(i32::MAX), scale)); s };
    let gap = px(GAP, scale);
    let mut content = Node::new(Key::from_text("reader-content"), Kind::Col);
    content.size.w = fill();
    content.style.padding = Edges { left: PAD, top: 0.0, right: PAD, bottom: 0.0 };
    if frame.first_y > 0 { content.children.push(spacer("reader-before", frame.first_y)); }
    let mut end = frame.first_y;
    for para in &frame.paras { content.children.push(paragraph(para, gap, scale)); end += i64::from(para.height + gap); }
    if end < frame.total { content.children.push(spacer("reader-after", frame.total - end)); }
    let _ = state;
    let mut scroll = Node::new(READER_SCROLL, Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
    scroll.size.w = fill(); scroll.size.h = fill();
    scroll.children.push(content);
    scroll
}
fn paragraph(para: &Para, gap: i32, scale: u32) -> Node {
    let key = para_key(para.id);
    let mut n = Node::new(key, Kind::Stack);
    n.size.w = fill(); n.size.h = fixed(logical(para.height + gap, scale));
    n.style.padding.bottom = logical(gap, scale);
    // the old hub's read-only text view: the text bar over the text
    n.behave.cursor = Cursor::Text;
    // The selection under the text, a box a line, in a layer of its own under the hits.
    if !para.chosen.is_empty() {
        let mut layer = Node::new(key.child_text("chosen"), Kind::Stack);
        layer.size.w = fill(); layer.size.h = fill();
        for (i, &(x, y, w, h)) in para.chosen.iter().enumerate() {
            let mut place = Node::new(key.child_text("chosen-at").child_number(i as u64), Kind::Col);
            place.size.w = fill(); place.size.h = fill();
            place.flex.align = Align::Start;
            place.style.padding = Edges { left: logical(x, scale), top: logical(y, scale), right: 0.0, bottom: 0.0 };
            let mut mark = Node::new(key.child_text("chosen-box").child_number(i as u64), Kind::Col);
            mark.size.w = fixed(logical(w, scale)); mark.size.h = fixed(logical(h, scale));
            mark.style.fill = Some(Fills { normal: rustam_style::Role::ReaderSelection.color(), hover: None, pressed: None, disabled: None, selected: None });
            place.children.push(mark);
            layer.children.push(place);
        }
        n.children.push(layer);
    }
    for (i, &(x, y, w, h, current)) in para.boxes.iter().enumerate() {
        let mut layer = Node::new(key.child_text("hit").child_number(i as u64), Kind::Col);
        layer.size.w = fill(); layer.size.h = fill();
        // Without this the column stretches its child across: the mark covered the row up to its right end (seen live 18.11).
        layer.flex.align = Align::Start;
        layer.style.padding = Edges { left: logical(x, scale), top: logical(y, scale), right: 0.0, bottom: 0.0 };
        let mut mark = Node::new(key.child_text("mark").child_number(i as u64), Kind::Col);
        mark.size.w = fixed(logical(w, scale)); mark.size.h = fixed(logical(h, scale));
        mark.style.radius = 2.0;
        mark.style.fill = Some(Fills { normal: if current { rustam_style::Role::FindCurrent.color() } else { rustam_style::Role::FindOther.color() }, hover: None, pressed: None, disabled: None, selected: None });
        layer.children.push(mark);
        n.children.push(layer);
    }
    let mut body = Node::new(key.child_text("text"), Kind::Leaf(Leaf::Text(para.spec.clone())));
    body.size.w = fill(); body.size.h = fill();
    n.children.push(body);
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::testing::*;
    use crate::app::Canvas;

    #[test]
    fn the_line_under_the_title_joins_only_the_parts_that_have_text() {
        let parts = |p: &[&str]| subtitle(&p.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>());
        assert_eq!(parts(&["", "2026-11-23", "200 messages"]), "2026-11-23 · 200 messages");
        assert_eq!(parts(&["/tmp/p", "200 messages"]), "/tmp/p · 200 messages");
        assert_eq!(parts(&["  "]), "");
    }
    /// A conversation shown by a name has Claude Code's title as the first part of the line under the name; one without
    /// a name has the line as before.
    #[test]
    fn the_head_of_a_named_conversation_keeps_its_title_on_the_second_line() {
        let line = |claude_title: Option<&str>| {
            let head = Head { title: "p1-2".into(), claude_title: claude_title.map(str::to_owned), cwd: "/tmp/p".into(), resumable: true, running: false, buttons: Vec::new() };
            let n = header(&head, None);
            let texts: Vec<String> = n.children.iter().filter_map(|c| match &c.kind { Kind::Leaf(Leaf::Text(spec)) => Some(spec.spans.iter().map(|s| s.text.as_str()).collect()), _ => None }).collect();
            texts
        };
        assert_eq!(line(Some("Fix clipboard paste")), ["p1-2", "Fix clipboard paste · /tmp/p"]);
        assert_eq!(line(None), ["p1-2", "/tmp/p"]);
    }
    #[test]
    fn the_tree_holds_the_window_of_a_thousand_blocks_at_the_end() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let n = laid_count(&ui);
        assert!((3..=120).contains(&n), "{n} paragraphs in the tree");
        assert!(laid(&ui, 999) || laid(&ui, 998) || laid(&ui, 997), "the end of the conversation");
        assert!(!laid(&ui, 0) && !laid(&ui, 1), "not the beginning");
        let paragraph = ui.laid.get(Key::from_text("para").child_number(*ui.reader.paragraphs().last().unwrap())).unwrap().rect;
        let text = ui.laid.get(Key::from_text("para").child_number(*ui.reader.paragraphs().last().unwrap()).child_text("text")).unwrap().rect;
        assert_eq!(text.w, ui.reader.ready().unwrap().width, "the width the pager measured is the width the text gets");
        assert!(paragraph.w >= text.w);
    }
    /// A narrow work area (the critic's 26.11: about 200 px): the reader is as wide as the work area, so its text wraps in
    /// the width the pager measured its heights at (laid wider, the lines ran past the edge and the paragraphs, as tall as
    /// at the narrow width, left an empty hole under the text). The bar of buttons is cut at the edge instead of widening
    /// the page.
    #[test]
    fn in_a_narrow_work_area_the_text_wraps_in_the_width_it_was_measured_at() {
        use crate::ui::Side;
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        ui.run_script(ScriptAction::DragDivider(Side::Projects, 800.0), &mut cx);
        ui.run_script(ScriptAction::DragDivider(Side::Sessions, 800.0), &mut cx);
        let work = ui.state.work_width_px();
        assert!(work <= 260, "a narrow work area: {work} px");
        let page = ui.laid.get(Key::from_text("reader")).unwrap().rect;
        assert_eq!(page.w, work, "the reader is as wide as the work area");
        assert!(page.right() <= ui.state.viewport.w);
        let last = *ui.reader.paragraphs().last().unwrap();
        let text = ui.laid.get(Key::from_text("para").child_number(last).child_text("text")).unwrap().rect;
        assert_eq!(text.w, ui.reader.ready().unwrap().width, "the width the pager measured is the width the text gets");
        assert!(text.right() <= page.right());
        for key in ["reader-title", "reader-subtitle"] {
            let r = ui.laid.get(Key::from_text(key)).unwrap().rect;
            assert!(r.right() <= page.right(), "{key} ends inside the page, shortened with \"…\": {r:?} in {page:?}");
        }
        // Below `NARROW_BAR` the search field and its counter are not in the bar, so Resume and the session actions (⋯)
        // stay whole inside the page (at 400 px the search stays, the test below).
        let shown = |ui: &Ui, key: Key| ui.laid.get(key).is_some_and(|item| !item.culled);
        assert!(shown(&ui, resume_key()), "Resume stays");
        assert!(ui.laid.get(find_key()).is_none() && ui.laid.get(Key::from_text("reader-count-clip")).is_none(), "no search field and no counter");
        let actions = ui.laid.get(actions_key()).filter(|item| !item.culled).expect("the session actions stay").rect;
        assert!(actions.right() <= page.right(), "⋯ inside the page: {actions:?} in {page:?}");
    }
    /// RU-112 (5): Ctrl+F in a narrow page brings the hidden search field in place of ⋯ with the keyboard in it, the typed
    /// text shows in it; Esc gives the place back to ⋯.
    #[test]
    fn ctrl_f_in_a_narrow_page_shows_the_field_in_place_of_the_actions_and_esc_takes_it_back() {
        use crate::ui::Side;
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        ui.run_script(ScriptAction::DragDivider(Side::Projects, 800.0), &mut cx);
        ui.run_script(ScriptAction::DragDivider(Side::Sessions, 800.0), &mut cx);
        assert!(ui.state.work_width_px() <= 260, "a narrow page");
        let page = ui.laid.get(Key::from_text("reader")).unwrap().rect;
        assert!(ui.laid.get(find_key()).is_none() && ui.laid.get(actions_key()).is_some(), "narrow: ⋯, no field");
        chord(&mut ui, &mut cx, 'f', false);
        assert_eq!(ui.reader_holds(), Focus::Search);
        type_in(&mut ui, &mut cx, "ab");
        let field = ui.laid.get(find_key()).filter(|item| !item.culled).expect("the field shows while it has the keyboard").rect;
        assert!(field.right() <= page.right() && field.w >= 120, "the field takes the bar, inside the page: {field:?} in {page:?}");
        assert!(ui.laid.get(actions_key()).is_none() && ui.laid.get(resume_key()).is_none(), "in place of ⋯ and Resume");
        let typed = ui.laid.get(find_text_key()).expect("the field's text");
        assert!(typed.rect.w > 0, "the typed text is in the shown field: {:?} in {field:?}", typed.rect);
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!(ui.reader_holds(), Focus::Text);
        assert!(ui.laid.get(find_key()).is_none() && ui.laid.get(actions_key()).is_some(), "Esc: ⋯ again, as before Ctrl+F");
    }
    /// A page of 400 px keeps the first buttons and the session actions.
    #[test]
    fn a_middle_page_keeps_the_first_buttons_and_the_session_actions() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let narrower = u32::try_from(ui.state.work_width_px() - 400).unwrap();
        ui.resize(Size { w: 1405 - narrower, h: 942 }, 120, &mut cx);
        let page = ui.laid.get(Key::from_text("reader")).unwrap().rect;
        assert!((380..=420).contains(&page.w), "{page:?}");
        let shown = |key: Key| ui.laid.get(key).is_some_and(|item| !item.culled);
        assert!(shown(resume_key()) && shown(actions_key()));
        let actions = ui.laid.get(actions_key()).unwrap().rect;
        assert!(actions.right() <= page.right());
    }
    #[test]
    fn the_wheel_changes_the_visible_paragraphs() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let before = ui.reader.paragraphs();
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        ui.event(InputEvent::Wheel { x: f64::from(scroll.x + 60), y: f64::from(scroll.y + 60), horizontal_steps: 0.0, vertical_steps: -400.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
        let after = ui.reader.paragraphs();
        assert_ne!(before, after);
        assert!(after.iter().all(|a| !before.contains(a)) || after.first() < before.first(), "{before:?} -> {after:?}");
        ui.run_script(ScriptAction::ReaderScroll(3000), &mut cx);
        assert_ne!(ui.reader.paragraphs(), after);
    }
    #[test]
    fn a_finger_scrolls_the_reader() {
        use crate::wl::input::TouchPhase;
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let before = ui.reader.paragraphs();
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        let (x, y) = (f64::from(scroll.x + 60), f64::from(scroll.y + 200));
        let now = std::time::Instant::now();
        // the finger goes down: the text follows it, so the older paragraphs come into view
        let sample = |phase, y, time_ms| crate::ui::touch::Sample { id: 0, phase, x, y, time_ms };
        ui.finger_event(sample(TouchPhase::Down, y, 0), now, &mut cx);
        for k in 1..=40u32 { ui.finger_event(sample(TouchPhase::Move, y + 20.0 * f64::from(k), 10 * k), now, &mut cx); }
        ui.finger_event(sample(TouchPhase::Up, y + 800.0, 2000), now, &mut cx);
        let after = ui.reader.paragraphs();
        assert_ne!(before, after);
        assert!(after.first() < before.first(), "{before:?} -> {after:?}");
    }
    #[test]
    fn the_tool_output_switch_takes_blocks_out_and_brings_them_back() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let shown = |ui: &Ui| ui.reader.ready().unwrap().pager.len();
        assert_eq!(shown(&ui), 667, "off at the opening: the tool outputs are not paragraphs");
        assert!(ui.reader.paragraphs().iter().all(|id| id % 3 != 2));
        let button = ui.laid.get(Key::from_text(READER_TOOLS)).unwrap().rect;
        let (x, y) = (f64::from(button.x + 10), f64::from(button.y + 10));
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut cx);
        assert_eq!(shown(&ui), 1000);
        assert!(ui.reader.paragraphs().iter().any(|id| id % 3 == 2), "tool outputs are in the tree");
        ui.run_script(ScriptAction::ReaderTools, &mut cx);
        assert_eq!(shown(&ui), 667);
        assert!(ui.reader.paragraphs().iter().all(|id| id % 3 != 2));
    }
    #[test]
    fn search_counts_marks_the_hit_and_next_scrolls_to_one_off_screen() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        ui.run_script(ScriptAction::ReaderSearch("NEEDLE".into()), &mut cx);
        assert!(matches!(ui.reader.counter().as_deref(), Some("1 of 2" | "2 of 2")), "the counter in English: {:?}", ui.reader.counter());
        let first = ui.reader.current_block().unwrap();
        assert!(first == 10 || first == 990);
        assert!(laid(&ui, first), "the current hit is in the tree");
        let marks = (0..4).filter(|i| ui.laid.get(Key::from_text("para").child_number(first).child_text("mark").child_number(*i)).is_some()).count();
        assert_eq!(marks, 1, "one box under the text of the hit");
        ui.run_script(ScriptAction::ReaderStep(1), &mut cx);
        let second = ui.reader.current_block().unwrap();
        assert_ne!(first, second);
        assert!(laid(&ui, second) && !laid(&ui, first), "next scrolled to the hit that was off screen");
        ui.run_script(ScriptAction::ReaderStep(-1), &mut cx);
        assert_eq!(ui.reader.current_block(), Some(first));
    }
    #[test]
    fn typed_keys_make_the_query_and_escape_clears_it_without_quitting() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let field = |ui: &Ui| ui.laid.get(find_key()).expect("the field").rect;
        let empty = field(&ui);
        for ev in "needle".chars().flat_map(key_events) { ui.event(ev, &mut cx); }
        assert_eq!(ui.reader.query(), Some("needle"));
        assert!(ui.reader.counter().unwrap().ends_with("of 2"));
        assert!(ui.laid.get(Key::from_text("reader-count")).is_some());
        assert_eq!(field(&ui), empty, "the counter's coming does not narrow the field");
        press(&mut ui, &mut cx, 0xff0d, false);
        press(&mut ui, &mut cx, 0xff0d, true);
        press(&mut ui, &mut cx, 0xff08, false);
        assert_eq!(ui.reader.query(), Some("needl"));
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!(ui.reader.query(), Some(""));
        assert!(ui.laid.get(Key::from_text("reader-count")).is_none());
        assert!(!cx.take_quit(), "Esc cleared the search and did not quit the window");
        press(&mut ui, &mut cx, 0xff1b, false);
        assert!(!cx.take_quit(), "Esc with an empty search does nothing: the hub closes by Ctrl+Q");
    }
    #[test]
    fn a_cut_conversation_says_so() {
        let (mut ui, mut cx) = rig();
        let mut t = transcript();
        t.truncated = true; t.total_lines = 25_000;
        open(&mut ui, &mut cx, t);
        assert!(ui.laid.get(Key::from_text("reader-note")).is_some());
        assert!(has_text(&ui.root, "Showing the first 20 000 blocks of 25000 lines"));
        assert_eq!(spaced(20_000), "20 000");
    }
    #[test]
    fn the_script_names_the_reader_actions_and_the_sample_has_a_conversation() {
        let list = crate::ui::parse_script("reader-search two words;reader-next;reader-prev;reader-tools;reader-scroll -40").unwrap();
        assert!(matches!(&list[0], ScriptAction::ReaderSearch(t) if t == "two words"));
        assert!(matches!(list[1], ScriptAction::ReaderStep(1)) && matches!(list[2], ScriptAction::ReaderStep(-1)) && matches!(list[3], ScriptAction::ReaderTools) && matches!(list[4], ScriptAction::ReaderScroll(-40)));
        assert!(crate::ui::parse_script("reader-scroll x").is_err());
        let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.run_script(ScriptAction::SelectSession(12), &mut cx);
        assert!(ui.reader.is_ready(), "the sample conversation is made in memory");
        let blocks = &ui.reader.ready().unwrap().blocks;
        assert_eq!(blocks.len(), 309);
        // Its end is Claude Code's records of a paste, `/compact` with its coloured note, `/rename`, a shell line and `/exit`,
        // read by the reader's rule: no tags, no colour codes, no caveat.
        let tail = blocks[300..].iter().map(|b| (b.role, b.text.as_str())).collect::<Vec<_>>();
        assert_eq!(tail, [(Role::User, "Read this log:\nsample log line one\nsample log line two"), (Role::User, "/compact"),
            (Role::Output, "Compacted (ctrl+o to see full summary)"), (Role::User, "/rename sample-renamed"), (Role::Output, "Session renamed to: sample-renamed"), (Role::User, "! echo sample"),
            (Role::Output, "sample"), (Role::User, "/exit"), (Role::Output, "See ya!")]);
    }
    #[test]
    fn the_header_the_resume_button_and_the_beginning_button() {
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), None);
        assert!(has_text(&ui.root, "s1") && has_text(&ui.root, "/tmp/p · 667 messages"), "the title and the line under it");
        assert!(ui.laid.get(resume_key()).is_some_and(|b| !b.behave.disabled), "a row with a conversation id can be resumed");
        ui.model.sessions[0].claude = None;
        ui.rebuild(&mut cx);
        assert!(ui.laid.get(resume_key()).is_some_and(|b| b.behave.disabled), "and one without cannot");
        assert_ne!(ui.reader.paragraphs().first(), Some(&0));
        let at = centre(&ui, top_key());
        click(&mut ui, &mut cx, at);
        assert_eq!(ui.reader.paragraphs().first(), Some(&0), "scrolled to the beginning");
    }
    #[test]
    fn the_bar_has_the_old_hubs_icons_where_it_had_them() {
        let (ui, _cx, _) = file_rig(&Rc::default(), None);
        let icon = |key: Key| find(&ui.root, key).and_then(|n| n.children.iter().find_map(|c| match &c.kind {
            Kind::Leaf(Leaf::Image(spec)) => match &spec.source { rustam_tree::ImageSource::Theme(t) => super::super::super::theme_icons::decode(t).map(|(name, _)| name.to_owned()), _ => None },
            _ => None,
        }));
        assert_eq!(icon(actions_key()).as_deref(), Some("view-more-symbolic"), "the session actions are the three dots");
        assert_eq!(ui.laid.get(actions_key()).and_then(|b| b.behave.tooltip.clone()).as_deref(), Some("Session actions"));
        assert_eq!(icon(find_key()).as_deref(), Some("system-search-symbolic"), "the field is a search entry with its magnifier");
        for (key, name) in [(refresh_key(), "view-refresh-symbolic"), (top_key(), "go-top-symbolic")] { assert_eq!(icon(key).as_deref(), Some(name)); }
    }
    #[test]
    fn the_script_names_the_new_reader_actions() {
        let list = crate::ui::parse_script("reader-previous;reader-refresh;reader-actions;reader-zoom in;reader-zoom out;reader-zoom reset").unwrap();
        assert!(matches!(list.as_slice(), [ScriptAction::ReaderPrevious, ScriptAction::ReaderRefresh, ScriptAction::ReaderActions, ScriptAction::ReaderZoom(1), ScriptAction::ReaderZoom(-1), ScriptAction::ReaderZoom(0)]));
        assert!(crate::ui::parse_script("reader-zoom big").is_err());
    }
    /// The sample conversation read again is the same file (a selection given back to it stays).
    #[test]
    fn the_sample_read_twice_is_the_same_text() {
        let a = sample_transcript();
        std::thread::sleep(std::time::Duration::from_millis(2));
        assert_eq!(fingerprint(&a.blocks), fingerprint(&sample_transcript().blocks));
    }
    /// A5a-11: another scale keeps the paragraph at the top of the view (at its place, in the new px) and the search's hit.
    #[test]
    fn a_new_scale_keeps_the_paragraph_at_the_top_and_the_hit() {
        let (mut ui, mut cx, _) = file_rig(&Rc::default(), None);
        ui.run_script(ScriptAction::ReaderSearch("needle".into()), &mut cx);
        wheel(&mut ui, &mut cx, -30.0);
        let (id, screen) = top(&ui);
        let counter = ui.reader.counter();
        assert!(id > 0 && !ready_of(&ui).pager.at_end(ready_of(&ui).viewport));
        ui.resize(Size { w: 1405, h: 942 }, 168, &mut cx);
        assert_eq!(ready_of(&ui).scale, 168);
        assert_eq!(top(&ui), (id, screen * 168 / 120), "the same paragraph at the top");
        assert_eq!(ui.reader.counter(), counter);
        assert!(!ready_of(&ui).pager.at_end(ready_of(&ui).viewport), "not sent to the end");
    }
    /// D2 of the live check, at the window's end of it: a zoom step (the pager forgets the heights) leaves the first visible paragraph
    /// at the top, in the middle of the conversation and with a search going, and the end at the end. The test window has no fonts
    /// (every paragraph is 13 high), so the place inside a tall paragraph is the pager's own tests: `rustam-pager`
    /// `a_place_deep_inside_a_tall_paragraph_survives_forgotten_heights`.
    #[test]
    fn a_zoom_step_keeps_the_first_visible_paragraph() {
        for search in [false, true] {
            let (mut ui, mut cx) = rig();
            open(&mut ui, &mut cx, transcript());
            if search { ui.run_script(ScriptAction::ReaderSearch("needle".into()), &mut cx); }
            ui.run_script(ScriptAction::ReaderScroll(-3000), &mut cx);
            let id = top(&ui).0;
            assert!(id > 100 && id < 990 && !ready_of(&ui).pager.at_end(ready_of(&ui).viewport), "in the middle: {id}");
            for step in [1, 1, 1, -1, -1, -1, -1, 1] {
                ui.run_script(ScriptAction::ReaderZoom(step), &mut cx);
                assert_eq!(top(&ui).0, id, "zoom step {step} (search {search}) kept the first visible paragraph");
            }
        }
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        ui.run_script(ScriptAction::ReaderZoom(1), &mut cx);
        assert!(ready_of(&ui).pager.at_end(ready_of(&ui).viewport), "the end stays the end");
    }
    #[test]
    fn the_font_size_of_the_config_reaches_the_paragraphs_and_the_tool_output_is_smaller() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let size_of = |ui: &Ui, id: u64| ready_of(ui).frame.paras.iter().find(|p| p.id == id).map(|p| p.spec.spans.iter().map(|s| s.size).collect::<Vec<_>>()).unwrap();
        let near = |sizes: Vec<f32>, want: f32| sizes.len() == 2 && sizes.iter().all(|s| (s - want).abs() < 1e-3);
        let last = *ui.reader.paragraphs().last().unwrap();
        assert!(near(size_of(&ui, last), 11.0 * 96.0 / 72.0), "the built-in `monospace 11` at 96 dpi: label and text {:?}", size_of(&ui, last));
        let before = ready_of(&ui).measured;
        ui.settings.look.pt = 14.0;
        ui.rebuild(&mut cx);
        let big = 14.0 * 96.0 / 72.0;
        assert!(near(size_of(&ui, last), big), "the config's size");
        assert!(ready_of(&ui).measured > before, "measured again at the new size");
        let laid = find(&ui.root, para_key(last).child_text("text")).map(|n| matches!(&n.kind, Kind::Leaf(Leaf::Text(s)) if (s.spans[1].size - big).abs() < 1e-3));
        assert_eq!(laid, Some(true), "the tree draws what was measured");
        ui.run_script(ScriptAction::ReaderTools, &mut cx);
        let tool = ui.reader.paragraphs().into_iter().find(|id| id % 3 == 2).unwrap();
        assert!(near(size_of(&ui, tool), big * 0.9), "Tool output: 0.9");
        ui.run_script(ScriptAction::ReaderZoom(1), &mut cx);
        let other = ui.reader.paragraphs().into_iter().find(|id| id % 3 != 2).unwrap();
        assert!(near(size_of(&ui, other), big * 1.2), "the zoom multiplies it");
    }
    /// The old hub's text view is monospace in the family of the config's `font` (its weight and style are not taken): the
    /// label and the text of every paragraph are in it, and another family measures the paragraphs again.
    #[test]
    fn the_conversation_is_in_the_family_of_the_config_font() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let last = *ui.reader.paragraphs().last().unwrap();
        let families = |ui: &Ui| ready_of(ui).frame.paras.iter().find(|p| p.id == last).map(|p| p.spec.spans.iter().map(|s| s.family.as_deref().map(str::to_string)).collect::<Vec<_>>()).unwrap();
        assert_eq!(families(&ui), vec![Some("monospace".to_string()); 2], "the built-in `monospace 11`");
        let before = ready_of(&ui).measured;
        ui.settings.look.family = "Consolas:bold".into();
        ui.rebuild(&mut cx);
        assert_eq!(families(&ui), vec![Some("Consolas".to_string()); 2], "`Consolas Bold 10`: the family alone");
        assert!(ready_of(&ui).measured > before, "measured again in the new family");
        let laid = find(&ui.root, para_key(last).child_text("text")).map(|n| matches!(&n.kind, Kind::Leaf(Leaf::Text(s)) if s.spans.iter().all(|s| s.family.as_deref() == Some("Consolas"))));
        assert_eq!(laid, Some(true), "the tree draws it in that family");
    }
    #[test]
    fn the_search_field_edits_like_a_field_and_ctrl_f_selects_its_text() {
        let (mut ui, mut cx, _, _dir) = compose_rig("find");
        chord(&mut ui, &mut cx, 'f', false);
        assert_eq!(ui.reader_holds(), Focus::Search);
        type_in(&mut ui, &mut cx, "needlex");
        press(&mut ui, &mut cx, 0xff08, false);
        assert_eq!(ui.reader.query(), Some("needle"));
        assert!(ui.reader.counter().unwrap().ends_with("of 2"));
        let find_of = |ui: &Ui| ready_of(ui).find.text();
        // The caret and a selection: Shift+Left twice selects "le", a typed letter replaces it.
        press(&mut ui, &mut cx, 0xff51, true);
        press(&mut ui, &mut cx, 0xff51, true);
        assert_eq!(ready_of(&ui).find.selected_text().as_deref(), Some("le"));
        type_in(&mut ui, &mut cx, "z");
        assert_eq!((find_of(&ui).as_str(), ui.reader.query()), ("needz", Some("needz")));
        assert!(ui.reader.counter().unwrap().ends_with("of 0"));
        let caret = |ui: &Ui| ready_of(ui).find.caret();
        press(&mut ui, &mut cx, 0xff50, false);
        assert_eq!(caret(&ui), rustam_edit::Pos::START, "Home");
        assert!(find(&ui.root, find_text_key()).is_some_and(|n| matches!(&n.kind, Kind::Leaf(Leaf::Text(s)) if s.caret.is_some_and(|c| c.span == 0 && c.at == 0 && c.color == rustam_style::Role::Accent.color()))), "the caret is drawn in the field, at its start");
        // Copy, cut, paste.
        chord(&mut ui, &mut cx, 'a', false);
        chord(&mut ui, &mut cx, 'c', false);
        assert_eq!(cx.take_copies(), vec![(Board::Clipboard, "needz".to_string())]);
        chord(&mut ui, &mut cx, 'x', false);
        assert_eq!((find_of(&ui).as_str(), cx.take_copies().len()), ("", 1));
        chord(&mut ui, &mut cx, 'v', false);
        assert_eq!(cx.take_pastes(), vec![Board::Clipboard]);
        ui.event(InputEvent::Pasted { board: Board::Clipboard, content: Pasted::Text("needle\nsecond line".into()) }, &mut cx);
        assert_eq!((find_of(&ui).as_str(), ui.reader.query()), ("needle", Some("needle")), "the first line of the board");
        assert_eq!(value(&ui), "", "nothing went to the composer");
        // Enter and Shift+Enter go round the hits.
        let first = ui.reader.current_block();
        press(&mut ui, &mut cx, 0xff0d, false);
        assert_ne!(ui.reader.current_block(), first);
        press(&mut ui, &mut cx, 0xff0d, true);
        assert_eq!(ui.reader.current_block(), first);
        // The input method types into the field and stands at it.
        ui.event(InputEvent::Preedit { text: "ね".into(), cursor: Some((3, 3)) }, &mut cx);
        assert!(matches!(cx.take_ime(), Some(Some(_))), "the input method is at the field");
        ui.event(InputEvent::Commit("ね".into()), &mut cx);
        assert_eq!(find_of(&ui), "needleね");
        // Ctrl+F again from the text selects the field's text; Esc empties it and gives the keyboard to the text.
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        click(&mut ui, &mut cx, (f64::from(scroll.x + 40), f64::from(scroll.y + 40)));
        assert_eq!(ui.reader_holds(), Focus::Text);
        chord(&mut ui, &mut cx, 'f', false);
        assert_eq!((ui.reader_holds(), ready_of(&ui).find.selected_text().as_deref()), (Focus::Search, Some("needleね")));
        press(&mut ui, &mut cx, 0xff1b, false);
        assert_eq!((ui.reader_holds(), find_of(&ui).as_str(), ui.reader.query()), (Focus::Text, "", Some("")));
        assert!(!cx.take_quit());
        assert_eq!(cx.take_ime(), Some(None), "let go");
    }
    /// The time of a wheel step on a real conversation: `RUSTAM_SCROLL_BENCH=<transcript.jsonl> cargo test --release
    /// scroll_bench -- --ignored --nocapture`. Each of 50 steps is the wheel's event (with the layout it makes) and the
    /// painting of what it marked; the median and the worst of each are printed.
    #[test]
    #[ignore = "a measure, run by hand on a big conversation"]
    fn scroll_bench() {
        let Some(path) = std::env::var_os("RUSTAM_SCROLL_BENCH") else { return };
        let Ok(fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { return };
        let t = transcript::read(Path::new(&path), LIMIT).unwrap();
        // One font engine for the measure and the paint, as the window has (`wl/window.rs`): a rig's `Cx` without one measures
        // every text empty, so the reader's heights were 0 and the painter made every layout itself.
        let fonts = Rc::new(RefCell::new(fonts));
        let (mut ui, _) = rig();
        // The reader's worker as the window has it: the long paragraphs are laid out there.
        let laid_rx = ui.reader.bench_worker();
        let mut cx = Cx::with_text(fonts.clone(), 120, Instant::now());
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        open(&mut ui, &mut cx, t);
        // The worker's layouts the reader waits for, as the loop gets them (none: false).
        let land = |ui: &mut Ui| -> bool {
            if ready_of(ui).pending.is_empty() { return false; }
            let at = Instant::now();
            while ui.reader.laid.borrow().is_empty() && at.elapsed() < std::time::Duration::from_secs(5) {
                match laid_rx.try_recv() { Ok(laid) => ui.reader.laid.borrow_mut().push_back(laid), Err(_) => std::thread::sleep(std::time::Duration::from_millis(1)) }
            }
            while let Ok(laid) = laid_rx.try_recv() { ui.reader.laid.borrow_mut().push_back(laid); }
            !ui.reader.laid.borrow().is_empty()
        };
        let bounds = Rect::new(0, 0, 1405, 942);
        let mut frame = vec![0u8; 1405 * 942 * 4];
        while land(&mut ui) { ui.reader_wake(&mut cx); }
        cx.take_shift();
        let marks = cx.take_marks(bounds);
        ui.draw(&mut Canvas::new(crate::app::Target { data: &mut frame, w: 1405, h: 942 }, &mut fonts.borrow_mut(), 120), &marks);
        let (mut events, mut paints, mut areas, mut specs, mut landings) = (Vec::new(), Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let steps = std::env::var("RUSTAM_SCROLL_STEPS").ok().and_then(|s| s.parse().ok()).unwrap_or(50);
        for _ in 0..steps {
            let measured = ready_of(&ui).measured;
            let old = ui.laid.clone();
            // The journal's lines (`RUSTAM_TIMING`) of each step come after its mark.
            crate::timing::mark(format_args!("scroll-bench step {}", events.len() + 1));
            let at = Instant::now();
            wheel(&mut ui, &mut cx, -1.0);
            events.push(at.elapsed().as_secs_f64() * 1000.0);
            let shift = cx.take_shift();
            // A step without a shift: what of the scroll and its ancestors changed (the shift needs them as they were).
            if shift.is_none() {
                let mut at = old.index.get(&READER_SCROLL).copied();
                while let Some(i) = at {
                    let a = &old.items[i];
                    let b = ui.laid.get(a.key);
                    if b.is_none_or(|b| b.rect != a.rect || b.inner != a.inner || b.clip != a.clip || b.paint_hash != a.paint_hash || b.round_clip.is_some()) {
                        eprintln!("scroll-bench step {}: no shift; {:?} {:?} was {:?} {:?} {:#x}, now {:?}", events.len(), a.key, a.kind_tag, a.rect, a.clip, a.paint_hash, b.map(|b| (b.rect, b.clip, b.paint_hash, b.round_clip.is_some())));
                    }
                    at = a.parent;
                }
                let (offset_was, offset) = (old.get(READER_SCROLL).map(|s| s.inner), ui.laid.get(READER_SCROLL).map(|s| s.inner));
                eprintln!("scroll-bench step {}: no shift; scroll inner {offset_was:?} -> {offset:?}, offset {}", events.len(), ready_of(&ui).pager.offset());
            }
            let marks = cx.take_marks(bounds);
            areas.push(marks.iter().map(|r| i64::from(r.x1 - r.x0) * i64::from(r.y1 - r.y0)).sum::<i64>());
            let at = Instant::now();
            // The window's move of the drawn pixels (`present::shift_rows`), then the marks.
            if let Some((r, dy)) = shift {
                let (stride, a, b) = (1405 * 4, r.x0 as usize * 4, r.x1 as usize * 4);
                let rows: Vec<i32> = if dy > 0 { (r.y0 + dy..r.y1).rev().collect() } else { (r.y0..r.y1 + dy).collect() };
                for y in rows { let (to, from) = (y as usize * stride, (y - dy) as usize * stride); frame.copy_within(from + a..from + b, to + a); }
            }
            let made = ui.painted.made();
            ui.painted.misses.clear(); ui.painted.lay_ns = 0;
            ui.draw(&mut Canvas::new(crate::app::Target { data: &mut frame, w: 1405, h: 942 }, &mut fonts.borrow_mut(), 120), &marks);
            paints.push(at.elapsed().as_secs_f64() * 1000.0);
            // What a step spends on the paragraphs' texts themselves: the spec of each paragraph of the window (its text cloned)
            // and its key (its text hashed), once each.
            let at = Instant::now();
            let r = ready_of(&ui);
            for p in &r.frame.paras { let (s, _) = spec_of(&r.blocks[p.id as usize], r.size(), r.family.as_ref()); std::hint::black_box(crate::ui::text::text_key(&s, Some(r.width), 120)); }
            specs.push(at.elapsed().as_secs_f64() * 1000.0);
            // A step over a frame's time: what it laid out and measured, and the text it brought in.
            if events.last().unwrap() + paints.last().unwrap() > 16.0 {
                let bytes: usize = ready_of(&ui).frame.paras.iter().map(|p| p.spec.spans.iter().map(|s| s.text.len()).sum::<usize>()).sum();
                eprintln!("scroll-bench slow step {}: event {:.1} ms, paint {:.1} ms, painter layouts {}, measured {}, marked {} px, text in view {bytes} B",
                    events.len(), events.last().unwrap(), paints.last().unwrap(), ui.painted.made() - made, ready_of(&ui).measured - measured, areas.last().unwrap());
                eprintln!("scroll-bench   painter layout time {:.1} ms; misses: {:#?}", ui.painted.lay_ns as f64 / 1e6, ui.painted.misses);
            } else if !ui.painted.misses.is_empty() {
                eprintln!("scroll-bench step {}: painter layouts {} ({:.1} ms)", events.len(), ui.painted.misses.len(), ui.painted.lay_ns as f64 / 1e6);
            }
            // The layouts the step asked of the worker come: their landing (the wake, its layout and its paint) is a frame of its own.
            while land(&mut ui) {
                let at = Instant::now();
                let worker = ui.reader.laid.borrow().iter().all(|l| l.lines.is_some());
                let asked: Vec<(u64, u64, i32)> = ui.reader.laid.borrow().iter().map(|l| (l.ask.id, l.ask.key, l.ask.width)).collect();
                let cached = ui.measures.len();
                ui.reader_wake(&mut cx);
                let woke = at.elapsed().as_secs_f64() * 1000.0;
                let r = ready_of(&ui);
                let now: Vec<(u64, u64, bool)> = asked.iter().filter_map(|&(id, _, _)| r.frame.paras.iter().find(|p| p.id == id).map(|p| (id, crate::ui::text::text_key(&p.spec, Some(r.width), r.frame.scale), p.preview))).collect();
                if woke > 8.0 {
                    eprintln!("scroll-bench landing: asked {asked:?}, width {}, now {now:?}, cache {cached} -> {}", r.width, ui.measures.len());
                    for &(id, _, _) in &asked {
                        let Some(p) = r.frame.paras.iter().find(|p| p.id == id) else { continue };
                        let widths: Vec<Option<i32>> = std::iter::once(None).chain((0..3000).map(Some)).filter(|&w| ui.measures.size_of(crate::ui::text::text_key(&p.spec, w, r.frame.scale)).is_some()).collect();
                        eprintln!("scroll-bench landing: block {id} measured at widths {widths:?}");
                    }
                }
                cx.take_shift();
                let marks = cx.take_marks(bounds);
                let made = ui.painted.made();
                ui.draw(&mut Canvas::new(crate::app::Target { data: &mut frame, w: 1405, h: 942 }, &mut fonts.borrow_mut(), 120), &marks);
                landings.push(at.elapsed().as_secs_f64() * 1000.0);
                let area: i64 = marks.iter().map(|r| i64::from(r.x1 - r.x0) * i64::from(r.y1 - r.y0)).sum();
                if *landings.last().unwrap() > 16.0 { eprintln!("scroll-bench slow landing after step {}: {:.1} ms (wake {woke:.1} ms, laid by the worker {worker}, painter layouts {}, marked {area} px)", events.len(), landings.last().unwrap(), ui.painted.made() - made); }
            }
        }
        let mut sum: Vec<f64> = events.iter().zip(&paints).map(|(a, b)| a + b).collect();
        let report = |name: &str, v: &[f64]| { let mut s = v.to_vec(); s.sort_by(f64::total_cmp); eprintln!("scroll-bench {name}: median {:.2} ms, worst {:.2} ms", s[s.len() / 2], s[s.len() - 1]); };
        if !landings.is_empty() { report("landing (wake+layout+paint)", &landings); }
        eprintln!("scroll-bench landings: {}", landings.len());
        // A landing is a frame of its own: the steps' worst counts it.
        sum.extend(&landings);
        report("event+layout", &events);
        report("paint", &paints);
        report("step", &sum);
        report("specs and keys of the window", &specs);
        eprintln!("scroll-bench marked area per step: {:?}", &areas[..5]);
        eprintln!("scroll-bench measured paragraphs: {}", ready_of(&ui).measured);
    }
    /// A wheel step that only moves the reader's text shifts the pixels already drawn in its viewport, and marks only the
    /// strip the move uncovers and the bar (before: the whole reader, ≈780 000 px, was drawn again at every step).
    #[test]
    fn a_scroll_step_shifts_the_drawn_text_and_marks_only_the_uncovered_strip() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let bounds = Rect::new(0, 0, 1405, 942);
        cx.take_shift();
        cx.take_marks(bounds);
        let view = ui.laid.get(READER_SCROLL).unwrap().clone();
        let region = crate::ui::painter::app_rect(view.inner.intersect(view.clip));
        let laid = ui.laid.clone();
        wheel(&mut ui, &mut cx, -1.0);
        let (moved, step) = cx.take_shift().expect("a shift");
        assert!(step > 0 && moved.y0 == region.y0 && moved.y1 == region.y1 && moved.x0 == region.x0 && region.x1 - moved.x1 <= 16, "the drawn text of the viewport, but the bar column, moves down: {moved:?} of {region:?}");
        let block = laid.items.iter().find(|i| i.kind_tag == rustam_tree::KindTag::Text && i.clip == view.inner.intersect(view.clip) && i.rect.intersect(view.inner).h > 0 && ui.laid.get(i.key).is_some()).expect("a text in view");
        assert_eq!(ui.laid.get(block.key).unwrap().rect.y - block.rect.y, step, "as far as its text moved");
        let marked: u64 = cx.take_marks(bounds).iter().map(|r| r.intersect(region).area()).sum();
        let strip = u64::try_from(step).unwrap() * u64::from(moved.width().unsigned_abs());
        // the uncovered strip, and the bar where it was, where its pixels went and where it is (its column wide, the viewport high)
        let bar = 3 * u64::from((region.x1 - moved.x1).unsigned_abs()) * u64::from(region.height().unsigned_abs());
        assert!(marked <= strip + bar, "marked {marked} px of the viewport, the strip is {strip} px");
        assert!(marked >= strip, "the strip is drawn");
    }
    /// The faces of the reader's styles are loaded when a conversation opens, not by the first paragraph of each style that
    /// scrolls in: a conversation of one message of the user has the tool call's text with its "⚙" and Claude's bold label
    /// shaped already (`load_faces`; 7 ms on the loop at the first tool call scrolled in, 26.11).
    #[test]
    fn the_faces_of_the_readers_styles_are_loaded_when_it_opens() {
        let Ok(fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let fonts = Rc::new(RefCell::new(fonts));
        let (mut ui, _) = rig();
        let mut cx = Cx::with_text(fonts.clone(), 120, Instant::now());
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        open(&mut ui, &mut cx, Transcript { blocks: vec![Block { role: Role::User, time: None, text: "hello".into() }], previous: None, truncated: false, total_lines: 1 });
        let r = ready_of(&ui);
        for role in [Role::Tool, Role::Assistant] {
            let spec = spec_of(&Block { role, time: None, text: "⚙ Mg · — 0123456789".into() }, r.size(), r.family.as_ref()).0;
            for span in &spec.spans {
                let mut style = text::style(span, 1.0);
                style.dpr = 1.0;
                assert!(fonts.borrow_mut().shaped(&span.text, &style), "{role:?} {:?} {}", span.text, span.weight);
            }
        }
    }
    /// The faces are loaded in the frame that asks for the file, while the worker reads it: the frame the paragraphs come in
    /// does not load them as well (22 ms on a conversation of 6420 records, 3.12).
    #[test]
    fn the_faces_of_the_readers_styles_are_loaded_while_its_file_is_read() {
        let Ok(fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let fonts = Rc::new(RefCell::new(fonts));
        let (mut ui, _) = rig();
        let mut cx = Cx::with_text(fonts.clone(), 120, Instant::now());
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        click_row(&mut ui, &mut cx, 1);
        ui.rebuild(&mut cx);
        assert!(!ui.reader.is_ready(), "the file is still being read");
        let size = text_px(ui.reader.pt, 1.0);
        for role in [Role::Tool, Role::Assistant] {
            for span in &spec_of(&Block { role, time: None, text: "⚙ Mg · — 0123456789".into() }, size, ui.reader.family.as_ref()).0.spans {
                let mut style = text::style(span, 1.0);
                style.dpr = 1.0;
                assert!(fonts.borrow_mut().shaped(&span.text, &style), "{role:?} {:?} {}", span.text, span.weight);
            }
        }
    }
    /// The first layout of the longest paragraphs of a real conversation, as the reader's first measure of a paragraph coming
    /// into the view makes it on the loop thread (each word shaped once): `RUSTAM_SCROLL_BENCH=<transcript.jsonl> cargo test
    /// --release long_paragraph_bench -- --ignored --nocapture`.
    #[test]
    #[ignore = "a measure, run by hand on a big conversation"]
    fn long_paragraph_bench() {
        let Some(path) = std::env::var_os("RUSTAM_SCROLL_BENCH") else { return };
        let Ok(fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { return };
        let t = transcript::read(Path::new(&path), LIMIT).unwrap();
        let cx = Cx::with_text(Rc::new(RefCell::new(fonts)), 120, Instant::now());
        let mut blocks: Vec<&Block> = t.blocks.iter().collect();
        blocks.sort_by_key(|b| std::cmp::Reverse(b.text.len()));
        for block in blocks.iter().take(8) {
            let (spec, _) = spec_of(block, text_px(11.0, 1.0), None);
            let at = Instant::now();
            let lines = crate::ui::text::layout(&spec, Some(1300), 120, |s, st| cx.measure_text(s, st));
            eprintln!("long-paragraph: {} bytes, {} pieces, {} px high, {:.2} ms", block.text.len(), lines.pieces.len(), lines.size.h, at.elapsed().as_secs_f64() * 1000.0);
        }
    }
    /// A detent of the wheel (steps, no pixels) moves the reader as far as the terminal's step (three of its rows at its
    /// font), on a tall page and on a short one. Before: GTK's `pow(page, 2/3)`, so a short page went slower.
    #[test]
    fn a_wheel_step_goes_as_far_as_the_terminals_on_any_page() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let Some(terminal) = crate::term::glyphs_at(&ui.settings.look, 120, 1.0).ok().map(|g| 3 * i64::from(g.metrics().cell_h)) else { return };
        for h in [942, 420] {
            ui.resize(Size { w: 1405, h }, 120, &mut cx);
            // the wheel's move of the reader's scroll in the tree, by the window's step; the pager takes the offset from there
            // (`Host::scrolled`) and anchors it again to what it measured, which is the pager's own
            let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
            let ev = InputEvent::Wheel { x: f64::from(scroll.x + 60), y: f64::from(scroll.y + 60), horizontal_steps: 0.0, vertical_steps: -1.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 };
            let (wheel_step, look) = (&mut ui.wheel_step, &ui.settings.look);
            let out = crate::ui::node_host::tree_pointer(&mut ui.state.tree, &ui.laid, &ev, 120, std::time::Duration::ZERO, false, |scroll, steps, pixels| wheel_step.delta(scroll, look, 120, None, steps, pixels)).unwrap();
            let moved = out.actions.iter().find_map(|a| match a { rustam_tree::Action::Scrolled(key, d) if *key == READER_SCROLL => Some(i64::from(d.y)), _ => None });
            assert_eq!(moved, Some(-terminal), "{h}: the terminal's step is {terminal}");
        }
    }
    /// What the eye sees of a detent: the paragraph at the top of the reader moves down the screen by the terminal's step,
    /// once the detent's frame is painted (the pager measures the paragraphs it brings in and keeps the one on screen in
    /// place), whatever the pager's offset does underneath.
    #[test]
    fn a_detent_moves_what_is_on_screen_by_the_step() {
        let Ok(mut fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let Some(terminal) = crate::term::glyphs_at(&ui.settings.look, 120, 1.0).ok().map(|g| 3 * i64::from(g.metrics().cell_h)) else { return };
        let mut frame = vec![0u8; 1405 * 942 * 4];
        let mut paint = |ui: &mut Ui, cx: &mut Cx| {
            let marks = cx.take_marks(Rect::new(0, 0, 1405, 942));
            ui.draw(&mut Canvas::new(crate::app::Target { data: &mut frame, w: 1405, h: 942 }, &mut fonts, 120), &marks);
        };
        paint(&mut ui, &mut cx);
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        let (x, y) = (f64::from(scroll.x + 60), f64::from(scroll.y + 60));
        for n in 0..4 {
            let pager = &ready_of(&ui).pager;
            let (item, _) = pager.first_visible().unwrap();
            let before = pager.y_of(item) - pager.offset();
            let offset = pager.offset();
            ui.event(InputEvent::Wheel { x, y, horizontal_steps: 0.0, vertical_steps: -1.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
            paint(&mut ui, &mut cx);
            let pager = &ready_of(&ui).pager;
            let after = pager.y_of(item) - pager.offset();
            eprintln!("detent {n}: item {item} on screen {before} -> {after}, offset {offset} -> {}", pager.offset());
            assert_eq!(after - before, terminal, "detent {n}: the paragraph on screen moved by the step");
        }
    }
    /// A scroll that brings no paragraph in lays out and measures none again: the painter keeps the layout of each text
    /// (`LaidTexts`) and the pager its heights. Before: every paint laid out every paragraph of the window, word by word.
    #[test]
    fn a_scroll_lays_out_and_measures_no_paragraph_again() {
        let Ok(mut fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let (mut ui, mut cx) = rig();
        // The reader as high as it was before the draft strip took 28 points of the window: the three small scrolls below
        // bring no paragraph into the pager's margin at this height (a lower window brings one in, which is measured once).
        ui.resize(Size { w: 1405, h: 970 }, 120, &mut cx);
        open(&mut ui, &mut cx, transcript());
        let mut frame = vec![0u8; 1405 * 970 * 4];
        let mut paint = |ui: &mut Ui, cx: &mut Cx| {
            let marks = cx.take_marks(Rect::new(0, 0, 1405, 970));
            ui.draw(&mut Canvas::new(crate::app::Target { data: &mut frame, w: 1405, h: 970 }, &mut fonts, 120), &marks);
        };
        paint(&mut ui, &mut cx);
        let (made, measured) = (ui.painted.made(), ready_of(&ui).measured);
        assert!(made > 0);
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        for _ in 0..3 {
            ui.event(InputEvent::Wheel { x: f64::from(scroll.x + 60), y: f64::from(scroll.y + 60), horizontal_steps: 0.0, vertical_steps: 0.0, horizontal_pixels: 0.0, vertical_pixels: -1.0 }, &mut cx);
            paint(&mut ui, &mut cx);
        }
        assert!(!ready_of(&ui).pager.at_end(ready_of(&ui).viewport), "it scrolled");
        assert_eq!((ui.painted.made(), ready_of(&ui).measured), (made, measured), "nothing laid out or measured again");
    }
    /// A reader opened in English and a switch to Russian: the label lines of the paragraphs ("You", "Claude") are made again,
    /// not kept in the old language by the specs of the frame before.
    #[test]
    fn the_label_lines_of_the_paragraphs_follow_the_language() {
        let Ok(fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let (mut ui, _) = rig();
        let mut cx = Cx::with_text(Rc::new(RefCell::new(fonts)), 120, Instant::now());
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        open(&mut ui, &mut cx, transcript());
        let labels = |ui: &Ui| -> Vec<String> { ready_of(ui).frame.paras.iter().map(|p| p.spec.spans.iter().map(|s| s.text.as_str()).collect::<String>()).collect() };
        assert!(labels(&ui).iter().any(|t| t.starts_with("You")), "{:?}", labels(&ui));
        ui.set_language(crate::i18n::Lang::Ru, &mut cx);
        let now = labels(&ui);
        crate::i18n::set(crate::i18n::Lang::En);
        assert!(now.iter().any(|t| t.starts_with("Вы")) && !now.iter().any(|t| t.starts_with("You")), "{now:?}");
    }
    /// A wheel step makes the spec of no paragraph that stays in the window (each spec clones the paragraph's text): only a
    /// paragraph measured for the first time gets one. The same file read again with another text gives its paragraph the new text.
    #[test]
    fn a_paragraph_gets_its_spec_once_while_it_stays_in_the_window_and_a_new_text_a_new_one() {
        let Ok(fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let (mut ui, _) = rig();
        let mut cx = Cx::with_text(Rc::new(RefCell::new(fonts)), 120, Instant::now());
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        open(&mut ui, &mut cx, transcript());
        let mut t = transcript();
        let last = t.blocks.len() - 1;
        t.blocks[last].text = "a new text".into();
        ui.reader.ready_mut().unwrap().update(t);
        ui.rebuild(&mut cx);
        let para = ready_of(&ui).frame.paras.iter().find(|p| p.id == last as u64).expect("the last paragraph in the window");
        assert_eq!(para.spec.spans.last().unwrap().text, "a new text");
        let mut kept = 0;
        for _ in 0..4 {
            let (specs, measured) = (ready_of(&ui).specs_made, ready_of(&ui).measured);
            wheel(&mut ui, &mut cx, -1.0);
            let (specs, measured) = (ready_of(&ui).specs_made - specs, ready_of(&ui).measured - measured);
            assert_eq!(specs, measured, "a spec for each paragraph measured, none for a paragraph kept");
            kept += ready_of(&ui).frame.paras.len() as u64 - measured;
        }
        assert!(kept > 0, "the steps kept paragraphs in the window");
    }
    /// The paragraphs the reader measured for their heights are painted with the layouts made for the measure: the paint
    /// takes them (`LaidTexts::adopt`) under the same key, and lays out none of them again (each paragraph coming into the view
    /// was laid out twice on the loop thread).
    #[test]
    fn a_paragraph_measured_for_its_height_is_painted_as_laid_for_it() {
        let Ok(fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let (mut ui, _) = rig();
        let mut cx = Cx::with_text(Rc::new(RefCell::new(fonts)), 120, Instant::now());
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        open(&mut ui, &mut cx, transcript());
        ui.painted.adopt(&ui.measures);
        let ready = ready_of(&ui);
        let (width, scale) = (ready.width, ready.frame.scale);
        let specs: Vec<TextSpec> = ready.frame.paras.iter().map(|p| p.spec.clone()).collect();
        assert!(!specs.is_empty());
        let painted = ui.laid.items.iter().filter(|i| i.kind_tag == rustam_tree::KindTag::Text && i.clip == ui.laid.get(READER_SCROLL).unwrap().inner.intersect(ui.laid.get(READER_SCROLL).unwrap().clip)).map(|i| i.rect.w).collect::<Vec<_>>();
        assert!(painted.iter().all(|&w| w == width), "the paint lays out at the measured width: {painted:?} vs {width}");
        for spec in &specs { ui.painted.get(spec, Some(width), scale, || panic!("a measured paragraph is laid out again for its paint")); }
    }
    /// 30 short blocks and a long one (block 25, about 13 KB, "NEEDLE" near its end), read in a window with fonts: the long
    /// paragraph is laid out on the worker (here, without a loop, at once, its answer waiting in the inbox for the wake).
    fn long_rig() -> Option<(Ui, Cx)> {
        let fonts = crate::fonts::Fonts::new(Some("DejaVu Sans")).ok()?;
        let (mut ui, _) = rig();
        let mut cx = Cx::with_text(Rc::new(RefCell::new(fonts)), 120, Instant::now());
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let mut long = "some words of a long pasted file\n".repeat(400);
        long.push_str("the end with the NEEDLE in it");
        let blocks = (0..30).map(|i| Block { role: if i % 2 == 0 { Role::User } else { Role::Assistant }, time: None, text: if i == 25 { long.clone() } else { format!("message {i}") } }).collect();
        open(&mut ui, &mut cx, Transcript { blocks, previous: None, truncated: false, total_lines: 30 });
        Some((ui, cx))
    }
    fn para_of(ui: &Ui, id: u64) -> &Para { ready_of(ui).frame.paras.iter().find(|p| p.id == id).expect("the paragraph is in the window") }
    /// A long paragraph coming into the view is laid out on the reader's worker, not on the loop: until its layout comes it has
    /// an estimated height and shows the start of its text. When the layout comes the paragraph gets its height and its whole
    /// text, and nothing in the view moves: the paragraphs after it (it starts above the view) stay where they were on the
    /// screen, and the paint draws the worker's layout without laying the text out again.
    #[test]
    fn a_long_paragraph_laid_out_on_the_worker_moves_no_text_in_the_view_when_its_layout_comes() {
        let Some((mut ui, mut cx)) = long_rig() else { eprintln!("skipped: no fonts"); return };
        let r = ready_of(&ui);
        assert!(r.pending.contains_key(&25), "the long paragraph waits for the worker");
        let long = para_of(&ui, 25);
        let full = r.blocks[25].text.len();
        assert!(long.preview && long.spec.spans.iter().map(|s| s.text.len()).sum::<usize>() <= PREVIEW, "it shows the start of its text");
        let estimated = long.height;
        let index = |r: &Ready, id: u64| r.shown.iter().position(|&b| b as u64 == id).unwrap();
        let screen = |ui: &Ui| { let r = ready_of(ui); (26..30).map(|id| r.pager.y_of(index(r, id)) - r.pager.offset()).collect::<Vec<_>>() };
        let before = screen(&ui);
        assert!(r.pager.y_of(index(r, 25)) < r.pager.offset(), "the long paragraph starts above the view");
        let cached = ui.measures.len();
        ui.reader_wake(&mut cx);
        assert_eq!(ui.measures.len(), cached + 1, "the worker's size at the page's width, nothing measured on the loop");
        let r = ready_of(&ui);
        assert!(r.pending.is_empty());
        // The tree lays every paragraph out at the page's width only: none is asked its one-line size with no width (that was
        // the text's whole layout again on the loop, 14 ms on a long one).
        for p in &r.frame.paras {
            assert!(ui.measures.size_of(crate::ui::text::text_key(&p.spec, None, r.frame.scale)).is_none(), "block {} measured with no width", p.id);
            assert!(ui.measures.size_of(crate::ui::text::text_key(&p.spec, Some(r.width), r.frame.scale)).is_some());
        }
        let long = para_of(&ui, 25);
        assert!(!long.preview && long.spec.spans.last().unwrap().text.len() == full, "the whole text");
        eprintln!("estimated {estimated} px, laid {} px", long.height);
        assert_eq!(screen(&ui), before, "the paragraphs after it stay where they were on the screen");
        assert!(r.pager.at_end(r.viewport), "the reader opened at the end stays at the end");
        let (spec, width, scale) = (long.spec.clone(), r.width, r.frame.scale);
        ui.painted.adopt(&ui.measures);
        ui.painted.get(&spec, Some(width), scale, || panic!("the worker's layout is painted, not made again"));
    }
    /// A paragraph of two kilobytes like a tool's output (short words, columns) cost the loop up to 13 ms to lay out as it came
    /// into the view (2.12): it is laid out on the worker as a longer one is, and the loop lays out only its start.
    #[test]
    fn a_paragraph_of_two_kilobytes_is_laid_out_on_the_worker_not_on_the_loop() {
        let Ok(fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let (mut ui, _) = rig();
        let mut cx = Cx::with_text(Rc::new(RefCell::new(fonts)), 120, Instant::now());
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let table = "a545aec2  TX  1.2K  ok  2026-11-25\n".repeat(60);
        assert!((LONG..4096).contains(&table.len()), "{} bytes", table.len());
        let blocks = (0..30).map(|i| Block { role: if i % 2 == 0 { Role::User } else { Role::Assistant }, time: None, text: if i == 25 { table.clone() } else { format!("message {i}") } }).collect();
        open(&mut ui, &mut cx, Transcript { blocks, previous: None, truncated: false, total_lines: 30 });
        assert!(ready_of(&ui).pending.contains_key(&25), "the paragraph waits for the worker");
        let shown = para_of(&ui, 25);
        assert!(shown.preview && shown.spec.spans.iter().map(|s| s.text.len()).sum::<usize>() <= PREVIEW, "the loop lays out its start only");
        ui.reader_wake(&mut cx);
        let laid = para_of(&ui, 25);
        assert!(!laid.preview && laid.spec.spans.last().unwrap().text.len() == table.len(), "the whole text came with the worker's layout");
    }
    /// The search and the selection work on a long paragraph whose layout has not come: the search counts its hits and the
    /// step to one brings the paragraph into the view; the selection takes its whole text; the boxes of both come with the
    /// layout.
    #[test]
    fn search_and_selection_work_on_a_long_paragraph_not_laid_out_yet() {
        let Some((mut ui, mut cx)) = long_rig() else { eprintln!("skipped: no fonts"); return };
        assert!(para_of(&ui, 25).preview);
        let full = ready_of(&ui).blocks[25].text.clone();
        let ready = ui.reader.ready_mut().unwrap();
        ready.chosen = Some((Spot { block: 24, at: 0 }, Spot { block: 26, at: 3 }));
        ui.rebuild(&mut cx);
        assert!(ready_of(&ui).selected_text().is_some_and(|t| t.contains(&full)), "the selection holds the whole text");
        assert!(para_of(&ui, 25).chosen.is_empty(), "no boxes while the layout is on its way");
        ui.reader_wake(&mut cx);
        assert!(!para_of(&ui, 25).chosen.is_empty(), "the boxes came with the layout");
        // The search, on a second window whose paragraph waits.
        let Some((mut ui, mut cx)) = long_rig() else { return };
        ui.run_script(ScriptAction::ReaderSearch("NEEDLE".into()), &mut cx);
        assert_eq!(ui.reader.counter().as_deref(), Some("1 of 1"));
        assert_eq!(ui.reader.current_block(), Some(25));
        assert!(laid(&ui, 25), "the step brought the paragraph of the hit");
        let mark = |ui: &Ui| (0..4).any(|i| ui.laid.get(Key::from_text("para").child_number(25).child_text("mark").child_number(i)).is_some());
        assert!(!mark(&ui) && para_of(&ui, 25).preview, "its box comes with the layout");
        ui.reader_wake(&mut cx);
        assert_eq!(ui.reader.current_block(), Some(25));
        assert!(mark(&ui), "the hit's box");
    }
    /// A touchpad's scroll moves the reader while its moves come and stops with them, as the terminal does: after the
    /// last move the reader holds no tick of a glide and does not move on.
    #[test]
    fn a_touchpads_lift_leaves_the_reader_where_it_is() {
        let (mut ui, mut cx) = rig();
        open(&mut ui, &mut cx, transcript());
        let scroll = ui.laid.get(READER_SCROLL).unwrap().rect;
        let (x, y) = (f64::from(scroll.x + 60), f64::from(scroll.y + 60));
        let before = ready_of(&ui).pager.offset();
        for _ in 0..20 {
            ui.event(InputEvent::Wheel { x, y, horizontal_steps: 0.0, vertical_steps: -8.0 / 15.0, horizontal_pixels: 0.0, vertical_pixels: -8.0 }, &mut cx);
        }
        let lifted = ready_of(&ui).pager.offset();
        assert_ne!(lifted, before, "the moves scrolled the reader");
        assert_eq!(ui.glide_due(), None, "nothing glides after the last move");
        let now = cx.now();
        ui.tick(now + Interval::from_millis(300), &mut cx);
        ui.tick(now + Interval::from_millis(600), &mut cx);
        assert_eq!(ready_of(&ui).pager.offset(), lifted, "the reader did not move after the last move");
    }
    /// What the search list costs to rebuild (the switch, a refresh) for a conversation of 6200 records with about 2.5 MB of
    /// Markdown text: `cargo test --release -p rustam search_list_rebuild -- --ignored --nocapture` with `RUSTAM_TIMING=1`
    /// (measured 01.12: 11.5 ms in a release build, 182 ms in a debug one).
    #[test]
    #[ignore]
    fn search_list_rebuild_time_of_a_long_conversation() {
        let blocks = (0..6200).map(|i| {
            let role = match i % 3 { 0 => Role::User, 1 => Role::Assistant, _ => Role::ToolResult };
            let text = match role {
                Role::User => format!("Question {i}: why does *the reader* keep `the_word` in every message? See https://example.com/{i}"),
                Role::Assistant => format!("## Answer {i}\n\nThe **cause** is in `reader/page.rs`. A list:\n\n- first item {i}\n- second item with [a link](https://example.com)\n- third\n\n```rust\nfn main() {{ println!(\"{i}\"); }}\n```\n\n| a | b |\n|---|---|\n| 1 | 2 |\n\n{}", "A longer paragraph of the answer, made to wrap over several lines. ".repeat(4)),
                _ => format!("line one of the output {i}\nline two of the output\n{}", "the sample output ends here ".repeat(8)),
            };
            Block { role, time: None, text }
        }).collect();
        let t = Transcript { blocks, previous: None, truncated: false, total_lines: 6200 };
        let began = std::time::Instant::now();
        let read = Read::from(t);
        let parsed = began.elapsed();
        let began = std::time::Instant::now();
        let mut r = Ready::new(read, 1.0, (11.0, None));
        let new = began.elapsed();
        let began = std::time::Instant::now();
        r.reshow();
        eprintln!("{} blocks: Read::from {:.1} ms (on the worker), Ready::new {:.1} ms (it shows once), reshow {:.1} ms", r.blocks.len(), parsed.as_secs_f64() * 1000.0, new.as_secs_f64() * 1000.0, began.elapsed().as_secs_f64() * 1000.0);
    }
    /// The search list is made from the texts the reading made on the worker (`Read`), not parsed again on the loop: at
    /// "Tool output" (a new list) the search still finds what the reading gave, not a parse of the block made then.
    #[test]
    fn the_search_list_takes_the_texts_the_reading_made() {
        let mut read = Read::from(transcript());
        assert_eq!(&*read.searched[1], markdown::parse(&read.t.blocks[1].text).into_text(), "the reading renders each block's Markdown");
        read.searched[1] = "made with the reading".into();
        let mut r = Ready::new(read, 1.0, (11.0, None));
        r.tools = !r.tools;
        r.reshow();
        r.pager.search("with the reading", false);
        assert_eq!(r.pager.hits().iter().map(|h| r.pager.item(h.item).id).collect::<Vec<_>>(), [1], "found in the reading's text of block 1");
    }
    /// A paragraph's Markdown is shown rendered; the search finds the words shown (a word inside `**…**` included, its hit
    /// where the rendered text has it), and a copy gives the text as written.
    #[test]
    fn a_paragraph_shows_its_markdown_rendered_finds_its_words_and_copies_its_source() {
        let mut t = transcript();
        t.blocks[1].text = "Some **bold word** and `code`".into();
        let mut r = Ready::new(t, 1.0, (11.0, None));
        let (spec, body_at) = spec_of(&r.blocks[1], 13.0, None);
        let shown: String = spec.spans.iter().map(|s| s.text.as_str()).collect();
        assert_eq!(&shown[body_at..], "Some bold word and code");
        assert_eq!(shown, full_of(&r.blocks[1]), "the selection counts in the text shown");
        assert!(spec.spans.iter().any(|s| s.text == "bold word" && s.weight == 700));
        assert!(spec.spans.iter().any(|s| s.text == "code" && s.family.as_deref() == Some("monospace")));
        r.pager.search("bold word", false);
        let hits: Vec<_> = r.pager.hits().iter().map(|h| (h.item, h.start, h.end)).collect();
        assert_eq!(hits, [(1, 5, 14)], "found in the text shown, where it is shown");
        r.chosen = Some((Spot { block: 1, at: body_at + 5 }, Spot { block: 1, at: body_at + 14 }));
        assert_eq!(r.selected_text().as_deref(), Some("**bold word**"));
        r.chosen = Some((Spot { block: 1, at: 0 }, Spot { block: 1, at: shown.len() }));
        assert_eq!(r.selected_text(), Some(format!("{}Some **bold word** and `code`", &shown[..body_at])));
    }
}
