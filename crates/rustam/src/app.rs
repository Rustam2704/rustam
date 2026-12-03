use std::time::Instant;
use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;

use calloop::LoopHandle;
use tiny_skia::Pixmap;

use crate::fonts::Fonts;
use crate::panel_render::text;
use crate::wl::Win;
use crate::wl::input::InputEvent;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Size {
    pub w: u32,
    pub h: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rect {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
}
impl Rect {
    pub fn new(x0: i32, y0: i32, x1: i32, y1: i32) -> Self {
        Self { x0, y0, x1, y1 }
    }
    pub fn full(size: Size) -> Self {
        Self::new(0, 0, size.w as i32, size.h as i32)
    }
    pub fn width(self) -> i32 {
        (self.x1 - self.x0).max(0)
    }
    pub fn height(self) -> i32 {
        (self.y1 - self.y0).max(0)
    }
    pub fn area(self) -> u64 {
        self.width() as u64 * self.height() as u64
    }
    pub fn empty(self) -> bool {
        self.width() == 0 || self.height() == 0
    }
    /// The same rectangle `dy` px lower (higher when negative).
    pub fn down(self, dy: i32) -> Self {
        Self::new(self.x0, self.y0 + dy, self.x1, self.y1 + dy)
    }
    pub fn intersect(self, other: Self) -> Self {
        Self::new(
            self.x0.max(other.x0),
            self.y0.max(other.y0),
            self.x1.min(other.x1),
            self.y1.min(other.y1),
        )
    }
    /// The parts of `self` outside `other`: at most four rectangles that do not overlap (the bands above and below
    /// `other`, then the pieces left and right of it between them); empty ones are left out.
    pub fn minus(self, other: Self) -> impl Iterator<Item = Self> {
        let cut = self.intersect(other);
        let parts = if self.empty() || cut.empty() {
            [self, Rect::default(), Rect::default(), Rect::default()]
        } else {
            [
                Self::new(self.x0, self.y0, self.x1, cut.y0),
                Self::new(self.x0, cut.y1, self.x1, self.y1),
                Self::new(self.x0, cut.y0, cut.x0, cut.y1),
                Self::new(cut.x1, cut.y0, self.x1, cut.y1),
            ]
        };
        parts.into_iter().filter(|r| !r.empty())
    }
    fn touches(self, other: Self) -> bool {
        self.x0 <= other.x1 && other.x0 <= self.x1 && self.y0 <= other.y1 && other.y0 <= self.y1
    }
    /// Whether the two share a pixel (not only an edge).
    fn overlaps(self, other: Self) -> bool {
        self.x0 < other.x1 && other.x0 < self.x1 && self.y0 < other.y1 && other.y0 < self.y1
    }
    fn union(self, other: Self) -> Self {
        Self::new(
            self.x0.min(other.x0),
            self.y0.min(other.y0),
            self.x1.max(other.x1),
            self.y1.max(other.y1),
        )
    }
}

/// The most rectangles a damage set keeps: the tree's own limit (`rustam-tree` `draw.rs` `merge`), so a pass of only the
/// tree's damage is never merged further, while the window's pending set stays this size however long it waits for a
/// frame signal (suspended, minimized) and every commit sends at most this many `damage_buffer` requests and paint walks.
pub const MAX_DAMAGE: usize = 16;

/// The rectangles clipped to `bounds`, those that overlap merged into one, and those that only touch when their bounding box
/// is not much more than the two (`absorb`); above `MAX_DAMAGE` the two whose bounding box
/// adds the least area are merged into it, so the set never grows past the limit.
pub fn merge_damage(rects: impl IntoIterator<Item = Rect>, bounds: Rect) -> Vec<Rect> {
    let mut out: Vec<Rect> = Vec::new();
    for r in rects {
        let r = r.intersect(bounds);
        if r.empty() {
            continue;
        }
        absorb(&mut out, r);
        while out.len() > MAX_DAMAGE {
            let (i, j) = cheapest_pair(&out);
            let b = out.swap_remove(j);
            let a = out.swap_remove(i);
            absorb_whole(&mut out, a.union(b));
        }
    }
    out
}
/// Add `r` to a set of rectangles that overlap none of each other: merged with one it touches or overlaps when their
/// bounding box adds at most a quarter of the two (a merge can reach more); where it overlaps one whose box with it would
/// take in much more, only its parts outside that one go in. It merged every rectangle it touched into their box: the strip
/// a scroll uncovers at the top of a list, the column of its bar along its side and the row whose hover moved under the
/// still pointer made the whole list (133 146 px drawn for a 4 px move of the project column, 26.11).
fn absorb(out: &mut Vec<Rect>, mut r: Rect) {
    let mut i = 0;
    while i < out.len() {
        let o = out[i];
        if r.touches(o) && r.union(o).area() * 4 <= (r.area() + o.area()) * 5 {
            r = r.union(out.swap_remove(i));
            i = 0;
        } else if r.overlaps(o) {
            for part in r.minus(o) { place(out, part); }
            return;
        } else {
            i += 1;
        }
    }
    out.push(r);
}
/// Add `r` to a set of rectangles that overlap none of each other, without merging: only its parts outside them go in.
fn place(out: &mut Vec<Rect>, r: Rect) {
    if let Some(&o) = out.iter().find(|o| r.overlaps(**o)) {
        for part in r.minus(o) { place(out, part); }
        return;
    }
    out.push(r);
}
/// Add `r` to a set of rectangles that overlap none of each other, merging every one it touches into their box (a merge
/// can reach more): the set gets smaller, which is what bounding it to `MAX_DAMAGE` needs.
fn absorb_whole(out: &mut Vec<Rect>, mut r: Rect) {
    let mut i = 0;
    while i < out.len() {
        if r.touches(out[i]) {
            r = r.union(out.swap_remove(i));
            i = 0;
        } else {
            i += 1;
        }
    }
    out.push(r);
}
/// The pair (`i < j`) whose bounding box adds the least area to the two.
fn cheapest_pair(rects: &[Rect]) -> (usize, usize) {
    let mut best = (0, 1, u64::MAX);
    for i in 0..rects.len() {
        for j in i + 1..rects.len() {
            let cost = rects[i].union(rects[j]).area().saturating_sub(rects[i].area() + rects[j].area());
            if cost < best.2 {
                best = (i, j, cost);
            }
        }
    }
    (best.0, best.1)
}

/// What `rects` cover outside every rectangle of `cut`, as rectangles that do not overlap. `rects` must not overlap one
/// another (a damage set as `merge_damage` leaves it); `cut` may.
pub fn outside(rects: &[Rect], cut: &[Rect]) -> Vec<Rect> {
    let mut left: Vec<Rect> = rects.iter().copied().filter(|r| !r.empty()).collect();
    for c in cut {
        left = left.into_iter().flat_map(|r| r.minus(*c)).collect();
    }
    left
}

/// Logical points to device pixels: `wp_fractional_scale_v1` — the logical size times the scale (`scale120 / 120`),
/// rounded halfway away from zero. The same rule as the tree's `rustam_tree::logical_px`, so the window's buffer and the
/// tree's edges agree.
pub fn edge_px(logical: u32, scale120: u32) -> u32 {
    ((u64::from(logical) * u64::from(scale120) + 60) / 120) as u32
}
pub fn device_size(logical: Size, scale120: u32) -> Size {
    Size {
        w: edge_px(logical.w, scale120),
        h: edge_px(logical.h, scale120),
    }
}
pub fn logical_span_px(start: u32, end: u32, scale120: u32) -> (u32, u32) {
    (edge_px(start, scale120), edge_px(end, scale120))
}

pub trait Content {
    fn resize(&mut self, logical: Size, scale120: u32, cx: &mut Cx);
    fn event(&mut self, ev: InputEvent, cx: &mut Cx);
    fn tick(&mut self, now: Instant, cx: &mut Cx);
    fn draw(&mut self, canvas: &mut Canvas<'_>, damage: &[Rect]);
    /// Called once at start with the window's event loop, for content that has its own event sources. `cx` is the
    /// start's own (its "now" is the start's, what is asked is applied with the start).
    fn attach(&mut self, _handle: &LoopHandle<'static, Win>, _cx: &mut Cx) {}
    /// Called after every loop wake-up, before input is delivered: a source may have queued news for the content.
    fn wake(&mut self, _cx: &mut Cx) {}
    /// Called when a time asked for with `Cx::request_timer_at` has come (not tied to frame callbacks).
    fn timer(&mut self, _now: Instant, _cx: &mut Cx) {}
    /// The content's exact times, read by the window after every call it makes (`Dues`). `Dues::Asked`: the content asks
    /// with `Cx::request_timer_at` and the window keeps the earliest asked.
    fn dues(&self) -> Dues { Dues::Asked }
    /// The content's frame ticks, read by the window after every call the same way (`Dues`). `Dues::Full`: the earliest
    /// tick its owners (animations, glides, a taken frame) hold now replaces the frame clock's request, so a tick an
    /// owner dropped (a glide stopped by input) is not taken. `Dues::Asked`: `Cx::request_tick_at`, kept until the tick.
    fn ticks(&self) -> Dues { Dues::Asked }
    /// An activation token that came with a request from another launch: the window asks the compositor to raise itself with it.
    fn take_activation(&mut self) -> Option<String> { None }
    /// The compositor exported the window (xdg-foreign): `handle` names it to other programs (the folder chooser of the
    /// desktop portal stands over it).
    fn exported(&mut self, _handle: &str) {}
    /// Whether a dragged list of files may be dropped at this point (window points). The window answers the
    /// compositor with it while the drag moves; `false` refuses.
    fn accepts_drop(&self, _x: f64, _y: f64) -> bool { false }
    /// The logical size the window starts with (asked once, before the window exists); `None`: the window's default.
    fn initial_size(&self) -> Option<Size> { None }
    /// The window's logical size, told before `resize` while the window is neither maximized nor fullscreen (the size the
    /// owner can leave it at).
    fn floating_size(&mut self, _logical: Size, _cx: &mut Cx) {}
    /// Whether the window is the one in front (the compositor's `activated`), told once per change.
    fn front(&mut self, _front: bool) {}
    /// Whether the content is ready to be shown as the window that took over from another build (`--take-over`): what it
    /// is attached to is attached. Asked after every pass of the loop until it says yes; it must be a plain read of a fact
    /// the content learned from an event.
    fn ready(&self) -> bool { true }
    /// Whether everything the content found at its start is settled (each session of the list attached or failed): one
    /// half of "a build on trial is confirmed" (`takeover::Child`). A plain read, as `ready`.
    fn settled(&self) -> bool { true }
    /// The hand-over came to this window that took over from another build (`takeover::Child::take_arrived`: it said it is
    /// ready and the bus gave it the name). Told once.
    fn took_over(&mut self, _cx: &mut Cx) {}
    /// The window is closing (its loop has ended): the last chance to write what the content keeps.
    fn close(&mut self) {}
}

/// Who owns the window's exact-time slot (`Content::dues`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dues {
    /// The content asks with `Cx::request_timer_at`; the window keeps the earliest time asked until it comes.
    Asked,
    /// The earliest of all the times the content's owners hold now (`None`: it waits for none). The window reads it after
    /// every call and replaces its slot with it, so a time an owner dropped wakes nothing; the content's
    /// `Cx::request_timer_at` calls are not read.
    Full(Option<Instant>),
}
impl Dues {
    /// The full set of these times: the earliest of them, or none.
    pub fn of(times: impl IntoIterator<Item = Instant>) -> Self { Self::Full(times.into_iter().min()) }
}

/// Which Wayland selection: the clipboard (copy/paste keys) or primary (select, middle button).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Board {
    Clipboard,
    Primary,
}

/// One paste asked of the window: the board, and the ticket of whoever asked (0: nobody was named, `Cx::claim_pastes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PasteAsk {
    pub board: Board,
    pub ticket: u64,
}
/// The count of pastes asked at a moment of a pass (`Cx::paste_mark`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PasteMark { plain: usize, pictures: usize }

