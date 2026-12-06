//! The terminal node: one view of a rustam session, with its own core for drawing and input modes.
//!
//! Wake-up sources: the session socket (bytes land in `inbox`, `wake` sorts them out), the frame signal
//! (`tick`), the one-shot end of a synchronized-output block (`timer`), and the window's own events.

mod behave;
mod image;
mod input;
// Called by the card of an ended session (another section); until it is wired the items are unused.
pub mod last_screen;
pub(crate) mod open;
pub(crate) mod palette;
mod scrollbar;
mod state;
mod touch;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_bar;
#[cfg(test)]
mod tests_input;
#[cfg(test)]
mod tests_menu;

use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
use std::rc::Rc;
use std::time::Instant;

use calloop::LoopHandle;
use rustam_client::conn::{Conn, ConnEvent, ViewHello};
use rustam_glyphs::{FontSpec, Glyphs};
use rustam_keys::{Modes, MouseEvent, MouseKind, MouseMode, Mods, encode_key, encode_mouse, encode_paste};
use rustam_proto::{Focus, ProgramState, Resize, frame::Message};
use rustam_term::TermCore;

use crate::app::{Canvas, Content, Cx, ImeArea, Rect, Size, device_size, edge_px};
use crate::panel_render::text::TextStyle;
use crate::wl::Win;
use crate::wl::input::{InputEvent, Modifiers};
use crate::wl::keys::key_event;
use image::{Image, Preedit};
use input::{WheelPlan, button_index, cell_at, wheel_plan};
pub use input::wheel_step_px;
pub use state::{Ev, PaneState, enter_action, next, status_text};
pub use behave::{Ask, MenuAct, PICTURE_UNREADABLE, files_path_text, picture_path_text};
pub use touch::LONG_PRESS;

/// What the owner's config says about a terminal node: the font, the lines of history. A node keeps the look it was
/// made with (a changed config reaches the nodes made after it).
#[derive(Clone, Debug, PartialEq)]
pub struct Look { pub family: String, pub pt: f64, pub scrollback: usize }
impl Default for Look {
    fn default() -> Self {
        Self { family: palette::DEFAULT_FAMILY.into(), pt: palette::DEFAULT_PT, scrollback: 10_000 }
    }
}
const KEY_ENTER: u32 = 0xff0d;
const KEY_KP_ENTER: u32 = 0xff8d;

#[derive(Default)]
struct StatsInner {
    frames: Cell<u64>,
    rows: Cell<u64>,
    shifts: Cell<u64>,
    take_us: Cell<u64>,
    paint_us: Cell<u64>,
    bytes: Cell<u64>,
    /// Bytes of picture rows the node marked for redraw (row ranges × the picture's row bytes).
    marked: Cell<u64>,
    /// Bytes the node copied from its picture into the canvas.
    copied: Cell<u64>,
}

/// Counters for `--stats`; clones share the numbers.
#[derive(Clone, Default)]
pub struct Stats(Rc<StatsInner>);
impl Stats {
    fn bump(&self, cell: &Cell<u64>, n: u64) {
        cell.set(cell.get() + n);
    }
    #[cfg(test)]
    pub fn frames(&self) -> u64 {
        self.0.frames.get()
    }
    #[cfg(test)]
    pub fn rows(&self) -> u64 {
        self.0.rows.get()
    }
    #[cfg(test)]
    pub fn shifts(&self) -> u64 {
        self.0.shifts.get()
    }
    #[cfg(test)]
    pub fn copied(&self) -> u64 {
        self.0.copied.get()
    }
    pub fn print(&self) {
        let s = &self.0;
        println!(
            "term: frames={} rows_painted={} shifts={} take_frame_us={} paint_row_us={} bytes_in={} marked_bytes={} copied_bytes={}",
            s.frames.get(),
            s.rows.get(),
            s.shifts.get(),
            s.take_us.get(),
            s.paint_us.get(),
            s.bytes.get(),
            s.marked.get(),
            s.copied.get()
        );
    }
}

/// Where messages for the session go.
enum Sink {
    Off,
    Conn(Conn<'static, Win>),
    #[cfg(test)]
    Record(Vec<Message>),
}
impl Sink {
    fn connected(&self) -> bool {
        !matches!(self, Self::Off)
    }
    fn send(&mut self, message: Message) -> Result<(), String> {
        match self {
            Self::Off => Ok(()),
            Self::Conn(conn) => conn.send(message),
            #[cfg(test)]
            Self::Record(sent) => {
                sent.push(message);
                Ok(())
            }
        }
    }
}

type Inbox = Rc<RefCell<VecDeque<(u64, ConnEvent)>>>;

/// Input typed before the snapshot ended. A key and a paste are kept as they came, not as bytes: their bytes depend on
/// the modes of the session's screen (bracketed paste, application cursor, the kitty flags), which the node's core
/// knows only when the snapshot has been fed into it.
#[derive(Clone, Debug, PartialEq)]
enum Pending {
    /// Bytes that are the same in every mode.
    Bytes(Vec<u8>),
    Key(rustam_keys::KeyEvent),
    Paste(String),
}

pub struct Pane {
    id: String,
    take: bool,
    stats: Stats,
    glyphs: Glyphs,
    scale120: u32,
    /// The font scale of the chords Ctrl+Shift+plus / minus / Backspace: a factor of the base size, 1 at start.
    font_scale: f64,
    /// The claude of this node takes the redo key (the input-redo plugin).
    redo: bool,
    /// The program of this node is Claude Code, as the window knows it from the tab (`set_claude`): only then is a
    /// `❯` row over a `─` rule its input box, and only then does the node send it the keys of the box (a click's
    /// arrows, a selection's arrows and DEL, the draft's removal). Not known (the `--attach` window): no box.
    claude: bool,
    /// The window around the node shows the end of the program itself (the hub's strip "Session ended"): the node does
    /// not say it again in its status line. The `--attach` window has nothing else to say it.
    end_shown_outside: bool,
    look: Look,
    core: TermCore,
    image: Image,
    rect: Rect,
    state: PaneState,
    /// The last program state the session reported; applied when the snapshot ends.
    program: ProgramState,
    sink: Sink,
    started: bool,
    /// The session is still starting (its tab is shown before systemd and the session answered): the node does not
    /// connect and says nothing over its empty grid; keys wait in `queue`. Set by `hold`, cleared by `release`.
    hold: bool,
    handle: Option<LoopHandle<'static, Win>>,
    inbox: Inbox,
    /// Events of a connection that was dropped carry an older number and are ignored.
    generation: u64,
    queue: Vec<Pending>,
    announced: Option<Resize>,
    /// When the taken frame asked for its tick (`frame_step`); `None` once `tick` came.
    armed: Option<Instant>,
    unconsumed: bool,
    painted: bool,
    focused: bool,
    mods: Modifiers,
    pointer: (f64, f64),
    held: Option<u8>,
    last_cell: Option<(u32, u32)>,
    wheel_acc: f64,
    /// What the input method was last asked for through `Cx::ime` (the window acts only on a change).
    ime_told: Option<ImeArea>,
    /// Selection, chords, clicks of the old hub's terminal (see `behave`).
    local: behave::Local,
    /// The finger and the glide after it (see `touch`).
    touch: touch::Touch,
    /// What the scrollbar shows: the history and the view as of the last frame taken, and the slider's highlight.
    bar: scrollbar::View,
    /// The button (left or middle) that went down on the scrollbar: its release is the bar's too.
    bar_pressed: Option<u32>,
    /// The slider is dragged: where the press was (device px, height) and the view's offset then.
    bar_drag: Option<(f64, usize)>,
    /// The trough is held for paging (Shift+left, middle): towards older lines or not, and when the next page comes.
    bar_repeat: Option<(bool, Instant)>,
    /// The pointer stands over the node: from its enter or move until it leaves.
    pointer_in: bool,
    /// The shape the node last named for the pointer since it came (`sync_pointer_shape`).
    shape_said: Option<rustam_tree::Cursor>,
    /// The last picture of this session's screen that an earlier node of it left (`Leftovers`): shown from the first
    /// frame while the connection and the snapshot are on their way, when the grid it was drawn for is the node's grid.
    kept_screen: Option<Image>,
    /// The snapshot being read off the window's thread (`Loading`), and the core the worker gave back.
    loading: Option<Loading>,
}

/// What a node that goes leaves for the next one (`Pane::leave`): the font with every glyph drawn so far (a new font
/// is a fontconfig match, the faces' load and each glyph rasterized again), and the picture of the session's screen —
/// the screen only, never the history (the history lives in the window only for the session shown).
pub struct Leftovers { pub font: Option<KeptFont>, pub screen: Option<Image> }
/// A font with its glyphs, for the look and the scale it was made at.
pub struct KeptFont { look: Look, scale120: u32, glyphs: Glyphs }
/// How many sessions' last pictures the window keeps (a picture is the screen's pixels, a few MB).
const KEPT_SCREENS: usize = 4;
/// The window's shelf of what its nodes left: one font, and the last pictures of the sessions shown most recently,
/// newest first. The window owns it; a node going puts its leftovers here, the next node takes its session's.
#[derive(Default)]
pub struct Shelf { font: Option<KeptFont>, screens: std::collections::VecDeque<(String, Image)> }
impl Shelf {
    pub fn put(&mut self, session: &str, left: Leftovers) {
        if left.font.is_some() { self.font = left.font; }
        self.screens.retain(|(s, _)| s != session);
        if let Some(screen) = left.screen {
            self.screens.push_front((session.to_string(), screen));
            self.screens.truncate(KEPT_SCREENS);
        }
    }
    /// The font, and the picture of `session` (it leaves the shelf: the node now owns it).
    /// The style changed: the pictures of the sessions were drawn in the old colours and go; the font stays.
    pub fn style_changed(&mut self) { self.screens.clear(); }
    pub fn take(&mut self, session: &str) -> Leftovers {
        let screen = self.screens.iter().position(|(s, _)| s == session).and_then(|at| self.screens.remove(at)).map(|(_, image)| image);
        Leftovers { font: self.font.take(), screen }
    }
}

/// The snapshot of the connection is read into a new core on a worker thread: the history of a session is tens of
/// thousands of lines, and parsing it in the window's thread held the window for the whole of it. The pieces go to
/// the worker as they come; after `SnapshotEnd` the worker hands the core back (`core`) and wakes the loop (`ping`),
/// and the node takes the core in that wake. What the session sends after `SnapshotEnd` waits in `after`, in order.
struct Loading {
    /// `None` once `SnapshotEnd` came: the worker parses what it has and gives the core back.
    pieces: Option<std::sync::mpsc::Sender<Vec<u8>>>,
    core: std::sync::mpsc::Receiver<TermCore>,
    after: Vec<Message>,
    handle: LoopHandle<'static, Win>,
    token: calloop::RegistrationToken,
}
/// The loader's source belongs to it: a load given up (another connection, the node gone) leaves nothing in the loop.
impl Drop for Loading {
    fn drop(&mut self) { self.handle.remove(self.token); }
}

pub(crate) fn glyphs_at(look: &Look, scale120: u32, font_scale: f64) -> Result<Glyphs, String> {
    Glyphs::new(FontSpec { family: look.family.clone(), px: palette::font_px(look.pt, scale120) * font_scale })
}

/// Shift, Control, Caps / Shift Lock, Meta, Alt, Super, Hyper and the ISO level / group keys: pressed alone they type
/// nothing and do not hide the pointer.
fn is_modifier_key(keysym: u32) -> bool {
    (0xffe1..=0xffee).contains(&keysym) || (0xfe01..=0xfe0f).contains(&keysym) || matches!(keysym, 0xff7e | 0xff7f)
}

fn keys_mods(m: &Modifiers) -> Mods {
    Mods { shift: m.shift, ctrl: m.ctrl, alt: m.alt, logo: m.logo, caps_lock: m.caps_lock, num_lock: m.num_lock }
}

impl Pane {
    /// The font scale the tab has now (the chords' factor of the base size, 1 at start): what an ended tab's card draws its
    /// last screen with.
    pub fn font_scale(&self) -> f64 { self.font_scale }
    /// The height of a row, device px, when this node's font is `look`'s at `scale120` and not zoomed: what a new node of
    /// that look would be made with (`glyphs_at`). `None` for another font.
    /// The font and history the node was made with.
    pub fn look(&self) -> &Look { &self.look }
    pub fn row_px(&self, look: &Look, scale120: u32) -> Option<u32> {
        (self.look == *look && self.scale120 == scale120 && self.font_scale == 1.0).then(|| self.glyphs.metrics().cell_h)
    }
    /// `take`: connect with the "take the view" flag. The connection itself starts when the window gives
    /// the node its loop (`attach`) and its first size.
    pub fn new(id: String, take: bool, stats: Stats) -> Result<Self, String> {
        Self::with_look(id, take, stats, Look::default())
    }

    /// The window shows the end of the program itself (see `end_shown_outside`).
    pub fn set_end_shown_outside(&mut self, shown: bool) {
        self.end_shown_outside = shown;
    }

    /// The same with the font and the history of the owner's config.
    pub fn with_look(id: String, take: bool, stats: Stats, look: Look) -> Result<Self, String> {
        Self::with_leftovers(id, take, stats, look, Leftovers { font: None, screen: None })
    }

    /// The same, with what an earlier node left: its font when it is of this look, and this session's last picture.
    pub fn with_leftovers(id: String, take: bool, stats: Stats, look: Look, left: Leftovers) -> Result<Self, String> {
        let (glyphs, scale120) = match left.font.filter(|font| font.look == look) {
            Some(font) => (font.glyphs, font.scale120),
            None => (glyphs_at(&look, 120, 1.0)?, 120),
        };
        let (cols, rows) = (80, 24);
        let image = Image::new(cols, rows, glyphs.metrics());
        Ok(Self {
            id,
            take,
            stats,
            glyphs,
            scale120,
            font_scale: 1.0,
            redo: false,
            claude: false,
            end_shown_outside: false,
            core: TermCore::new(cols, rows, look.scrollback, palette::palette()),
            look,
            image,
            rect: Rect::default(),
            state: PaneState::Connecting,
            program: ProgramState::Running,
            sink: Sink::Off,
            started: false,
            hold: false,
            handle: None,
            inbox: Rc::default(),
            generation: 0,
            queue: Vec::new(),
            announced: None,
            armed: None,
            unconsumed: false,
            painted: false,
            focused: false,
            mods: Modifiers::default(),
            pointer: (0.0, 0.0),
            held: None,
            last_cell: None,
            wheel_acc: 0.0,
            ime_told: None,
            local: behave::Local::default(),
            touch: touch::Touch::default(),
            bar: scrollbar::View::default(),
            bar_pressed: None,
            bar_drag: None,
            bar_repeat: None,
            pointer_in: false,
            shape_said: None,
            kept_screen: left.screen,
            loading: None,
        })
    }