/// What `Cx::paste` found: the answer arrives as `InputEvent::Pasted`.
#[derive(Clone, Debug, PartialEq)]
pub enum Pasted {
    Text(String),
    Files(Vec<PathBuf>),
    /// The board holds a picture and no text; it is not read (the paste was asked with `Cx::paste`).
    Image,
    /// The picture itself: the board holds a picture and no text, and the paste was asked with `Cx::paste_picture`.
    Picture { mime: String, bytes: Vec<u8> },
    Empty,
}

/// A picture to put on the clipboard (`Cx::copy_image`), made off the loop from its file: the file's bytes in the file's own
/// type (told by its content), the same picture as PNG when the file is not one (most programs paste only `image/png`), and
/// the file's path for `text/uri-list` (a file manager pastes the file itself).
#[derive(Clone, Debug, PartialEq)]
pub struct ImageCopy {
    pub mime: &'static str,
    pub bytes: Vec<u8>,
    /// `None` when the file is a PNG: `bytes` serve `image/png`.
    pub png: Option<Vec<u8>>,
    pub path: PathBuf,
}

/// One ask of a copy, in the order the content made them: the window's clipboard decides by this order alone
/// (`clipboard::Order`), so a picture made ready late never replaces what was asked after it.
#[derive(Clone, Debug, PartialEq)]
pub enum CopyAsk {
    /// `Cx::copy`: this text on this board.
    Text(Board, String),
    /// `Cx::ask_image_copy`: "Copy image" was asked and its picture (this ticket) is being made ready off the loop.
    ImageAsked(u64),
    /// `Cx::copy_image`: the picture of that ask is ready; it goes on the clipboard only when no other ask on the clipboard
    /// came after its own.
    Image(u64, ImageCopy),
}
/// The tickets of the asks of a picture copy: unique in the process (they name an ask, the clipboard orders them).
static IMAGE_TICKETS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// Where the input method is wanted: the cell of the text cursor, in points of the window. The candidate
/// popup of the input method stands next to it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ImeArea {
    pub rect: Rect,
}

/// A pass's move of drawn pixels (`Cx::shift`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Shift {
    None,
    Move(Rect, i32),
    /// Two regions moved: neither is shifted, both are marked whole.
    Whole,
}

/// The ask of a launch that wants the window to hand over to the installed build `id` (`rustam-ctl install`). The answer of
/// that launch travels with it: it is given when the hand-over is over (`takeover::hand_over`), `None` when nobody waits.
/// The commands that were queued behind it (but a `Quit`) travel too: they go to the window that has the name when it is over.
pub struct HandOverAsk {
    pub id: String,
    pub answer: Option<rustam_instance::Answer>,
    /// The other commands of the queue, in queue order.
    pub rest: Vec<rustam_instance::Command>,
}