    /// The snapshot that begins goes to a worker with a new core of this node's grid. Without the loop (tests that give
    /// none) or without a thread it is read here, as before.
    fn start_loading(&mut self) {
        let Some(handle) = self.handle.clone() else { return };
        let (cols, rows) = self.core.size();
        let (scrollback, colors) = (self.look.scrollback, palette::palette());
        let (pieces, incoming) = std::sync::mpsc::channel::<Vec<u8>>();
        let (give, core) = std::sync::mpsc::channel::<TermCore>();
        // The ping only wakes the loop: the loop's pass wakes the node (`Content::wake`), which takes the core.
        let Ok((ping, source)) = calloop::ping::make_ping() else { return };
        let Ok(token) = handle.insert_source(source, |(), _, _| {}) else { return };
        let loading = Loading { pieces: Some(pieces), core, after: Vec::new(), handle, token };
        let worker = std::thread::Builder::new().name("rustam-snapshot".into()).spawn(move || {
            let mut core = TermCore::new(cols, rows, scrollback, colors);
            for piece in incoming { core.feed(&piece); }
            if give.send(core).is_ok() { ping.ping(); }
        });
        if worker.is_ok() { self.loading = Some(loading); }
    }

    /// The worker's core of this connection, once its snapshot is read: it becomes the node's core at the node's grid
    /// now, the snapshot ends as it did when read here, and what came after it is taken in its order.
    fn take_loaded(&mut self, cx: &mut Cx) {
        // A load belongs to one connection: a new connection or a state left drops it (`apply`, `reconnect`).
        let Some(loading) = self.loading.as_ref().filter(|l| l.pieces.is_none()) else { return };
        let Ok(core) = loading.core.try_recv() else { return };
        let after = self.loading.take().map(|mut l| std::mem::take(&mut l.after)).unwrap_or_default();
        self.core = core;
        // the worker made it with the palette of the moment the load began: a style that came since is the one drawn
        self.core.set_palette(palette::palette());
        if self.core.size() != (self.image.cols, self.image.rows) { self.core.resize(self.image.cols, self.image.rows); }
        self.core.set_caret_drawn(self.image.preedit.is_some());
        self.core.set_focused(self.focused);
        self.snapshot_end(cx);
        for message in after { self.on_message(message, cx); }
    }

    /// The node goes: what the next one may take. The font is left at the base size only (a zoomed one is this node's
    /// own); the picture only when it shows the session's screen as the connection last had it.
    pub fn leave(self) -> Leftovers {
        let font = (self.font_scale == 1.0).then_some(KeptFont { look: self.look, scale120: self.scale120, glyphs: self.glyphs });
        // Before the snapshot a painted picture is the one this node took from the shelf (or its own from before a reconnect).
        let shows_screen = self.painted && matches!(self.state, PaneState::Connecting | PaneState::Snapshot | PaneState::Live | PaneState::Ended(_));
        let mut image = self.image;
        image.preedit = None;
        Leftovers { font, screen: shows_screen.then_some(image) }
    }

    /// The style changed: the core draws with the new palette (every row is drawn again), the picture kept from before the
    /// node is dropped, and the session is told the new colours (`Colors`, as `ViewHello` gave them at the connection).
    pub fn style_changed(&mut self, cx: &mut Cx) {
        self.core.set_palette(palette::palette());
        self.kept_screen = None;
        if self.sink.connected() { self.send(Message::Colors(rustam_proto::Colors { colors: palette::hello_colors() }), cx); }
        cx.mark(self.rect);
    }

    /// A kept picture drawn for the grid the node has now takes the place of its empty one.
    fn take_kept_screen(&mut self) {
        let Some(kept) = self.kept_screen.take() else { return };
        let same = (kept.cols, kept.rows, kept.cell_w, kept.cell_h) == (self.image.cols, self.image.rows, self.image.cell_w, self.image.cell_h);
        if same && !self.painted {
            let preedit = self.image.preedit.take();
            self.image = kept;
            self.image.preedit = preedit;
            self.painted = true;
        }
    }

    pub fn state(&self) -> &PaneState {
        &self.state
    }

    /// A message as if the session had sent it on this node's connection, sorted out at once.
    #[cfg(test)]
    pub(crate) fn test_receive(&mut self, message: Message, cx: &mut Cx) {
        self.inbox.borrow_mut().push_back((self.generation, ConnEvent::Message(message)));
        self.wake(cx);
    }

    /// The node's rectangle in device pixels of the window canvas. Recomputes the grid from it.
    pub fn set_rect(&mut self, rect: Rect, scale120: u32, cx: &mut Cx) {
        if scale120 != self.scale120 {
            match glyphs_at(&self.look, scale120, self.font_scale) {
                Ok(glyphs) => {
                    self.glyphs = glyphs;
                    self.scale120 = scale120;
                }
                Err(e) => eprintln!("rustam: font at scale {scale120}: {e}"),
            }
        }
        let m = self.glyphs.metrics();
        // The scrollbar stands beside the cells: the columns are counted in what it leaves.
        let cells_w = (rect.width() - scrollbar::width(self.scale120)).max(0) as u32;
        let cols = (cells_w / m.cell_w.max(1)).clamp(2, u32::from(u16::MAX)) as u16;
        let rows = (rect.height() as u32 / m.cell_h.max(1)).clamp(1, u32::from(u16::MAX)) as u16;
        let grid_changed = (cols, rows) != self.core.size() || (m.cell_w, m.cell_h) != (self.image.cell_w, self.image.cell_h);
        self.rect = rect;
        if grid_changed {
            let began = crate::timing::on().then(std::time::Instant::now);
            self.core.resize(cols, rows);
            if let Some(began) = began { crate::timing::mark(format_args!("pane {}: grid {cols}x{rows} {:.2} ms", self.id, began.elapsed().as_secs_f64() * 1000.0)); }
            let preedit = self.image.preedit.take();
            self.image = Image::new(cols, rows, m);
            self.image.preedit = preedit;
            self.painted = false;
            self.unconsumed = true;
        }
        // Only before the snapshot: once the session's screen is in the core, the core's frames are the picture.
        if matches!(self.state, PaneState::Connecting | PaneState::Snapshot) { self.take_kept_screen(); } else { self.kept_screen = None; }
        cx.mark(rect);
        self.ensure_connected(cx);
        self.announce_size(cx);
        self.settle(cx);
    }