/// What one pass of the loop (an event, a time, a frame signal, a wake-up) gives the content and takes back from it.
/// `now` is the pass's one "now": the loop reads the clock once per pass and every part of the content reads the
/// time from here, so two parts of one pass never see two different times.
pub struct Cx {
    now: Instant,
    ime: Option<Option<ImeArea>>,
    /// The copies asked in this pass, texts and pictures in one row, in the order they were asked.
    copies: Vec<CopyAsk>,
    /// The pastes asked in this pass, each with the ticket of whoever asked (`PasteAsk`).
    pastes: Vec<PasteAsk>,
    picture_pastes: Vec<PasteAsk>,
    marks: Vec<Rect>,
    /// The pixels already drawn in a region move by a distance in the picture (`Cx::shift`).
    shift: Shift,
    /// Every rectangle the pass marked and their area, whoever marked it (the tree's rebuild, the terminal node): a
    /// script step's line is the difference across the step (`node_host::step_marks`). `take_marks` does not reset it.
    marked: (u64, u64),
    deadline: Option<Instant>,
    timer: Option<Instant>,
    quit: bool,
    hand_over: Option<HandOverAsk>,
    hide_pointer: Option<Rect>,
    cursor: Option<rustam_tree::Cursor>,
    text: Option<Rc<RefCell<Fonts>>>,
    scale120: u32,
    /// The window's own new size, logical points (the script's `resize W H`).
    resize: Option<Size>,
}
/// A test's context: its "now" is the moment it is made and stays so until the test moves it (`Cx::set_now`).
#[cfg(test)]
impl Default for Cx {
    fn default() -> Self { Self::new(crate::clock::now()) }
}
impl Cx {
    /// A pass at `now`, without the text engine.
    pub fn new(now: Instant) -> Self {
        Self { now, ime: None, copies: Vec::new(), pastes: Vec::new(), picture_pastes: Vec::new(), marks: Vec::new(), shift: Shift::None, marked: (0, 0), deadline: None, timer: None, quit: false, hand_over: None, hide_pointer: None, cursor: None, text: None, scale120: 0, resize: None }
    }
    pub fn with_text(text: Rc<RefCell<Fonts>>, scale120: u32, now: Instant) -> Self {
        Self { text: Some(text), scale120, ..Self::new(now) }
    }
    /// The pass's one "now" (read once by the loop for the whole pass).
    pub fn now(&self) -> Instant { self.now }
    /// The test moves its time.
    #[cfg(test)]
    pub fn set_now(&mut self, now: Instant) { self.now = now; }
    /// Whether text can be measured here: a `Cx` made without the font engine (`Cx::new`) measures every text as empty.
    pub fn can_measure(&self) -> bool { self.text.is_some() }
    /// The engine's interface font and the scale it measures at, for a worker that lays text out with an engine of its own:
    /// `None` without the engine.
    pub fn measure_setup(&self) -> Option<(String, u32)> { self.text.as_ref().map(|t| (t.borrow().ui().to_owned(), self.scale120)) }
    pub fn measure_text(&self, value: &str, style: &text::TextStyle) -> Size {
        let Some(engine) = &self.text else { return Size::default() };
        measure_text(&mut engine.borrow_mut(), value, style, self.scale120)
    }
    pub fn mark(&mut self, rect: Rect) {
        if !rect.empty() {
            self.marks.push(rect);
            self.marked = (self.marked.0 + 1, self.marked.1 + rect.area());
        }
    }
    /// The rectangles marked in this pass so far and their area (device pixels).
    pub fn marked(&self) -> (u64, u64) { self.marked }
    pub fn request_tick_at(&mut self, at: Instant) {
        self.deadline = Some(self.deadline.map_or(at, |old| old.min(at)));
    }
    /// An exact-time wake-up that does not wait for a frame callback (unlike `request_tick_at`).
    pub fn request_timer_at(&mut self, at: Instant) {
        self.timer = Some(self.timer.map_or(at, |old| old.min(at)));
    }
    pub fn take_timer(&mut self) -> Option<Instant> {
        self.timer.take()
    }
    pub fn quit(&mut self) {
        self.quit = true;
    }
    /// The window is asked to hand over to an installed build (`Command::HandOver`): it leaves its loop, as for `quit`, and
    /// the ask goes with it into `leave`.
    pub fn hand_over(&mut self, ask: HandOverAsk) {
        self.hand_over = Some(ask);
    }
    /// Become the owner of the selection with this text (call it while handling a key or button event).
    pub fn copy(&mut self, board: Board, text: String) {
        self.copies.push(CopyAsk::Text(board, text));
    }
    /// "Copy image" is asked: it takes its place in the order of the copies now, before its picture is made ready; the
    /// ticket names it when the picture comes (`copy_image`).
    pub fn ask_image_copy(&mut self) -> u64 {
        let ticket = IMAGE_TICKETS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        self.copies.push(CopyAsk::ImageAsked(ticket));
        ticket
    }
    /// The picture of the ask `ticket` is ready (read and encoded off the loop): the clipboard takes it unless another
    /// copy was asked after it. The window says `InputEvent::ImageCopied` when it took it.
    pub fn copy_image(&mut self, ticket: u64, image: ImageCopy) {
        self.copies.push(CopyAsk::Image(ticket, image));
    }
    /// The copies asked, texts and pictures in the order they were asked.
    pub fn take_copy_asks(&mut self) -> Vec<CopyAsk> {
        std::mem::take(&mut self.copies)
    }
    /// The pictures made ready (the other asks stay).
    #[cfg(test)]
    pub fn take_image_copies(&mut self) -> Vec<ImageCopy> {
        let (images, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.copies).into_iter().partition(|a| matches!(a, CopyAsk::Image(..)));
        self.copies = rest;
        images.into_iter().filter_map(|a| match a { CopyAsk::Image(_, image) => Some(image), _ => None }).collect()
    }
    /// Ask for what lies in the selection; the answer comes as `InputEvent::Pasted`.
    pub fn paste(&mut self, board: Board) {
        self.pastes.push(PasteAsk { board, ticket: 0 });
    }
    /// The same, and a bare picture on the board is read too: it comes as `Pasted::Picture` (the receiver that can
    /// take a picture asks for it; the terminal asks with `paste` and gets `Pasted::Image`).
    pub fn paste_picture(&mut self, board: Board) {
        self.picture_pastes.push(PasteAsk { board, ticket: 0 });
    }
    /// Where the asks stand now: the pastes asked after it are told apart from the ones asked before (`claim_pastes`).
    pub fn paste_mark(&self) -> PasteMark {
        PasteMark { plain: self.pastes.len(), pictures: self.picture_pastes.len() }
    }
    /// The content names who asked the pastes of this pass asked after `mark` that have no ticket yet: each gets the next
    /// ticket from `next`, and its answer comes as `InputEvent::PasteAnswer` with that ticket (an asked paste without a
    /// ticket is answered as `InputEvent::Pasted`). A node's call names the asks made during it (the mark taken before the
    /// call), so an ask made before the call by someone else is not taken for the node's; `PasteMark::default()`: all of
    /// the pass. The tickets given, in the order the pastes were asked.
    pub fn claim_pastes(&mut self, mark: PasteMark, mut next: impl FnMut() -> u64) -> Vec<u64> {
        let plain = self.pastes.iter_mut().skip(mark.plain);
        let pictures = self.picture_pastes.iter_mut().skip(mark.pictures);
        plain.chain(pictures).filter(|a| a.ticket == 0).map(|a| { a.ticket = next(); a.ticket }).collect()
    }
    #[cfg(test)]
    pub fn take_picture_pastes(&mut self) -> Vec<Board> {
        std::mem::take(&mut self.picture_pastes).into_iter().map(|a| a.board).collect()
    }
    /// The pastes asked, with their tickets: (plain pastes, picture pastes). The window reads the boards for them.
    pub fn take_paste_asks(&mut self) -> (Vec<PasteAsk>, Vec<PasteAsk>) {
        (std::mem::take(&mut self.pastes), std::mem::take(&mut self.picture_pastes))
    }
    /// Ask for the input method: `Some` turns it on with the cursor cell, `None` turns it off. Asked again with
    /// the same answer it changes nothing; the window acts only on a change.
    pub fn ime(&mut self, area: Option<ImeArea>) {
        self.ime = Some(area);
    }
    /// The latest answer given since the last take (`None`: the content did not say anything).
    pub fn take_ime(&mut self) -> Option<Option<ImeArea>> {
        self.ime.take()
    }
    /// The texts copied (the other asks stay).
    #[cfg(test)]
    pub fn take_copies(&mut self) -> Vec<(Board, String)> {
        let (texts, rest): (Vec<_>, Vec<_>) = std::mem::take(&mut self.copies).into_iter().partition(|a| matches!(a, CopyAsk::Text(..)));
        self.copies = rest;
        texts.into_iter().filter_map(|a| match a { CopyAsk::Text(board, text) => Some((board, text)), _ => None }).collect()
    }
    #[cfg(test)]
    pub fn take_pastes(&mut self) -> Vec<Board> {
        std::mem::take(&mut self.pastes).into_iter().map(|a| a.board).collect()
    }
    /// The pixels already drawn in `region` move `dy` px down (up when negative) in the window's picture before the marks
    /// are drawn: a scroll moved only its content. What was marked before in this pass is stale where it lands too, so it
    /// is marked there; two shifts of one region add up, of two regions both are drawn whole instead (`Shift::Whole`).
    pub fn shift(&mut self, region: Rect, dy: i32) {
        let carried: Vec<Rect> = self.marks.iter().map(|m| m.intersect(region).down(dy).intersect(region)).filter(|r| !r.empty()).collect();
        for r in carried { self.mark(r); }
        // kept merged and bounded: many shifts in one pass (a batch of wheel events) do not double the marks each time
        let all = Rect::new(-(1 << 29), -(1 << 29), 1 << 29, 1 << 29);
        self.marks = merge_damage(std::mem::take(&mut self.marks), all);
        self.shift = match self.shift {
            Shift::None => Shift::Move(region, dy),
            Shift::Move(was, d) if was == region => Shift::Move(region, d + dy),
            Shift::Move(was, _) => { self.mark(was); self.mark(region); Shift::Whole }
            Shift::Whole => { self.mark(region); Shift::Whole }
        };
    }
    /// The shift asked in this pass (taken with the marks: read it before `take_marks`).
    pub fn take_shift(&mut self) -> Option<(Rect, i32)> {
        match std::mem::replace(&mut self.shift, Shift::None) { Shift::Move(region, dy) => Some((region, dy)), _ => None }
    }
    pub fn take_marks(&mut self, bounds: Rect) -> Vec<Rect> {
        merge_damage(std::mem::take(&mut self.marks), bounds)
    }
    pub fn take_deadline(&mut self) -> Option<Instant> {
        self.deadline.take()
    }
    pub fn take_hand_over(&mut self) -> Option<HandOverAsk> {
        self.hand_over.take()
    }
    pub fn take_quit(&mut self) -> bool {
        std::mem::take(&mut self.quit)
    }
    /// The owner typed into the area (device px of the canvas): hide the pointer if it stands over the area. The
    /// window shows it again on the pointer's next move, press or wheel step (the terminal's mouse autohide).
    pub fn hide_pointer(&mut self, area: Rect) {
        self.hide_pointer = Some(area);
    }
    pub fn take_hide_pointer(&mut self) -> Option<Rect> {
        self.hide_pointer.take()
    }
    /// The pointer's shape over what lies under it now (said on a pointer event). The window gives it to the compositor
    /// only when it differs from the shape shown; said again, it changes nothing.
    pub fn cursor(&mut self, cursor: rustam_tree::Cursor) {
        self.cursor = Some(cursor);
    }
    pub fn take_cursor(&mut self) -> Option<rustam_tree::Cursor> {
        self.cursor.take()
    }
    /// The window sizes itself to `size` (logical points), as a drag of its edge would (the script's `resize W H`): a
    /// window the compositor does not hold at a size of its own (maximized, tiled) takes it at its next commit.
    pub fn resize(&mut self, size: Size) {
        self.resize = Some(size);
    }
    pub fn take_resize(&mut self) -> Option<Size> {
        self.resize.take()
    }
}