    /// The end of every call the window makes into the node: the frame, the input method, the pointer's shape — and
    /// the one place the node learns that its core panicked during the call (`TermCore::take_fault`). The core cannot
    /// call its owner back while the owner is inside it, so it keeps the fault until the owner, at the end of the same
    /// call, takes it; nothing waits or asks for it otherwise. A fault in the second round is taken at the next call.
    fn settle(&mut self, cx: &mut Cx) {
        // the hover mark goes when output, a scroll or a reset put another text under it (`hover_sync`)
        self.hover_sync(false);
        self.mark_box_rows(cx);
        self.frame_step(cx);
        self.sync_ime(cx);
        self.sync_pointer_shape(cx);
        if let Some(reason) = self.core.take_fault() {
            self.core_failed(&reason, cx);
            self.frame_step(cx);
            self.sync_ime(cx);
            self.sync_pointer_shape(cx);
        }
    }

    /// The input box highlight came or went on these rows (`Local::box_marks`): they are drawn again.
    fn mark_box_rows(&mut self, cx: &mut Cx) {
        if let Some((first, last)) = self.local.box_marks.take() {
            cx.mark(self.box_rect(first, last));
        }
    }

    /// Where the screen rows `first..=last` lie, across the whole grid: the place of the input box highlight.
    fn box_rect(&self, first: u16, last: u16) -> Rect {
        let ch = self.image.cell_h as i32;
        let (x0, y0) = (self.rect.x0, self.rect.y0);
        Rect::new(x0, y0 + i32::from(first) * ch, x0 + self.image.width() as i32, y0 + (i32::from(last) + 1) * ch)
    }

    /// The core panicked and was rebuilt empty: the picture and what was marked on the old screen (clicks, selection,
    /// the slider's drag, a glide) go, and a node that held the session's view connects again the way Enter does —
    /// the new connection's snapshot (`Welcome` → `Snapshot…` → `SnapshotEnd`) puts the session's screen into the new
    /// core, and input typed meanwhile waits for it as while connecting. The window and its other nodes go on.
    fn core_failed(&mut self, reason: &str, cx: &mut Cx) {
        let holds_view = matches!(self.state, PaneState::Snapshot | PaneState::Live | PaneState::Ended(_));
        let then = if holds_view { "reconnecting" } else { "its screen was emptied" };
        eprintln!("rustam: the terminal core of {} panicked ({reason}); {then}", self.id);
        // A core that could not be built at the node's grid fell back to 80×24: the grid is the node's, it is set again.
        let (cols, rows) = (self.image.cols, self.image.rows);
        if self.core.size() != (cols, rows) {
            self.core.resize(cols, rows);
        }
        let preedit = self.image.preedit.take();
        self.image = Image::new(cols, rows, self.glyphs.metrics());
        self.image.preedit = preedit;
        self.painted = false;
        self.unconsumed = true;
        self.local.forget_screen();
        self.bar_drag = None;
        self.bar_repeat = None;
        self.last_cell = None;
        self.stop_fling();
        cx.mark(self.rect);
        if holds_view {
            // This node held the view: it takes it back, whether or not the session has seen the old socket close.
            self.reconnect(true, cx);
        }
    }

    /// Where the input method is wanted: only with the keyboard focus and a live session, at the cursor's cell
    /// (in points of the window, as the compositor places the candidate popup in them).
    fn ime_area(&self) -> Option<ImeArea> {
        if !self.focused || self.state != PaneState::Live || self.rect.empty() {
            return None;
        }
        let (row, col) = self.core.cursor_cell()?;
        let (cw, ch) = (self.image.cell_w as i32, self.image.cell_h as i32);
        let points = |px: i32| (i64::from(px) * 120 / i64::from(self.scale120.max(1))) as i32;
        let (x0, y0) = (self.rect.x0 + i32::from(col) * cw, self.rect.y0 + i32::from(row) * ch);
        Some(ImeArea { rect: Rect::new(points(x0), points(y0), points(x0 + cw), points(y0 + ch)) })
    }

    /// Tell the window when the answer changed (focus, state, the cursor's cell, the node's place). Without the
    /// request a preview has no input method behind it and goes.
    fn sync_ime(&mut self, cx: &mut Cx) {
        let area = self.ime_area();
        if area != self.ime_told {
            self.ime_told = area;
            cx.ime(area);
        }
        if area.is_none() {
            self.set_preedit(String::new(), None, cx);
        }
    }

    /// Redraw the cursor's row (the preview stands on it).
    fn repaint_cursor_row(&mut self, cx: &mut Cx) {
        let Some((row, _)) = self.core.cursor_cell() else { return };
        let frame = rustam_term::Frame { rows: vec![row], ..rustam_term::Frame::default() };
        let dirty = self.image.apply(&self.core, &frame, &mut self.glyphs, self.focused, &self.stats);
        self.core.row_repainted(row);
        let (x0, x1) = (self.rect.x0, self.rect.x0 + self.image.width() as i32);
        let ch = self.image.cell_h as i32;
        for (top, bottom) in dirty {
            cx.mark(Rect::new(x0, self.rect.y0 + i32::from(top) * ch, x1, self.rect.y0 + i32::from(bottom) * ch));
        }
    }

    /// The input method's preview: kept in the picture of the node, never in the core, drawn on the cursor's row.
    /// An empty text removes it.
    fn set_preedit(&mut self, text: String, cursor: Option<(usize, usize)>, cx: &mut Cx) {
        let new = (!text.is_empty()).then_some(Preedit { text, cursor });
        if self.image.preedit == new {
            return;
        }
        self.core.set_caret_drawn(new.is_some());
        self.image.preedit = new;
        self.repaint_cursor_row(cx);
    }

    /// A drag of files may end here: inside the node's rectangle (`x`, `y` in points of the window).
    fn over(&self, x: f64, y: f64) -> bool {
        let (x, y) = self.device(x, y);
        let r = self.rect;
        x >= f64::from(r.x0) && x < f64::from(r.x1) && y >= f64::from(r.y0) && y < f64::from(r.y1)
    }

    /// The text of every line the terminal holds, its history first (`TermCore::all_lines`): where the chat panel looks
    /// for a message of the conversation.
    pub fn all_lines(&self) -> Vec<(String, bool)> { self.core.all_lines() }
    /// The marked lines' text (`show_lines`), the selected text and how far the view is scrolled up (tests of the chat
    /// panel's jump).
    #[cfg(test)]
    pub(crate) fn marked_for_tests(&self) -> (Option<String>, Option<String>, usize) {
        let lines = self.core.all_lines();
        let marked = self.core.marked_lines().map(|(a, b)| lines[a..=b].iter().map(|(t, _)| t.as_str()).collect::<Vec<_>>().join("\n"));
        (marked, self.core.selection_text(), self.core.display_offset())
    }
    /// The owner selects all the terminal holds (tests of the chat panel's mark).
    #[cfg(test)]
    pub(crate) fn select_all_for_tests(&mut self) { self.core.select_all(); }
    /// A touch on the window outside the terminal: the terminal's glide stops, as at its own touch (one touch stops
    /// whatever glides).
    pub fn stop_glide(&mut self) { self.stop_fling(); }
    /// Lines `first..=last` of `all_lines` brought into the view and marked (`TermCore::show_lines`), drawn at once.
    /// False when there is no such line.
    pub fn show_lines(&mut self, first: usize, last: usize, cx: &mut Cx) -> bool {
        self.stop_fling();
        self.drop_box_selection();
        let shown = self.core.show_lines(first, last);
        if shown {
            self.unconsumed = true;
            self.settle(cx);
        }
        shown
    }
    /// The mark of `show_lines` goes (the chat panel's click found no place this time), drawn at once.
    pub fn clear_mark(&mut self, cx: &mut Cx) {
        if self.core.clear_mark() {
            self.unconsumed = true;
            self.settle(cx);
        }
    }

    pub(crate) fn size_message(&self) -> Resize {
        let (cols, rows) = self.core.size();
        Resize { cols, rows, cell_w: self.image.cell_w as u16, cell_h: self.image.cell_h as u16 }
    }

    /// Tell the session the grid when it differs from what it was last told.
    fn announce_size(&mut self, cx: &mut Cx) {
        if !self.sink.connected() {
            return;
        }
        let size = self.size_message();
        if self.announced.as_ref() != Some(&size) {
            self.announced = Some(size.clone());
            self.send(Message::Resize(size), cx);
        }
    }

    /// The window's loop for a node made after the start (`Ui::sync_pane`): a new node has no place yet, so it only
    /// keeps the loop and connects when it is placed (`ensure_connected`), as `Content::attach` would.
    pub fn give_loop(&mut self, handle: &LoopHandle<'static, Win>) {
        self.handle = Some(handle.clone());
    }

    /// The session of this node is not up yet: no connection until `release` (see `hold`).
    pub fn hold(&mut self) { self.hold = true; }
    /// Whether the node waits for its session to come up (`hold`).
    pub fn is_held(&self) -> bool { self.hold }
    /// The session is up: the node connects now (when placed and given its loop), and the keys typed meanwhile go after
    /// its snapshot as before.
    pub fn release(&mut self, cx: &mut Cx) {
        if !std::mem::take(&mut self.hold) { return; }
        cx.mark(self.rect);
        self.ensure_connected(cx);
    }

    fn ensure_connected(&mut self, cx: &mut Cx) {
        if self.started || self.hold || self.rect.empty() {
            return;
        }
        let Some(handle) = self.handle.clone() else { return };
        self.started = true;
        let size = self.size_message();
        let hello = ViewHello { size: size.clone(), colors: palette::hello_colors(), focused: self.focused };
        let inbox = self.inbox.clone();
        let generation = self.generation;
        crate::timing::mark(format_args!("pane {}: connect", self.id));
        let conn = Conn::view(&handle, &self.id, hello, self.take, move |event| {
            inbox.borrow_mut().push_back((generation, event));
        });
        crate::timing::mark(format_args!("pane {}: connected", self.id));
        match conn {
            Ok(conn) => {
                self.sink = Sink::Conn(conn);
                self.announced = Some(size);
            }
            Err(e) => self.apply(Ev::Closed(e), cx),
        }
    }

    /// A new connection after Enter on the label. `take`: with the "take the view" flag.
    fn reconnect(&mut self, take: bool, cx: &mut Cx) {
        self.sink = Sink::Off;
        self.generation += 1;
        self.inbox.borrow_mut().clear();
        self.loading = None;
        // Input typed while connecting was never sent: the new connection takes it. A dead state's queue is stale.
        if !matches!(self.state, PaneState::Connecting | PaneState::Snapshot) {
            self.queue.clear();
        }
        self.announced = None;
        self.started = false;
        self.take = take;
        self.apply(Ev::Reconnect, cx);
        self.ensure_connected(cx);
    }

    fn apply(&mut self, ev: Ev, cx: &mut Cx) {
        let new = next(&self.state, &ev);
        if new != self.state {
            self.state = new;
            cx.mark(self.rect);
        }
        // A load belongs to its snapshot: the node left it (closed, refused, taken by another window) and the load goes.
        if self.state != PaneState::Snapshot { self.loading = None; }
    }

    fn send(&mut self, message: Message, cx: &mut Cx) {
        if let Err(e) = self.sink.send(message) {
            self.sink = Sink::Off;
            self.apply(Ev::Closed(e), cx);
        }
    }

    fn on_conn(&mut self, event: ConnEvent, cx: &mut Cx) {
        match event {
            ConnEvent::PeerNewer(_) => self.apply(Ev::PeerNewer, cx),
            // The socket is closed: nothing more is written to it.
            ConnEvent::Closed(reason) => {
                self.sink = Sink::Off;
                self.apply(Ev::Closed(reason), cx);
            }
            ConnEvent::Message(message) => self.on_message(message, cx),
        }
    }

    fn feed(&mut self, bytes: &[u8], cx: &mut Cx) {
        self.stats.bump(&self.stats.0.bytes, bytes.len() as u64);
        self.core.feed(bytes);
        self.box_after_output();
        self.unconsumed = true;
        if self.core.sync_deadline().is_some() {
            self.request_timer(cx);
        }
    }

    fn on_message(&mut self, message: Message, cx: &mut Cx) {
        // The snapshot is over and its core is still in the worker: what follows it waits for that core.
        if let Some(loading) = self.loading.as_mut().filter(|l| l.pieces.is_none()) {
            loading.after.push(message);
            return;
        }
        match message {
            Message::Welcome(w) => {
                self.apply(Ev::Welcome, cx);
                if self.state == PaneState::Snapshot {
                    self.core.reset();
                    self.unconsumed = false;
                    self.program = w.state.unwrap_or(ProgramState::Running);
                    self.local.cwd = w.cwd.as_ref().map(std::path::PathBuf::from);
                    self.start_loading();
                }
            }
            Message::Snapshot(bytes) => match self.loading.as_ref().and_then(|l| l.pieces.as_ref()) {
                Some(pieces) => {
                    self.stats.bump(&self.stats.0.bytes, bytes.len() as u64);
                    // A worker that is gone (it panicked) leaves the snapshot to this thread.
                    if let Err(back) = pieces.send(bytes) { self.loading = None; self.feed(&back.0, cx); }
                }
                None => self.feed(&bytes, cx),
            },
            Message::Output(bytes) => self.feed(&bytes, cx),
            Message::SnapshotEnd => match self.loading.as_mut() {
                // The worker parses what it has and gives the core back (`take_loaded`).
                Some(loading) => loading.pieces = None,
                None => self.snapshot_end(cx),
            },
            Message::ProgramState(p) => {
                self.program = p.clone();
                if self.state != PaneState::Snapshot {
                    self.apply(Ev::Program(p), cx);
                }
            }
            // The session rebuilt its core after a panic: that core is empty, and the program redraws itself on the
            // `winch` the session sent it; the redraw comes as plain `Output`, no snapshot follows. The view empties
            // its own core the same way and keeps its state: a live view stays live, its input goes at once.
            Message::CoreReset => {
                self.core.reset();
                self.unconsumed = true;
            }
            // The session's answer to a text this node asked it to paste (`behave.rs`).
            Message::Pasted(answer) => self.paste_answered(answer.refused.as_deref()),
            // A text another client asked for (`rustam-ctl paste`) went to the program: the bottom is shown, as after
            // a paste of this node's own.
            Message::TextPasted => self.scroll_to_bottom(),
            // Rows whose wrap flag the snapshot's stream could not carry; they come before `SnapshotEnd`.
            Message::SnapshotWraps(wraps) => {
                if self.state == PaneState::Snapshot { self.core.set_wrapped(&wraps.lines); }
            }
            Message::Busy => self.apply(Ev::Busy, cx),
            Message::Refused(r) => self.apply(Ev::Refused(r.reason), cx),
            Message::Evicted => self.apply(Ev::Evicted, cx),
            Message::TooSlow => self.apply(Ev::TooSlow, cx),
            // The session's last words: it takes nothing more, so the node writes nothing more to it (a resize, a focus).
            Message::Closing => {
                self.sink = Sink::Off;
                self.apply(Ev::Closing, cx);
            }
            _ => {}
        }
    }