/// The byte order of every canvas, stated here once: premultiplied B, G, R, A, which is `wl_shm` ARGB8888 read as
/// little-endian bytes, the format of the window's buffers (`wl::present`), so the picture goes into them as it is.
/// Colours and pictures come in R, G, B, A (the content's colours, tiny-skia's `Pixmap`: badges, icons, glyphs; the
/// terminal's picture; films). Each is put in this order by `canvas_px` or `rgba_row_to_canvas`, in the pass that
/// brings it into the canvas. The swap of red and blue is its own inverse: `canvas_px` also reads a canvas pixel back
/// as R, G, B, A.
pub fn canvas_px([r, g, b, a]: [u8; 4]) -> [u8; 4] {
    [b, g, r, a]
}
/// A row of R G B A pixels written into a canvas row of the same length in the canvas's order (`canvas_px`), each
/// pixel read as one `u32` with red and blue swapped.
pub fn rgba_row_to_canvas(dst: &mut [u8], src: &[u8]) {
    let (spx, _) = src.as_chunks::<4>();
    let (dpx, _) = dst.as_chunks_mut::<4>();
    for (s, d) in spx.iter().zip(dpx) {
        let v = u32::from_le_bytes(*s);
        *d = ((v & 0xFF00_FF00) | ((v >> 16) & 0xFF) | ((v & 0xFF) << 16)).to_le_bytes();
    }
}

/// The pixels a canvas draws into: the canvas's order (`canvas_px`: premultiplied B, G, R, A), rows of `w` pixels,
/// `h` rows (`data` holds exactly `w * h * 4` bytes). The window's is the shm buffer it commits next (`wl::present::Frame`).
pub struct Target<'a> {
    pub data: &'a mut [u8],
    pub w: u32,
    pub h: u32,
}

pub struct Canvas<'a> {
    pub(crate) target: Target<'a>,
    pub(crate) text: &'a mut Fonts,
    clip: Rect,
    scale120: u32,
}
impl<'a> Canvas<'a> {
    pub fn new(
        target: Target<'a>,
        text: &'a mut Fonts,
        scale120: u32,
    ) -> Self {
        debug_assert_eq!(target.data.len(), target.w as usize * target.h as usize * 4);
        let clip = Rect::full(Size {
            w: target.w,
            h: target.h,
        });
        Self {
            target,
            text,
            clip,
            scale120,
        }
    }
    pub fn scale120(&self) -> u32 {
        self.scale120
    }
    pub fn clip(&mut self, rect: Rect) {
        self.clip = self.clip.intersect(rect);
    }
    pub fn with_clip(&mut self, rect: Rect, f: impl FnOnce(&mut Self)) {
        let old = self.clip;
        self.clip(rect);
        f(self);
        self.clip = old;
    }
    pub fn fill_rect(&mut self, rect: Rect, color: [u8; 4]) {
        let r = rect.intersect(self.clip);
        if r.empty() {
            return;
        }
        let width = self.target.w as usize;
        fill_rows(self.target.data, width, r, canvas_px(color));
    }
    /// Lay a premultiplied picture (badges, theme icons, the usage ring, thumbnails) over `dst`, inside the clip, its
    /// coverage times `opacity`; scaled to `dst` by the nearest pixel (1:1 when the sizes match). See [`blend_rows`].
    pub fn blend_picture(&mut self, dst: Rect, picture: &Pixmap, opacity: f32) {
        let clip = self.clip;
        let stride = self.target.w as usize;
        blend_rows(self.target.data, stride, clip, dst, picture, opacity);
    }
    pub fn rounded_rect(
        &mut self,
        rect: Rect,
        radius: u32,
        fill: [u8; 4],
        stroke: [u8; 4],
        stroke_width: f32,
    ) {
        let r = rect.intersect(self.clip);
        if r.empty() {
            return;
        }
        let (fill, stroke) = (canvas_px(fill), canvas_px(stroke));
        let width = self.target.w as usize;
        let data = &mut *self.target.data;
        // The edge of each row is worked out pixel by pixel from both ends until the first pixel wholly inside the fill;
        // the pixels between those two are inside too (along a row the distance to the shape only falls, then only
        // rises), and a pixel wholly inside takes the fill as `fill_rect` lays it.
        for y in r.y0..r.y1 {
            let mut lay = |x: i32| {
                let (inside, line) = round_cover(rect, radius, stroke_width, x, y);
                let i = (y as usize * width + x as usize) * 4;
                if inside > 0.0 {
                    blend(&mut data[i..i + 4], covered(fill, inside));
                }
                if line > 0.0 {
                    blend(&mut data[i..i + 4], covered(stroke, line));
                }
                inside == 1.0 && line == 0.0
            };
            let mut x0 = r.x0;
            while x0 < r.x1 && !lay(x0) {
                x0 += 1;
            }
            if x0 == r.x1 {
                continue;
            }
            let mut x1 = r.x1 - 1;
            while x1 > x0 && !lay(x1) {
                x1 -= 1;
            }
            fill_rows(data, width, Rect::new(x0 + 1, y, x1, y + 1), fill);
        }
    }
    /// Put a premultiplied R, G, B, A picture (rows of `src_width` pixels) at `dst`, inside the clip, in the canvas's
    /// order; see [`copy_rows`]. Returns the bytes copied (for `--stats`).
    pub fn copy_block(&mut self, dst: Rect, src: &[u8], src_width: u32) -> usize {
        let clip = self.clip;
        let stride = self.target.w as usize;
        copy_rows(self.target.data, stride, clip, dst, src, src_width)
    }
    pub fn measure_text(&mut self, value: &str, style: &text::TextStyle) -> Size {
        measure_text(self.text, value, style, self.scale120)
    }
    pub fn draw_text(&mut self, x: i32, y: i32, value: &str, style: &text::TextStyle) {
        let mut style = style.clone();
        style.dpr = self.scale120 as f64 / 120.0;
        // The picture of the piece is the engine's, kept from the frames before (`Fonts::drawn`).
        let Some(piece) = self.text.drawn(value, &style) else {
            return;
        };
        let r = Rect::new(x, y, x + piece.width as i32, y + piece.height as i32).intersect(self.clip);
        if r.empty() {
            return;
        }
        // Row by row, only the inked span of each row inside the clip: the piece is kept in the canvas's order.
        let (stride, piece_stride) = (self.target.w as usize * 4, piece.width as usize * 4);
        for py in r.y0..r.y1 {
            let row = (py - y) as usize;
            let (start, end) = piece.ink[row];
            let (x0, x1) = (r.x0.max(x + start as i32), r.x1.min(x + end as i32));
            if x0 >= x1 {
                continue;
            }
            let src = row * piece_stride + (x0 - x) as usize * 4..row * piece_stride + (x1 - x) as usize * 4;
            let dst = py as usize * stride + x0 as usize * 4..py as usize * stride + x1 as usize * 4;
            over_row(&mut self.target.data[dst], &piece.pixels[src]);
        }
    }
}