    /// The snapshot is in the core: the node goes live.
    fn snapshot_end(&mut self, cx: &mut Cx) {
        self.apply(Ev::SnapshotEnd, cx);
        if self.state == PaneState::Live {
            // the core now holds the session's screen and its modes: the waiting input is encoded by them
            for pending in std::mem::take(&mut self.queue) {
                self.send_pending(pending, cx);
            }
            self.unconsumed = true;
            if self.program != ProgramState::Running {
                self.apply(Ev::Program(self.program.clone()), cx);
            }
        }
    }

    fn frames_allowed(&self) -> bool {
        !matches!(self.state, PaneState::Connecting | PaneState::Snapshot)
    }

    /// At most one frame per frame signal: `armed` is set by a taken frame and cleared by `tick`. A picture with
    /// nothing painted in it (a new grid makes a blank one) is not held back: `armed` paces frames, and waiting for the
    /// tick would show the empty background for a frame.
    fn frame_step(&mut self, cx: &mut Cx) {
        if !self.unconsumed || !self.frames_allowed() || (self.armed.is_some() && self.painted) {
            return;
        }
        // Inside an unclosed synchronized block no frame can be taken: the bytes stay unconsumed until the block
        // closes (its closing bytes wake the pane) or its deadline expires (the timer).
        if self.core.in_sync_block() {
            return;
        }
        self.unconsumed = false;
        // The tick comes with the frame signal, and a frame signal follows only a commit: the pane arms itself
        // only when it marked something, otherwise the tick would never come and no further frame would be taken.
        if self.take_and_apply(cx) {
            self.armed = Some(cx.now());
            cx.request_tick_at(cx.now());
        }
    }

    /// Returns whether anything was marked for redraw.
    fn take_and_apply(&mut self, cx: &mut Cx) -> bool {
        let started = Instant::now();
        let frame = self.core.take_frame();
        self.stats.bump(&self.stats.0.take_us, started.elapsed().as_micros() as u64);
        self.stats.bump(&self.stats.0.frames, 1);
        let dirty = self.image.apply(&self.core, &frame, &mut self.glyphs, self.focused, &self.stats);
        let bar = self.sync_bar(cx);
        if dirty.is_empty() {
            return bar;
        }
        self.painted = true;
        let (x0, x1) = (self.rect.x0, self.rect.x0 + self.image.width() as i32);
        let ch = self.image.cell_h as i32;
        for (top, bottom) in dirty {
            let rows = u64::from(bottom - top) * u64::from(self.image.cell_h);
            self.stats.bump(&self.stats.0.marked, rows * u64::from(self.image.width()) * 4);
            cx.mark(Rect::new(x0, self.rect.y0 + i32::from(top) * ch, x1, self.rect.y0 + i32::from(bottom) * ch));
        }
        true
    }

    fn scroll_to_bottom(&mut self) {
        self.stop_fling();
        if self.core.display_offset() > 0 {
            self.core.scroll_to_bottom();
            self.unconsumed = true;
        }
    }

    /// Typing: the window hides the pointer if it stands over the cells, and shows it on the pointer's next move.
    fn hide_pointer(&self, cx: &mut Cx) {
        let strip = scrollbar::strip(self.rect, self.scale120);
        cx.hide_pointer(Rect::new(self.rect.x0, self.rect.y0, strip.x0, self.rect.y1));
    }

    fn send_input(&mut self, bytes: Vec<u8>, cx: &mut Cx) {
        self.send_pending(Pending::Bytes(bytes), cx);
    }

    /// Enter for the program, as the key sends it (the questions panel sends its pasted answers with it).
    pub fn press_enter(&mut self, cx: &mut Cx) {
        self.send_input(b"\r".to_vec(), cx);
    }

    /// Input for the program: encoded by the core's modes and sent when live, kept as it is until the snapshot ends
    /// while connecting, dropped in the other states. The owner's input ends the chat panel's mark of lines (it has
    /// moved on); a report of the pointer to the program (`send_report`) does not.
    fn send_pending(&mut self, pending: Pending, cx: &mut Cx) {
        if self.core.clear_mark() { self.unconsumed = true; }
        self.deliver(pending, cx);
    }

    /// The pointer's report to a program that asked for the mouse: input, but not the owner's typing.
    fn send_report(&mut self, bytes: Vec<u8>, cx: &mut Cx) {
        self.deliver(Pending::Bytes(bytes), cx);
    }

    fn deliver(&mut self, pending: Pending, cx: &mut Cx) {
        match self.state {
            PaneState::Live => {
                let bytes = match pending {
                    Pending::Bytes(bytes) => bytes,
                    Pending::Key(key) => encode_key(&key, &self.core.modes()),
                    Pending::Paste(text) => encode_paste(&text, &self.core.modes()),
                };
                if !bytes.is_empty() {
                    self.send(Message::Input(bytes), cx);
                }
            }
            PaneState::Connecting | PaneState::Snapshot => self.queue.push(pending),
            _ => {}
        }
    }

    fn accepts_input(&self) -> bool {
        matches!(self.state, PaneState::Live | PaneState::Connecting | PaneState::Snapshot)
    }

    fn key(&mut self, ev: &InputEvent, cx: &mut Cx) {
        // VTE's mouse autohide (`set_mouse_autohide(true)`, original :44): a key press that is not a modifier and that
        // no chord took hides the pointer over the terminal.
        if let InputEvent::Key { keysym, pressed: true, .. } = ev
            && !is_modifier_key(*keysym)
        {
            self.hide_pointer(cx);
        }
        if !self.accepts_input() {
            return;
        }
        let Some(key) = key_event(ev) else { return };
        // Live, a key that gives no bytes in the current modes is nothing; before the snapshot's end the modes are
        // not known yet and the key waits whole.
        let pending = if self.state == PaneState::Live {
            let bytes = encode_key(&key, &self.core.modes());
            if bytes.is_empty() {
                return;
            }
            Pending::Bytes(bytes)
        } else {
            Pending::Key(key)
        };
        // a key typed into the program ends the selection, as in other terminals: what it highlighted is no target of
        // the key (a selection the key edits in the input box was taken by `chord_key` before it came here)
        if let InputEvent::Key { keysym, pressed: true, .. } = ev
            && !is_modifier_key(*keysym)
            && self.core.has_selection()
        {
            self.core.select_clear();
            self.unconsumed = true;
        }
        self.scroll_to_bottom();
        self.send_pending(pending, cx);
    }

    fn device(&self, x: f64, y: f64) -> (f64, f64) {
        let k = f64::from(self.scale120) / 120.0;
        (x * k, y * k)
    }

    fn mouse_event(&self, kind: MouseKind, button: u8, at: (f64, f64)) -> MouseEvent {
        let (col, row) = cell_at(at.0, at.1, self.rect, self.image.cell_w, self.image.cell_h, self.image.cols, self.image.rows);
        MouseEvent {
            kind,
            button,
            col,
            row,
            px_x: (at.0 - f64::from(self.rect.x0)).max(0.0) as u32,
            px_y: (at.1 - f64::from(self.rect.y0)).max(0.0) as u32,
            mods: keys_mods(&self.mods),
        }
    }

    /// A button or motion goes to the program only when it asked for the mouse and Shift is not held.
    fn mouse(&mut self, kind: MouseKind, button: u8, cx: &mut Cx) {
        let modes = self.core.modes();
        if self.state != PaneState::Live || modes.mouse == MouseMode::Off || self.mods.shift {
            return;
        }
        let event = self.mouse_event(kind, button, self.pointer);
        if kind == MouseKind::Move {
            let cell = (event.col, event.row);
            if self.last_cell == Some(cell) && modes.mouse_enc != rustam_keys::MouseEncoding::SgrPixels {
                return;
            }
            self.last_cell = Some(cell);
        }
        let bytes = encode_mouse(event, &modes);
        if !bytes.is_empty() {
            self.send_report(bytes, cx);
        }
    }

    fn wheel(&mut self, x: f64, y: f64, steps: f64, cx: &mut Cx) {
        self.wheel_acc += steps;
        let whole = self.wheel_acc.trunc();
        self.wheel_acc -= whole;
        let modes = self.core.modes();
        let at = self.device(x, y);
        let plan = wheel_plan(&modes, self.mods.shift, whole as i32);
        self.report_plan(plan, &modes, at, cx);
    }

    /// What a wheel plan does: steps to the program, or the history moves. Shared by the wheel and the finger.
    fn report_plan(&mut self, plan: WheelPlan, modes: &Modes, at: (f64, f64), cx: &mut Cx) {
        match plan {
            WheelPlan::Nothing => {}
            WheelPlan::Mouse { up, count } => {
                if self.state == PaneState::Live {
                    self.wheel_report(modes, up, count, at, cx);
                }
            }
            WheelPlan::Arrows { up, count } => {
                if self.state == PaneState::Live {
                    let plain = Modes { mouse: MouseMode::Off, ..*modes };
                    self.wheel_report(&plain, up, count, at, cx);
                }
            }
            WheelPlan::History(lines) => self.scroll_view(lines),
        }
    }

    /// A button of the pointer at `(x, y)` (points of the window): the node's own part first, then the program's.
    fn button_event(&mut self, x: f64, y: f64, button: u32, pressed: bool, cx: &mut Cx) {
        self.pointer = self.device(x, y);
        if self.local_button(button, pressed, cx) {
            // taken by the node: selection, link, path
        } else if let Some(index) = button_index(button) {
            if pressed {
                self.held = Some(index);
                self.mouse(MouseKind::Press, index, cx);
            } else {
                self.held = None;
                self.mouse(MouseKind::Release, index, cx);
            }
        }
    }

    fn wheel_report(&mut self, modes: &Modes, up: bool, count: u32, at: (f64, f64), cx: &mut Cx) {
        let kind = if up { MouseKind::WheelUp } else { MouseKind::WheelDown };
        let event = self.mouse_event(kind, 0, at);
        for _ in 0..count {
            let bytes = encode_mouse(event, modes);
            if !bytes.is_empty() {
                self.send_report(bytes, cx);
            }
        }
    }

    fn set_focus(&mut self, focused: bool, cx: &mut Cx) {
        if self.focused == focused {
            return;
        }
        self.focused = focused;
        self.send(Message::Focus(Focus { focused }), cx);
        // The cursor row is drawn again by the next frame: a block cursor is hollow while the window is not focused, and
        // the core's fingerprint of the cursor row holds the focus. A row drawn here, outside a frame, would be a row the
        // core does not know of: after a scroll of the view it stood in the picture under another row's fingerprint.
        self.core.set_focused(focused);
        self.unconsumed = true;
    }

    fn paint(&self, canvas: &mut Canvas<'_>, status: Option<&str>) {
        let [r, g, b] = rustam_style::Role::TermBackground.rgb();
        let bg = [r, g, b, 255];
        let scale = self.scale120;
        let rect = self.rect;
        let strip = scrollbar::strip(rect, scale);
        if !self.painted {
            canvas.fill_rect(rect, bg);
            scrollbar::paint(canvas, strip, self.bar, scale);
            if let Some(text) = status {
                let style = label_style(18.0);
                let text = &crate::ui::text::shorten(text, rect.width(), |s| canvas.measure_text(s, &style).w as i32);
                let m = canvas.measure_text(text, &style);
                let x = rect.x0 + (rect.width() - m.w as i32).max(0) / 2;
                let y = rect.y0 + (rect.height() - m.h as i32).max(0) / 2;
                canvas.draw_text(x, y, text, &style);
            }
            return;
        }
        let image = Rect::new(rect.x0, rect.y0, rect.x0 + self.image.width() as i32, rect.y0 + self.image.height() as i32);
        canvas.fill_rect(Rect::new(image.x1, rect.y0, strip.x0, rect.y1), bg);
        canvas.fill_rect(Rect::new(rect.x0, image.y1, strip.x0, rect.y1), bg);
        // two runs, before and after the seam of the picture's ring of rows
        let mut copied = 0;
        for (y, part) in self.image.parts() {
            let h = (part.len() / (self.image.width() as usize * 4).max(1)) as i32;
            let run = Rect::new(image.x0, image.y0 + y as i32, image.x1, image.y0 + y as i32 + h);
            copied += canvas.copy_block(run, part, self.image.width());
        }
        self.stats.bump(&self.stats.0.copied, copied as u64);
        // the input box highlighted by Ctrl+Shift+A: a translucent layer over its rows, as the old hub draws it
        if let Some(sel) = self.local.box_sel.as_ref() {
            canvas.fill_rect(self.box_rect(sel.first, sel.last).intersect(image), rustam_style::Role::TermHighlight.rgba());
        }
        // Ctrl over what a click opens: a line under its cells in each cell's text colour, as VTE underlines a match
        if let Some(hover) = self.local.hover.as_ref().filter(|h| h.found) {
            let (cw, ch, t) = (self.image.cell_w as i32, self.image.cell_h as i32, edge_px(1, scale).max(1) as i32);
            for &(row, from, to) in &hover.spans {
                let y = image.y0 + (i32::from(row) + 1) * ch - t;
                for cell in self.core.row(row).iter().filter(|c| c.col >= from && c.col < to) {
                    let x = image.x0 + i32::from(cell.col) * cw;
                    let w = if cell.wide { 2 * cw } else { cw };
                    canvas.fill_rect(Rect::new(x, y, x + w, y + t).intersect(image), [cell.fg[0], cell.fg[1], cell.fg[2], 255]);
                }
            }
        }
        scrollbar::paint(canvas, strip, self.bar, scale);
        if let Some(text) = status {
            let bar = Rect::new(rect.x0, (rect.y1 - edge_px(24, scale) as i32).max(rect.y0), rect.x1, rect.y1);
            canvas.fill_rect(bar, rustam_style::Role::TermStatus.rgba());
            // A strip narrower than its line (the pane beside a right panel) ends it in "…", not mid-word at its edge.
            let (style, pad) = (label_style(14.0), edge_px(10, scale) as i32);
            let text = crate::ui::text::shorten(text, strip.x0 - bar.x0 - 2 * pad, |s| canvas.measure_text(s, &style).w as i32);
            canvas.draw_text(bar.x0 + pad, bar.y0 + edge_px(3, scale) as i32, &text, &style);
        }
    }
}

fn label_style(size_px: f32) -> TextStyle {
    TextStyle {
        family: "DejaVu Sans".into(),
        size_px,
        colour: rustam_style::Role::TermStatusText.rgba(),
        tabular_figures: false,
        bold: false,
        italic: false,
        dpr: 1.0,
        opacity: 1.0,
    }
}

impl Content for Pane {
    fn resize(&mut self, logical: Size, scale120: u32, cx: &mut Cx) {
        let device = device_size(logical, scale120);
        self.set_rect(Rect::full(device), scale120, cx);
    }