/// The window draws straight into the shm buffer it commits, over what that buffer held (`wl::present`): the content
/// must paint every pixel of the damage it is given. Test aid: `picture` (`size`) has `damage` painted with two
/// different stamps and `draw` is run over each; the two results must be equal, so nothing in the damage shows what
/// lay under it (a stamp, or a picture blended over it). `picture` becomes the result. `what` names the pass.
#[cfg(test)]
pub(crate) fn draw_over_stamps(picture: &mut Vec<u8>, size: Size, damage: &[Rect], what: &str, mut draw: impl FnMut(Target<'_>)) {
    let stride = size.w as usize * 4;
    let mut out = [[1u8, 2, 3, 4], [0xF0, 0x0F, 0xAA, 0x55]].map(|stamp| {
        let mut data = picture.clone();
        for r in damage.iter().map(|r| r.intersect(Rect::full(size))).filter(|r| !r.empty()) {
            for y in r.y0 as usize..r.y1 as usize {
                data[y * stride + r.x0 as usize * 4..y * stride + r.x1 as usize * 4].as_chunks_mut::<4>().0.fill(stamp);
            }
        }
        draw(Target { data: &mut data, w: size.w, h: size.h });
        data
    });
    if let Some(i) = (0..out[0].len() / 4).find(|i| out[0][i * 4..i * 4 + 4] != out[1][i * 4..i * 4 + 4]) {
        let (x, y) = (i % size.w as usize, i / size.w as usize);
        panic!("{what}: pixel {x},{y} keeps what lay under it ({:?} over one stamp, {:?} over the other)", &out[0][i * 4..i * 4 + 4], &out[1][i * 4..i * 4 + 4]);
    }
    *picture = std::mem::take(&mut out[0]);
}
/// Lay the premultiplied `color` (in the canvas's order) over `r` (inside `data`, rows of `stride` pixels) as [`blend`]
/// lays it on each pixel.
/// `blend` gives the colour itself for alpha 255 and leaves the pixel as it is for alpha 0, so an opaque colour is
/// written into each row by a plain copy and a clear one writes nothing; only a translucent colour is blended.
fn fill_rows(data: &mut [u8], stride: usize, r: Rect, color: [u8; 4]) {
    if r.empty() || color[3] == 0 {
        return;
    }
    let (x0, x1) = (r.x0 as usize * 4, r.x1 as usize * 4);
    for y in r.y0 as usize..r.y1 as usize {
        let row = &mut data[y * stride * 4 + x0..y * stride * 4 + x1];
        let (pixels, _) = row.as_chunks_mut::<4>();
        if color[3] == 255 {
            pixels.fill(color);
        } else {
            pixels.iter_mut().for_each(|px| blend(px, color));
        }
    }
}
/// Copy the part of the picture `src` (rows of `src_width` pixels, premultiplied R, G, B, A) that lands on `dst` ∩
/// `clip` into `data` (rows of `stride` pixels, the canvas's order), row by row with red and blue swapped in the same
/// pass (`rgba_row_to_canvas`). Pixels right of the picture's width and below its end are left as they were. `clip`
/// lies inside `data`. Returns the bytes copied.
fn copy_rows(data: &mut [u8], stride: usize, clip: Rect, dst: Rect, src: &[u8], src_width: u32) -> usize {
    let r = dst.intersect(clip);
    if r.empty() || src_width == 0 {
        return 0;
    }
    let src_width = src_width as usize;
    let sx0 = (r.x0 - dst.x0) as usize;
    // the columns of the picture that land in the rectangle
    let cols = ((r.x1 - r.x0) as usize).min(src_width.saturating_sub(sx0));
    if cols == 0 {
        return 0;
    }
    let mut copied = 0;
    for y in r.y0..r.y1 {
        let si = ((y - dst.y0) as usize * src_width + sx0) * 4;
        let n = cols.min(src.len().saturating_sub(si) / 4);
        if n == 0 {
            break;
        }
        let di = (y as usize * stride + r.x0 as usize) * 4;
        rgba_row_to_canvas(&mut data[di..di + n * 4], &src[si..si + n * 4]);
        copied += n * 4;
    }
    copied
}
pub(crate) fn measure_text(engine: &mut Fonts, value: &str, style: &text::TextStyle, scale120: u32) -> Size {
    let mut style = style.clone();
    style.dpr = scale120 as f64 / 120.0;
    let began = crate::timing::on().then(crate::timing::cpu_ms);
    let (width, height) = engine.extent(value, &style);
    // The journal names a text whose measure alone takes a share of a frame (a face loaded for it, a fallback looked up), and
    // the thread that measured it: the time is that thread's (`cpu_ms`), and the reader's worker measures with an engine of its
    // own (its first measure loads its faces), which is no time of the window's loop.
    if let Some(began) = began && crate::timing::cpu_ms() - began > 1.0 {
        let thread = std::thread::current();
        crate::timing::mark(format_args!("measure cpu {:.2} ms on {}: {:?} ({} {} px{})", crate::timing::cpu_ms() - began, thread.name().unwrap_or("an unnamed thread"), value.chars().take(24).collect::<String>(), style.family, style.size_px, if style.bold { " bold" } else { "" }));
    }
    Size { w: (width * style.dpr).ceil() as u32, h: (height * style.dpr).ceil() as u32 }
}
/// How far the centre of pixel (`x`, `y`) lies outside the rectangle `r` with corners of `radius` (negative: inside),
/// in pixels. Measured from the pixel's centre to the true edge (corner arcs centred `radius` in from the sides), so
/// the shape is symmetric: a square with half its side as the radius is a circle.
fn round_distance(x: i32, y: i32, r: Rect, radius: u32) -> f32 {
    if r.empty() {
        return f32::INFINITY;
    }
    let (w, h) = (r.width() as f32, r.height() as f32);
    let rad = (radius as f32).min(w / 2.0).min(h / 2.0);
    let (cx, cy) = (r.x0 as f32 + w / 2.0, r.y0 as f32 + h / 2.0);
    let qx = (x as f32 + 0.5 - cx).abs() - (w / 2.0 - rad);
    let qy = (y as f32 + 0.5 - cy).abs() - (h / 2.0 - rad);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - rad
}
/// The share of pixel (`x`, `y`) that the fill and the stroke of `rounded_rect` cover (one pixel of soft edge): the
/// fill is the shape less a line of `stroke_width` along its edge, the stroke is that line.
/// The line may be a part of a pixel thick (the old hub's ring is 1.2 px): the fill's edge is the shape's edge moved in
/// by `stroke_width`, which for these concentric rounded rectangles is the shape's distance plus the width.
fn round_cover(rect: Rect, radius: u32, stroke_width: f32, x: i32, y: i32) -> (f32, f32) {
    let distance = round_distance(x, y, rect, radius);
    let outer = (0.5 - distance).clamp(0.0, 1.0);
    if stroke_width <= 0.0 || outer == 0.0 {
        return (outer, 0.0);
    }
    let inside = (0.5 - (distance + stroke_width)).clamp(0.0, outer);
    (inside, outer - inside)
}
fn covered([r, g, b, a]: [u8; 4], share: f32) -> [u8; 4] {
    [r, g, b, (f32::from(a) * share).round() as u8]
}
/// Lay a row of premultiplied pixels over a row of the canvas, both in the canvas's order: `src + dst × (255 − α) / 255`
/// per byte, rounded. A clear pixel (all zero) leaves the canvas as it is and an opaque one replaces it — the sum gives
/// exactly that, so both are taken without the arithmetic.
fn over_row(dst: &mut [u8], src: &[u8]) {
    for (d, s) in dst.as_chunks_mut::<4>().0.iter_mut().zip(src.as_chunks::<4>().0) {
        match s[3] {
            0 => {}
            255 => *d = *s,
            a => {
                let inv = 255 - u16::from(a);
                for c in 0..4 {
                    d[c] = (u16::from(s[c]) + (u16::from(d[c]) * inv + 127) / 255).min(255) as u8;
                }
            }
        }
    }
}
fn blend(dst: &mut [u8], src: [u8; 4]) {
    let a = src[3] as u16;
    let inv = 255 - a;
    for i in 0..3 {
        dst[i] = ((src[i] as u16 * a + dst[i] as u16 * inv + 127) / 255) as u8;
    }
    dst[3] = (a + (dst[3] as u16 * inv + 127) / 255) as u8;
}
/// The blending of [`Canvas::blend_picture`] on the canvas's bytes (`stride` pixels a row), row by row over the part of
/// `dst` inside `clip`: the picture's pixel under each canvas pixel (nearest), taken back from premultiplied, is laid
/// over with its alpha times `opacity`, as `fill_rect` lays a colour; a clear pixel leaves the canvas as it is.
fn blend_rows(data: &mut [u8], stride: usize, clip: Rect, dst: Rect, picture: &Pixmap, opacity: f32) {
    let r = dst.intersect(clip);
    if r.empty() {
        return;
    }
    let (pw, ph) = (picture.width() as usize, picture.height() as usize);
    let (w, h) = (dst.width() as usize, dst.height() as usize);
    let opacity = opacity.clamp(0.0, 1.0);
    let pixels = picture.pixels();
    for y in r.y0..r.y1 {
        let row = ((y - dst.y0) as usize * ph / h) * pw;
        let di = y as usize * stride;
        for x in r.x0..r.x1 {
            let p = pixels[row + (x - dst.x0) as usize * pw / w].demultiply();
            if p.alpha() == 0 {
                continue;
            }
            let i = (di + x as usize) * 4;
            blend(&mut data[i..i + 4], canvas_px([p.red(), p.green(), p.blue(), (f32::from(p.alpha()) * opacity).round() as u8]));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    /// A rectangle less another is the pixels of the first not in the second, counted once: checked pixel by pixel
    /// against every placement of the cut (inside, across each side, around, apart, empty).
    #[test]
    fn a_rectangle_minus_another_is_its_pixels_outside_counted_once() {
        let a = Rect::new(2, 3, 9, 8);
        let cuts = [
            Rect::new(4, 4, 6, 6), Rect::new(0, 0, 5, 20), Rect::new(7, 0, 20, 20), Rect::new(0, 0, 20, 5),
            Rect::new(0, 6, 20, 20), Rect::new(0, 0, 20, 20), Rect::new(20, 20, 30, 30), Rect::new(5, 5, 5, 9),
        ];
        let inside = |r: Rect, x: i32, y: i32| x >= r.x0 && x < r.x1 && y >= r.y0 && y < r.y1;
        let area_outside = |rects: &[Rect], cut: &[Rect]| outside(rects, cut).iter().map(|r| r.area()).sum::<u64>();
        for cut in cuts {
            let parts: Vec<Rect> = a.minus(cut).collect();
            for y in 0..12 {
                for x in 0..12 {
                    let want = inside(a, x, y) && (cut.empty() || !inside(cut, x, y));
                    let n = parts.iter().filter(|p| inside(**p, x, y)).count();
                    assert_eq!(n, usize::from(want), "{cut:?} at ({x},{y})");
                }
            }
            assert_eq!(area_outside(&[a], &[cut]), parts.iter().map(|p| p.area()).sum::<u64>());
        }
        // two cuts that overlap each other take their union away once
        assert_eq!(area_outside(&[a], &[Rect::new(0, 0, 6, 20), Rect::new(4, 0, 7, 20)]), 2 * 5);
        assert_eq!(area_outside(&[a, Rect::new(20, 0, 22, 2)], &[]), 35 + 4);
    }
    /// The stamp check of `draw_over_stamps` finds a pixel of the damage left as it was and one blended over what lay
    /// under it; a draw that paints the damage whole passes and becomes the picture.
    #[test]
    fn the_stamp_check_catches_a_pixel_the_draw_leaves_or_blends() {
        let size = Size { w: 6, h: 5 };
        let damage = [Rect::new(1, 1, 5, 4)];
        let mut picture = vec![0u8; 6 * 5 * 4];
        draw_over_stamps(&mut picture, size, &damage, "whole", |t| fill_rows(t.data, 6, damage[0], [9, 9, 9, 255]));
        assert!(picture.as_chunks::<4>().0.iter().filter(|p| **p == [9, 9, 9, 255]).count() == 12);
        for (what, color, hole) in [("a hole", [9, 9, 9, 255], true), ("a blend", [9, 9, 9, 128], false)] {
            let caught = std::panic::catch_unwind(|| {
                draw_over_stamps(&mut vec![0u8; 6 * 5 * 4], size, &damage, what, |t| {
                    fill_rows(t.data, 6, if hole { Rect::new(1, 1, 5, 3) } else { damage[0] }, color)
                })
            });
            assert!(caught.is_err(), "{what} is caught");
        }
    }
    /// The block lands shifted by its rectangle, is cut by the clip and by the canvas, comes in as R, G, B, A and lands
    /// with red and blue swapped (the canvas's order) and nothing else changed, and leaves what lies right of a
    /// narrower picture and below a shorter one untouched.
    #[test]
    fn a_block_is_copied_row_by_row_shifted_clipped_and_put_in_the_canvas_order() {
        let (stride, h) = (8usize, 6usize);
        let px = |x: usize, y: usize| [x as u8 * 10 + 1, y as u8 * 10 + 2, 200, 255 - x as u8];
        // where pixel (x, y) of the picture lands: the same bytes, red and blue swapped
        let put = |x: usize, y: usize| {
            let [r, g, b, a] = px(x, y);
            [b, g, r, a]
        };
        // a 3x3 picture: pixel (x, y) is px(x, y)
        let src: Vec<u8> = (0..3).flat_map(|y| (0..3).flat_map(move |x| px(x, y))).collect();
        let at = |data: &[u8], x: usize, y: usize| <[u8; 4]>::try_from(&data[(y * stride + x) * 4..][..4]).unwrap();
        let empty = [7u8; 4];
        let fresh = || empty.repeat(stride * h);
        let full = Rect::full(Size { w: stride as u32, h: h as u32 });

        // shifted to (2, 1), whole
        let mut data = fresh();
        copy_rows(&mut data, stride, full, Rect::new(2, 1, 5, 4), &src, 3);
        for y in 0..h {
            for x in 0..stride {
                let inside = (2..5).contains(&x) && (1..4).contains(&y);
                assert_eq!(at(&data, x, y), if inside { put(x - 2, y - 1) } else { empty }, "{x},{y}");
            }
        }
        // the clip cuts the left column and the top row: the rest stays where it was, from the right source pixels
        let mut data = fresh();
        copy_rows(&mut data, stride, Rect::new(3, 2, 8, 6), Rect::new(2, 1, 5, 4), &src, 3);
        for y in 0..h {
            for x in 0..stride {
                let inside = (3..5).contains(&x) && (2..4).contains(&y);
                assert_eq!(at(&data, x, y), if inside { put(x - 2, y - 1) } else { empty }, "clipped {x},{y}");
            }
        }
        // the rectangle is wider than the picture and runs past its end; a cut-short last row is copied as far as it goes
        let mut data = fresh();
        copy_rows(&mut data, stride, full, Rect::new(6, 4, 8, 6), &src[..(3 + 1) * 4], 3);
        assert_eq!((at(&data, 6, 4), at(&data, 7, 4)), (put(0, 0), put(1, 0)));
        assert_eq!((at(&data, 6, 5), at(&data, 7, 5)), (put(0, 1), empty), "the source ends after one pixel of row 1");
        let mut data = fresh();
        copy_rows(&mut data, stride, full, Rect::new(0, 0, 8, 6), &src, 3);
        assert_eq!((at(&data, 2, 2), at(&data, 3, 0), at(&data, 0, 3)), (put(2, 2), empty, empty));
        // nothing for an empty intersection or a picture without width
        let mut data = fresh();
        copy_rows(&mut data, stride, Rect::new(0, 0, 2, 2), Rect::new(4, 4, 7, 7), &src, 3);
        copy_rows(&mut data, stride, full, Rect::new(0, 0, 3, 3), &src, 0);
        assert!(data == fresh());
    }
    /// A fill gives every pixel of the rectangle exactly the bytes `blend` gives it, for an opaque, a clear and a
    /// translucent colour over any background, and leaves the pixels outside the rectangle as they were.
    #[test]
    fn a_fill_gives_each_pixel_the_bytes_of_a_blend_and_touches_nothing_outside() {
        let (stride, h) = (9usize, 5usize);
        // every byte value turns up as a background channel somewhere
        let background: Vec<u8> = (0..stride * h * 4).map(|i| (i * 37 % 256) as u8).collect();
        let r = Rect::new(2, 1, 7, 4);
        for color in [[200, 10, 30, 255], [0, 0, 0, 255], [9, 8, 7, 0], [255, 255, 255, 0], [60, 40, 20, 128], [1, 2, 3, 4]] {
            let mut data = background.clone();
            fill_rows(&mut data, stride, r, color);
            for y in 0..h {
                for x in 0..stride {
                    let i = (y * stride + x) * 4;
                    let mut want = <[u8; 4]>::try_from(&background[i..i + 4]).unwrap();
                    if (2..7).contains(&x) && (1..4).contains(&y) {
                        blend(&mut want, color);
                    }
                    assert_eq!(data[i..i + 4], want, "{color:?} at {x},{y}");
                }
            }
        }
        let mut data = background.clone();
        fill_rows(&mut data, stride, Rect::new(3, 3, 3, 5), [1, 2, 3, 255]);
        assert!(data == background, "an empty rectangle writes nothing");
    }
    #[test]
    fn merge_overlapping_nested_empty() {
        let b = Rect::new(0, 0, 100, 100);
        assert_eq!(
            merge_damage([Rect::new(2, 2, 10, 10), Rect::new(5, 5, 15, 15)], b),
            vec![Rect::new(2, 2, 15, 15)]
        );
        assert_eq!(
            merge_damage([Rect::new(0, 0, 20, 20), Rect::new(3, 3, 5, 5)], b),
            vec![Rect::new(0, 0, 20, 20)]
        );
        assert!(merge_damage([Rect::new(4, 4, 4, 10)], b).is_empty());
    }
    /// The strip a 4 px scroll uncovers at the top of a list and its bar's column along the side touch, and stay two: their
    /// box was the whole list, drawn for every move. Two halves of one band that touch are still one.
    #[test]
    fn a_strip_and_a_column_that_touch_stay_two() {
        let b = Rect::new(0, 0, 1100, 740);
        let (strip, column) = (Rect::new(0, 40, 168, 44), Rect::new(168, 40, 180, 740));
        assert_eq!(merge_damage([strip, column], b), vec![strip, column]);
        // and the row whose hover moved, across the list and over the column: what is drawn is what was marked
        let row = Rect::new(0, 300, 180, 366);
        let set = merge_damage([strip, column, row], b);
        let area: u64 = set.iter().map(|r| r.area()).sum();
        assert_eq!(area, strip.area() + column.area() + row.area() - row.intersect(column).area(), "{set:?}");
        for m in [strip, column, row] {
            assert_eq!(set.iter().map(|r| r.intersect(m).area()).sum::<u64>(), m.area(), "{m:?} is covered");
        }
        for (i, a) in set.iter().enumerate() { assert!(set[i + 1..].iter().all(|o| !a.overlaps(*o))); }
        assert_eq!(merge_damage([Rect::new(0, 0, 50, 10), Rect::new(50, 0, 100, 10)], b), vec![Rect::new(0, 0, 100, 10)]);
    }
    /// A 10 px square with a radius of 5 and a 1 px stroke (the dormant tab's ring): its corners are empty, the middle
    /// of each side is the line, the centre is the fill; drawn as a whole it is round and the same on all four sides.
    #[test]
    fn a_small_stroked_circle_is_round_not_square() {
        let rect = Rect::new(20, 30, 30, 40);
        let at = |x: i32, y: i32| round_cover(rect, 5, 1.0, 20 + x, 30 + y);
        for (x, y) in [(0, 0), (9, 0), (0, 9), (9, 9), (1, 0), (0, 1), (8, 9)] {
            assert_eq!(at(x, y), (0.0, 0.0), "corner pixel {x},{y} is outside the circle");
        }
        for (x, y) in [(0, 4), (0, 5), (9, 4), (4, 0), (5, 9)] {
            assert!(at(x, y).1 > 0.6 && at(x, y).0 < 0.1, "{x},{y} is on the line: {:?}", at(x, y));
        }
        assert_eq!(at(4, 4), (1.0, 0.0), "the centre is fill");
        for i in 0..10 {
            for j in 0..10 {
                let a = at(i, j);
                for b in [at(9 - i, j), at(i, 9 - j), at(j, i)] {
                    assert!((a.0 - b.0).abs() < 1e-4 && (a.1 - b.1).abs() < 1e-4, "{i},{j}: {a:?} vs {b:?}");
                }
            }
        }
        // A plain rectangle keeps its hard edges.
        assert_eq!(round_cover(rect, 0, 0.0, 20, 30), (1.0, 0.0));
        assert_eq!(round_cover(rect, 0, 0.0, 30, 30), (0.0, 0.0));
        // The old hub's ring of 1.2 px: a fifth of a pixel more of line inward than the 1 px ring, the same outside.
        let (thin, ring) = (at(1, 4), round_cover(rect, 5, 1.2, 21, 34));
        assert!(ring.1 - thin.1 > 0.15 && ring.1 - thin.1 < 0.25, "{thin:?} vs {ring:?}");
        assert_eq!(round_cover(rect, 5, 1.2, 20, 34).1, at(0, 4).1);
    }
    #[test]
    fn adjacent_edges_have_no_gaps() {
        for scale in [120, 168, 240] {
            let a = logical_span_px(0, 234, scale);
            let b = logical_span_px(234, 407, scale);
            let c = logical_span_px(407, 1405, scale);
            assert_eq!(a.1, b.0);
            assert_eq!(b.1, c.0);
            assert_eq!(c.1, device_size(Size { w: 1405, h: 942 }, scale).w);
        }
    }
    /// The buffer of a toplevel at a fractional scale: logical size × scale, rounded halfway away from zero
    /// (`wp_fractional_scale_v1`), not up: 1101 points at 1.4 are 1541.4 → 1541 pixels (rounding up gave 1542 and the
    /// compositor resampled the whole window). And the one rule of the tree and the window.
    #[test]
    fn the_buffer_size_is_the_protocols_rounding_and_the_trees() {
        assert_eq!(edge_px(1101, 168), 1541);
        assert_eq!(edge_px(1102, 168), 1543, "1542.8 → 1543");
        assert_eq!(edge_px(5, 132), 6, "5.5 → 6: half away from zero");
        assert_eq!(edge_px(1100, 168), 1540);
        assert_eq!(device_size(Size { w: 1101, h: 740 }, 168), Size { w: 1541, h: 1036 });
        for scale in [120, 132, 144, 150, 168, 180, 210, 240, 300] {
            for logical in 0..3000u32 {
                assert_eq!(edge_px(logical, scale) as i32, rustam_tree::logical_px(logical as f32, scale), "{logical} at {scale}");
            }
        }
    }
    /// A damage set never grows past `MAX_DAMAGE` (before, the window's pending set grew by every mark while it waited
    /// for a frame signal, minimized for hours with a session printing) and still covers every marked pixel.
    #[test]
    fn the_damage_set_is_bounded_and_covers_all_marks() {
        let bounds = Rect::new(0, 0, 2000, 1400);
        // ten thousand small marks that touch none of each other, as a terminal's rows and a dot give
        let marks: Vec<Rect> = (0..10_000).map(|i| {
            let (x, y) = ((i % 100) * 20, (i / 100 % 70) * 20);
            Rect::new(x, y, x + 5, y + 5)
        }).collect();
        let mut pending = Vec::new();
        for chunk in marks.chunks(7) {
            pending = merge_damage(pending.into_iter().chain(chunk.iter().copied()), bounds);
            assert!(pending.len() <= MAX_DAMAGE, "{}", pending.len());
        }
        for m in &marks {
            assert!(pending.iter().any(|r| r.intersect(*m) == *m), "{m:?} is covered");
        }
        for (i, a) in pending.iter().enumerate() {
            assert!(pending[i + 1..].iter().all(|b| !a.overlaps(*b)), "the kept rectangles overlap none of each other");
        }
        // two areas far apart stay two
        let two = merge_damage([Rect::new(0, 0, 10, 10), Rect::new(1900, 1300, 1910, 1310)], bounds);
        assert_eq!(two.len(), 2);
    }
    /// A picture is laid over the canvas as the painter laid it pixel by pixel before (each pixel taken back from
    /// premultiplied, `fill_rect` of one pixel with its alpha times the opacity): the same bytes, 1:1 and scaled by the
    /// nearest pixel, cut by the clip, clear pixels leaving the canvas untouched.
    #[test]
    fn a_picture_is_blended_row_by_row_as_one_pixel_fills_laid_it() {
        let (cw, ch) = (24usize, 20usize);
        let canvas: Vec<u8> = (0..cw * ch * 4).map(|i| (i * 37 % 251) as u8).collect();
        let mut picture = Pixmap::new(7, 5).unwrap();
        for (i, px) in picture.data_mut().as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let a = [0usize, 255, 128, 3, 200][i % 5];
            let c = |k: usize| ((i * k) % 256 * a / 255) as u8;
            *px = [c(53), c(91), c(17), a as u8];
        }
        let clip = Rect::new(3, 2, 20, 15);
        for (dst, opacity) in [(Rect::new(1, 1, 8, 6), 1.0), (Rect::new(5, 4, 19, 19), 0.6), (Rect::new(-2, -1, 4, 3), 0.3)] {
            let mut want = canvas.clone();
            let (w, h) = (dst.width(), dst.height());
            for y in 0..h {
                for x in 0..w {
                    let (sx, sy) = ((x as u32 * picture.width()) / w as u32, (y as u32 * picture.height()) / h as u32);
                    let Some(p) = picture.pixel(sx, sy).map(|p| p.demultiply()).filter(|p| p.alpha() > 0) else { continue };
                    let px = Rect::new(dst.x0 + x, dst.y0 + y, dst.x0 + x + 1, dst.y0 + y + 1).intersect(clip);
                    if px.empty() { continue; }
                    let i = (px.y0 as usize * cw + px.x0 as usize) * 4;
                    // the canvas keeps B, G, R, A
                    blend(&mut want[i..i + 4], [p.blue(), p.green(), p.red(), (f32::from(p.alpha()) * opacity).round() as u8]);
                }
            }
            let mut got = canvas.clone();
            blend_rows(&mut got, cw, clip, dst, &picture, opacity);
            assert_eq!(got, want, "{dst:?} at {opacity}");
            assert_ne!(got, canvas, "{dst:?}: something was laid");
        }
    }
    /// A background whose red and blue differ everywhere, as R, G, B, A (`old`) and as the canvas holds it.
    fn coloured_background(w: usize, h: usize) -> (Vec<u8>, Vec<u8>) {
        let old: Vec<u8> = (0..w * h).flat_map(|i| [(i * 7 % 200) as u8 + 40, (i * 13 % 256) as u8, (i * 3 % 30) as u8, 255]).collect();
        let canvas = old.as_chunks::<4>().0.iter().flat_map(|p| canvas_px(*p)).collect();
        (old, canvas)
    }
    /// The canvas's bytes are what a canvas of R, G, B, A would hold, with red and blue swapped.
    fn swapped(old: &[u8]) -> Vec<u8> {
        old.as_chunks::<4>().0.iter().flat_map(|p| [p[2], p[1], p[0], p[3]]).collect()
    }
    /// Coloured text and an emoji laid over a coloured background: every pixel is the R, G, B, A sum of the glyph
    /// picture and the background under it, with red and blue swapped.
    #[test]
    fn a_coloured_glyph_and_an_emoji_land_as_the_rgba_blend_with_red_and_blue_swapped() {
        let Ok(mut fonts) = Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let style = text::TextStyle { family: "DejaVu Sans".into(), size_px: 18.0, colour: [230, 60, 20, 255], tabular_figures: false, bold: false, italic: false, dpr: 1.0, opacity: 1.0 };
        let glyphs = lands_as_the_rgba_blend(&mut fonts, "Ab\u{1F600}", &style, None);
        assert!(glyphs.data().as_chunks::<4>().0.iter().any(|p| p[3] > 0 && p[0] != p[2]), "the glyphs have colour");
    }
    /// The kept pieces are laid row by row over their inked spans (`over_row`): bold monospace text in a translucent
    /// colour over a selection's ground, small text cut by a clip through its middle, and text in a dimmed row land on the
    /// same bytes as the pixel-by-pixel blend of the engine's picture — the first time and again from the kept piece.
    #[test]
    fn kept_pieces_land_on_the_same_bytes_as_the_pixel_blend() {
        let Ok(mut fonts) = Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let mono = text::TextStyle { family: "DejaVu Sans Mono".into(), size_px: 15.0, colour: [255, 255, 255, 200], tabular_figures: false, bold: true, italic: false, dpr: 1.0, opacity: 1.0 };
        lands_as_the_rgba_blend(&mut fonts, "fn main() { x }", &mono, None);
        let small = text::TextStyle { family: "DejaVu Sans".into(), size_px: 11.0, colour: [40, 200, 120, 255], tabular_figures: true, bold: false, italic: false, dpr: 1.0, opacity: 1.0 };
        lands_as_the_rgba_blend(&mut fonts, "12:34 · Session", &small, Some(Rect::new(9, 6, 40, 11)));
        let dimmed = text::TextStyle { opacity: 0.45, ..small.clone() };
        lands_as_the_rgba_blend(&mut fonts, "12:34 · Session", &dimmed, None);
    }
    /// Draw `value` in `style` at (3, 2) of a coloured canvas, inside `clip` (else the whole canvas), twice (made, then
    /// kept); each time every pixel must be the R, G, B, A blend of the engine's picture with red and blue swapped.
    /// Returns the engine's picture.
    fn lands_as_the_rgba_blend(fonts: &mut Fonts, value: &str, style: &text::TextStyle, clip: Option<Rect>) -> Pixmap {
        let (cw, ch) = (180usize, 30usize);
        let (x, y) = (3, 2);
        let clip = clip.unwrap_or(Rect::full(Size { w: cw as u32, h: ch as u32 }));
        // the glyph picture as `draw_text` makes it at scale 1
        let run = fonts.shape(value, style);
        let (w, h) = ((run.width.ceil() as u32 + 2) as usize, (run.height.ceil() as u32 + 2) as usize);
        let mut glyphs = Pixmap::new(w as u32, h as u32).unwrap();
        fonts.draw(&mut glyphs, &run, style);
        let g = glyphs.data();
        let (mut old, background) = coloured_background(cw, ch);
        // the R, G, B, A blend, as the canvas did it before it kept B, G, R, A
        for py in 0..h.min(ch - y) {
            for px in 0..w.min(cw - x) {
                if !(clip.x0..clip.x1).contains(&((px + x) as i32)) || !(clip.y0..clip.y1).contains(&((py + y) as i32)) { continue; }
                let (si, di) = ((py * w + px) * 4, ((py + y) * cw + px + x) * 4);
                let inv = 255 - u16::from(g[si + 3]);
                for c in 0..4 {
                    old[di + c] = (u16::from(g[si + c]) + (u16::from(old[di + c]) * inv + 127) / 255).min(255) as u8;
                }
            }
        }
        for pass in ["made", "kept"] {
            let mut data = background.clone();
            let mut canvas = Canvas::new(Target { data: &mut data, w: cw as u32, h: ch as u32 }, fonts, 120);
            canvas.clip(clip);
            canvas.draw_text(x as i32, y as i32, value, style);
            assert!(data == swapped(&old), "{value:?} ({pass}): the text's bytes are the R, G, B, A ones with red and blue swapped");
            assert!(data != background, "{value:?}: something was drawn");
        }
        glyphs
    }
    /// A translucent fill and a rounded rectangle with a stroke over a coloured background: the bytes a canvas of R, G,
    /// B, A got from `blend`, with red and blue swapped.
    #[test]
    fn a_translucent_fill_and_a_rounded_rectangle_land_as_the_rgba_blend_with_red_and_blue_swapped() {
        let (cw, ch) = (16usize, 12usize);
        let Ok(mut fonts) = Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let (fill, round, stroke) = ([60u8, 40, 20, 128], [200u8, 30, 90, 200], [10u8, 120, 240, 255]);
        let (r, rr) = (Rect::new(2, 1, 11, 9), Rect::new(4, 3, 15, 12));
        let (mut old, mut data) = coloured_background(cw, ch);
        for y in 0..ch {
            for x in 0..cw {
                let i = (y * cw + x) * 4;
                if (2..11).contains(&x) && (1..9).contains(&y) {
                    blend(&mut old[i..i + 4], fill);
                }
                let (inside, line) = round_cover(rr, 4, 1.5, x as i32, y as i32);
                if inside > 0.0 {
                    blend(&mut old[i..i + 4], covered(round, inside));
                }
                if line > 0.0 {
                    blend(&mut old[i..i + 4], covered(stroke, line));
                }
            }
        }
        let mut canvas = Canvas::new(Target { data: &mut data, w: cw as u32, h: ch as u32 }, &mut fonts, 120);
        canvas.fill_rect(r, fill);
        canvas.rounded_rect(rr, 4, round, stroke, 1.5);
        assert!(data == swapped(&old), "the fills' bytes are the R, G, B, A ones with red and blue swapped");
    }
    /// A rounded rectangle fills the inside of each row at once (`fill_rows`) and works out only its edges pixel by
    /// pixel: the bytes are those of the pixel-by-pixel blend for any radius, stroke, colour and clip.
    #[test]
    fn a_rounded_rectangle_lands_on_the_bytes_of_the_pixel_by_pixel_blend() {
        let (cw, ch) = (64usize, 40usize);
        let Ok(mut fonts) = Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        let shapes = [Rect::new(2, 2, 60, 38), Rect::new(-5, 10, 30, 30), Rect::new(10, 5, 13, 35), Rect::new(20, 20, 21, 21)];
        let clips = [Rect::full(Size { w: cw as u32, h: ch as u32 }), Rect::new(7, 4, 41, 23)];
        for shape in shapes { for radius in [0, 1, 4, 12, 40] { for stroke_width in [0.0, 1.0, 1.2, 3.0] { for clip in clips {
            for (fill, stroke) in [([200u8, 30, 90, 255], [10u8, 120, 240, 255]), ([60, 40, 20, 128], [0, 0, 0, 0]), ([0, 0, 0, 0], [250, 250, 250, 90])] {
                let (_, mut want) = coloured_background(cw, ch);
                let mut got = want.clone();
                let r = shape.intersect(clip);
                for y in r.y0..r.y1 {
                    for x in r.x0..r.x1 {
                        let (inside, line) = round_cover(shape, radius, stroke_width, x, y);
                        let i = (y as usize * cw + x as usize) * 4;
                        if inside > 0.0 { blend(&mut want[i..i + 4], covered(canvas_px(fill), inside)); }
                        if line > 0.0 { blend(&mut want[i..i + 4], covered(canvas_px(stroke), line)); }
                    }
                }
                let mut canvas = Canvas::new(Target { data: &mut got, w: cw as u32, h: ch as u32 }, &mut fonts, 120);
                canvas.clip(clip);
                canvas.rounded_rect(shape, radius, fill, stroke, stroke_width);
                assert!(got == want, "{shape:?} radius {radius} stroke {stroke_width} clip {clip:?} {fill:?}/{stroke:?}");
            }
        } } } }
    }
}