    fn event(&mut self, ev: InputEvent, cx: &mut Cx) {
        // Any new input but a finger's move ends the glide of an earlier lift.
        if matches!(ev, InputEvent::Wheel { .. } | InputEvent::Key { pressed: true, .. } | InputEvent::PointerButton { pressed: true, .. })
        {
            self.stop_fling();
        }
        match &ev {
            InputEvent::KeyboardFocus(focused) => self.set_focus(*focused, cx),
            InputEvent::Modifiers(m) => self.mods = *m,
            InputEvent::Key { keysym, pressed: true, repeat: false, .. }
                if matches!(*keysym, KEY_ENTER | KEY_KP_ENTER) && !self.hold && enter_action(&self.state, self.take).is_some() =>
            {
                if let Some(take) = enter_action(&self.state, self.take) {
                    self.reconnect(take, cx);
                }
            }
            // While the input method composes, it owns the keyboard: the compositor sends no keys then, and a key that
            // still arrives is not the program's.
            InputEvent::Key { .. } if self.image.preedit.is_some() => {}
            InputEvent::Key { .. } => {
                if !self.chord_key(&ev, cx) {
                    self.key(&ev, cx);
                }
            }
            InputEvent::PointerEnter { x, y } | InputEvent::PointerMove { x, y } => {
                self.pointer = self.device(*x, *y);
                // the window named the text bar before giving the move to the node: the node's word comes after it
                self.pointer_in = true;
                self.shape_said = None;
                // the slider's drag first, then a selection's; the strip itself is not the program's
                if !self.bar_motion(cx) && !self.drag_to() && (self.held.is_some() || !self.over_bar()) {
                    self.mouse(MouseKind::Move, self.held.unwrap_or(3), cx);
                }
            }
            // The pointer left: what it held is let go, as at its release (the slider, the paging, a selection's drag).
            InputEvent::PointerLeave => {
                self.pointer_in = false;
                self.shape_said = None;
                self.bar_leave(cx);
                self.selection_let_go(cx);
            }
            InputEvent::PointerButton { x, y, button, pressed } => {
                if !self.bar_button(*x, *y, *button, *pressed, cx) {
                    self.button_event(*x, *y, *button, *pressed, cx);
                }
            }
            InputEvent::Wheel { x, y, vertical_steps, .. } => {
                self.pointer = self.device(*x, *y);
                self.wheel(*x, *y, *vertical_steps, cx);
            }
            InputEvent::Pasted { board, content } => self.pasted(content.clone(), *board == crate::app::Board::Clipboard, cx),
            InputEvent::Preedit { text, cursor } => {
                if self.ime_area().is_some() {
                    self.set_preedit(text.clone(), *cursor, cx);
                }
            }
            InputEvent::Commit(text) => {
                if self.accepts_input() && !text.is_empty() {
                    self.hide_pointer(cx);
                    // text from the input method is typed text: it takes the place of a selection in the input box
                    self.replace_selection(cx);
                    self.scroll_to_bottom();
                    self.send_input(text.clone().into_bytes(), cx);
                }
            }
            // A list of files dropped on the node goes in as a pasted list of files.
            InputEvent::Dropped { content: content @ crate::app::Pasted::Files(_), .. } => self.pasted(content.clone(), false, cx),
            // The touchpad's lift: the terminal's scroll already stops with its last move.
            InputEvent::Dropped { .. } | InputEvent::ImageCopied | InputEvent::WheelStop => {}
            // A node standing alone is the only asker of its window: an answer with a ticket is its own paste too.
            InputEvent::PasteAnswer { board, content, .. } => self.pasted(content.clone(), *board == crate::app::Board::Clipboard, cx),
            InputEvent::Touch { id, phase, x, y, time_ms } => self.touch_event(*id, *phase, *x, *y, *time_ms, cx),
        }
        self.hover_event(&ev);
        self.settle(cx);
    }

    fn tick(&mut self, now: Instant, cx: &mut Cx) {
        self.armed = None;
        // The glide of a lifted finger goes on the frame clock and asks for its own next tick, whatever `armed` says.
        self.fling_step(now, cx);
        self.settle(cx);
    }

    fn accepts_drop(&self, x: f64, y: f64) -> bool {
        self.over(x, y)
    }

    fn draw(&mut self, canvas: &mut Canvas<'_>, damage: &[Rect]) {
        if self.rect.empty() {
            return;
        }
        // Over the session's last picture the wait for its connection and snapshot is said by nothing: the picture is
        // what the owner sees until the live screen takes its place.
        let waiting = matches!(self.state, PaneState::Connecting | PaneState::Snapshot);
        let status = if waiting && (self.painted || self.hold) { None } else { status_text(&self.state, self.end_shown_outside) };
        crate::timing::mark(format_args!("pane {}: draw {:?} painted={}", self.id, self.state, self.painted));
        for &d in damage {
            let clip = d.intersect(self.rect);
            if clip.empty() {
                continue;
            }
            canvas.with_clip(clip, |canvas| self.paint(canvas, status.as_deref()));
        }
    }

    fn attach(&mut self, handle: &LoopHandle<'static, Win>, cx: &mut Cx) {
        self.give_loop(handle);
        if !self.rect.empty() {
            self.ensure_connected(&mut Cx::new(cx.now()));
        }
    }

    fn wake(&mut self, cx: &mut Cx) {
        let (started, state) = (Instant::now(), self.state.clone());
        loop {
            let item = self.inbox.borrow_mut().pop_front();
            let Some((generation, event)) = item else { break };
            if generation == self.generation {
                self.on_conn(event, cx);
            }
        }
        self.take_loaded(cx);
        self.take_opened();
        let fed = started.elapsed();
        self.settle(cx);
        if crate::timing::on() && (state != self.state || started.elapsed().as_micros() > 2000) {
            crate::timing::mark(format_args!("pane {}: wake {:?} -> {:?}, fed {:.1} ms, frame {:.1} ms", self.id, state, self.state,
                fed.as_secs_f64() * 1000.0, (started.elapsed() - fed).as_secs_f64() * 1000.0));
        }
    }

    /// The end of a synchronized-output block (the core checks its own deadline), the long touch of a finger and the
    /// next page of a held trough; what
    /// is still waiting is asked for again. Texts for the input box wait in the session, not here
    /// (`rustam-session/src/paste.rs`).
    fn timer(&mut self, now: Instant, cx: &mut Cx) {
        self.touch_timer(now);
        self.bar_repeat_step(now);
        self.core.expire_sync();
        self.unconsumed = true;
        self.settle(cx);
        self.request_timer(cx);
    }
}
