//! The usage ring and the window of the limits (Claude, Codex, Antigravity, Flow).
//!
//! Who owns what:
//! - what was read from each source, whether a source is being read now, and whether the window is open: `Usage`
//!   (the field `Ui.usage`), nobody else. "Is being read" lives only here, so a source is never read twice at once;
//! - when a source is read: Codex (a local file, no network) and Claude (the ring) once when the window starts; when the window of limits
//!   opens, every source whose reading is older than its limit (Claude 120 s, Flow 600 s; the others at every opening)
//!   and that is not being read; the "Refresh" button of the window: every source at once whatever the age of its
//!   reading, ignored while any reading is still going; and Claude every 5 minutes, as the old hub's ring
//!   (`usage.rs:242-247`): one time of `Usage` (`ring_due`), set when the window starts (`arm`) and again each time it
//!   comes (`ring_timer`), handed to the loop's one exact-time slot with the window's other times (`Ui::due`);
//!   a Claude reading that still goes is not asked twice. A reading is one worker thread that ends with it; the result
//!   comes to the loop through a channel and is taken in `Ui::wake`;
//! - the footer of the window: "Refreshing…" while Codex, Antigravity or Flow is being read (Claude's ring reading
//!   does not set it), else "Updated HH:MM" — the wall-clock time any reading came back (good or failed, as in the old
//!   hub) — or "Not updated yet";
//! - the sections: only the sources that have answered have one (a source being read for the first time has none, the
//!   footer says "Refreshing…"); before any has answered the window says "Open to load usage", as the old hub's `render`;
//! - the reset column of the open window: written for one wall-clock time (`labels_at`) taken when the window opens, a
//!   reading comes, or the one moment a label of a shown limit reads otherwise (`label_due`, a weekday turning into
//!   `HH:MM`) comes through the loop's exact-time slot; nothing ticks between them, and a closed window holds no time;
//! - the ring: `Picture` keeps the arcs made from Claude's week and the picture made from them. The picture is made
//!   again only when the arcs (or the size on the screen) change;
//! - the sample window (`--sample`) has made-up limits (Claude's week with Fable's part, two of Antigravity) and reads
//!   nothing.
use std::cell::RefCell;
use std::collections::VecDeque;
use std::f32::consts::{FRAC_PI_2, TAU};
use std::rc::Rc;
use std::time::{Duration, Instant};
use calloop::{LoopHandle, channel};
use chrono::{DateTime, Local};
use rustam_data::store::usage::{self as store, CLAUDE_WEEK, Pool};
use rustam_tree::{Align, Anchor, Behave, Color, Cursor, Edges, Fills, Flex, ImageSource, ImageSpec, Justify, Key, Kind, Leaf, Measure, Node, Overlay, Side, Stroke, logical_px};
use tiny_skia::{LineCap, LineJoin, Paint, PathBuilder, Pixmap, Transform};
use crate::i18n::{tr, tr_key, tr_known, trf};
use crate::wl::Win;
use super::account::pipe;
use super::text::rgba;
use super::widgets::{fill, fixed, text, vscroll};

/// The image of the ring in the tree: its low 32 bits; the high ones are the picture's generation (`Picture::source`).
pub const RING_ASSET: u64 = 0x5249_4e47;
/// Whether `source` names the ring's picture, of any generation.
pub fn is_ring(source: &ImageSource) -> bool { matches!(source, ImageSource::Raster(id) if id & 0xffff_ffff == RING_ASSET) }
/// The scrolling list of the window of limits.
pub const USAGE_SCROLL: Key = Key(105);
const BUTTON: f32 = 28.0;
const RING: f32 = 22.0;
const WIDTH: f32 = 420.0;
const MAX_HEIGHT: f32 = 600.0;
const PAD: f32 = 4.0;
const BAR: f32 = 100.0;
/// The gap between the model's part of Claude's week and the rest in the week's bar (the ring's gap).
const BAR_GAP: f32 = 2.0;
/// The column of a pool's short name: wide enough for the longest ("Claude+GPT Week", 12 px) to stand whole, else it reads
/// as "Claude+GPT …" and is not told from the 5-hour one. In DejaVu Sans, the window's default interface font, the name is
/// 112.2 px (measured by the test), so 112 cut it by a fraction of a pixel.
const SHORT: f32 = 116.0;
/// The widths of the row's parts that give way when the popup is narrower than `WIDTH` (a window as narrow as 200 points):
/// the name's column and the week's bar share what is left after the percent, the gaps, the padding and the least the reset
/// text keeps, in the proportion of their full widths; the popup is never wider than the window.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Columns { name: f32, bar: f32 }
impl Columns {
    #[cfg(test)]
    const FULL: Columns = Columns { name: SHORT, bar: BAR };
    /// What the reset text keeps before the name and the bar give way, and the least of those two together.
    const RESET_LEAST: f32 = 36.0;
    const PARTS_LEAST: f32 = 48.0;
    /// The row's width taken by what does not give way: the popup's padding, the row's, the percent, and the gaps.
    const FIXED: f32 = 2.0 * PAD + 20.0 + 40.0 + 3.0 * 8.0;
    /// The popup's width in a window `window` points wide.
    #[cfg(test)]
    fn popup(window: f32) -> f32 { Self::popup_for(window, SHORT) }
    /// The same when the name's column is `short` wide (a longer name in another language widens the popup by the difference).
    fn popup_for(window: f32, short: f32) -> f32 { (WIDTH + short - SHORT).min(window.max(0.0)) }
    /// The parts of a row of a popup `width` points wide.
    #[cfg(test)]
    fn of(width: f32) -> Columns { Self::of_for(width, SHORT) }
    /// The same when the name's column is `short` wide at its fullest.
    fn of_for(width: f32, short: f32) -> Columns {
        let free = width - Self::FIXED;
        if free >= short + BAR + Self::RESET_LEAST { return Columns { name: short, bar: BAR }; }
        let both = (free - Self::RESET_LEAST).max(Self::PARTS_LEAST);
        Columns { name: both * short / (short + BAR), bar: both * BAR / (short + BAR) }
    }
}
/// The footer under the list ("Updated HH:MM" and "Refresh") and the space over it.
const FOOTER: f32 = 30.0;
const FOOTER_GAP: f32 = 6.0;
/// The ring's re-read of Claude (the old hub's `timeout_add_local(300 s)`).
const RING_EVERY: Duration = Duration::from_secs(300);

pub fn ring_key() -> Key { Key::from_text("usage-ring") }
pub fn popup_key() -> Key { Key::from_text("usage-popup") }
/// The "Refresh" button in the footer of the window of limits.
pub fn refresh_key() -> Key { Key::from_text("usage-refresh") }

/// The tooltip of a limit: its long name, then "resets Thu 03:00 · 77% remaining".
fn tooltip(pool: &Pool) -> String {
    let remaining = pool.used_percent.map(|p| trf("{0}% remaining", &[&format!("{:.0}", (100.0 - p).clamp(0.0, 100.0))]));
    let tail = [Some(pool.detail.clone()).filter(|d| !d.is_empty()), remaining].into_iter().flatten().collect::<Vec<_>>().join(" · ");
    if tail.is_empty() { pool.name.clone() } else { format!("{}\n{tail}", pool.name) }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source { Claude, Codex, AgySecond, AgyMain, FlowSecond, FlowMain }
impl Source {
    /// The order of the sections of the window.
    pub const ALL: [Source; 6] = [Source::Claude, Source::Codex, Source::AgySecond, Source::AgyMain, Source::FlowSecond, Source::FlowMain];
    fn index(self) -> usize { Self::ALL.iter().position(|s| *s == self).unwrap_or(0) }
    /// Flow has no bars: its section is one line, the credits at the right of the title.
    fn one_line(self) -> bool { matches!(self, Source::FlowSecond | Source::FlowMain) }
    fn title(self) -> &'static str {
        match self {
            Source::Claude => "Claude", Source::Codex => "Codex",
            Source::AgySecond => tr_key("Antigravity · second"), Source::AgyMain => tr_key("Antigravity · main"),
            Source::FlowSecond => tr_key("Flow · second"), Source::FlowMain => tr_key("Flow · main"),
        }
    }
    /// A reading younger than this is not asked again at an opening; `None`: the source is read at every opening.
    fn max_age(self) -> Option<Duration> {
        match self {
            Source::Claude => Some(Duration::from_secs(120)),
            Source::FlowSecond | Source::FlowMain => Some(Duration::from_secs(600)),
            _ => None,
        }
    }
    /// The real reading (a file, the network, a program): only a worker thread calls it.
    fn fetch(self, places: &rustam_data::load::Places) -> Result<Vec<Pool>, String> {
        match self {
            Source::Claude => store::fetch_claude(places), Source::Codex => store::fetch_codex(places.home.as_deref()),
            Source::AgySecond => store::fetch_agy("second"), Source::AgyMain => store::fetch_agy("main"),
            Source::FlowSecond => store::fetch_flow(places.home.as_deref(), "second"), Source::FlowMain => store::fetch_flow(places.home.as_deref(), "main"),
        }
    }
}

type Done = (Source, Result<Vec<Pool>, String>);

/// What one source shows. `at`: when its last good reading came (a failed one leaves it, as the old hub's `claude_at` and
/// `flow_at`, so a source refused for a while is asked again at the next opening). `answered`: a reading came back, good
/// or failed; only then has the source a section in the window (the old hub's `sections`).
#[derive(Default)]
struct Slot { pools: Vec<Pool>, error: Option<String>, at: Option<Instant>, reading: bool, answered: bool }

/// A piece of the ring in thousandths of the circle, clockwise from the top.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arc { start: u16, len: u16, color: [u8; 3] }

/// The colour of a level of use: up to 25 blue, 50 green, 75 yellow, above red.
fn level(percent: f64) -> [u8; 3] {
    if percent <= 25.0 { rustam_style::Role::UsageLow.rgb() } else if percent <= 50.0 { rustam_style::Role::UsageMid.rgb() } else if percent <= 75.0 { rustam_style::Role::UsageHigh.rgb() } else { rustam_style::Role::UsageFull.rgb() }
}
/// The colour of a model's own limit (Fable) and of its part of Claude's week: its level's colour lightened, so that its
/// part of the week never reads as one bar with the rest when both are at the same level (the owner, 26.11: two red parts
/// side by side read as "what is this strip?"). The model's own row has the same light colour, which is the legend.
fn model_level(percent: f64) -> [u8; 3] { level(percent).map(|c| c + ((255 - c as u16) * 45 / 100) as u8) }
fn permille(percent: f64) -> u16 { (percent * 10.0).round().clamp(0.0, 1000.0) as u16 }
/// The model inside Claude's week (Fable): its pool, the use of its own limit and the share of the week it took, in
/// percent; `None` when no model has taken a share of the week.
fn model_split(pools: &[Pool]) -> Option<(&Pool, f64, f64)> {
    pools.iter().find_map(|p| Some((p, p.used_percent?, p.week_share?))).filter(|(_, _, share)| *share > 0.0)
}
/// "Week 67% · Fable 82% of its limit (41% of the week)": the week and the part of it one model took, for the
/// tooltips of the ring and of the week's rows. `None` without a week.
fn week_line(pools: &[Pool]) -> Option<String> {
    let week = pools.iter().find(|p| p.name == CLAUDE_WEEK)?.used_percent?;
    let mut line = trf("Week {0}%", &[&format!("{week:.0}")]);
    if let Some((model, own, share)) = model_split(pools) { line += &format!(" · {}", trf("{0} {1}% of its limit ({2}% of the week)", &[&model.short, &format!("{own:.0}"), &format!("{share:.0}")])); }
    Some(line)
}
/// The arcs of Claude's week: the share of the week that one model's use takes (in the colour of the model's own
/// level), a gap of 0.03 of the circle, the rest of the week (in the colour of the week's level). No week, no arcs.
/// Only the week: a 5-hour pool, where an account still has one, is never drawn.
pub fn arcs_of(pools: &[Pool]) -> Vec<Arc> {
    let Some(week) = pools.iter().find(|p| p.name == CLAUDE_WEEK).and_then(|p| p.used_percent).map(|w| w.clamp(0.0, 100.0)) else { return Vec::new() };
    let Some((_, own, share)) = model_split(pools) else { return vec![Arc { start: 0, len: permille(week), color: level(week) }].into_iter().filter(|a| a.len > 0).collect() };
    let share = share.clamp(0.0, week);
    let first = Arc { start: 0, len: permille(share), color: model_level(own) };
    let start = first.len + 30;
    let rest = Arc { start, len: permille(week - share).min(1000_u16.saturating_sub(start)), color: level(week) };
    [first, rest].into_iter().filter(|a| a.len > 0).collect()
}

fn stroke_arc(pixmap: &mut Pixmap, centre: f32, radius: f32, width: f32, from: f32, len: f32, rgb: [u8; 3]) {
    if len <= 0.0 { return; }
    let steps = ((len * 120.0).ceil() as usize).max(2);
    let mut path = PathBuilder::new();
    for i in 0..=steps {
        let angle = (from + len * i as f32 / steps as f32) * TAU - FRAC_PI_2;
        let (x, y) = (centre + radius * angle.cos(), centre + radius * angle.sin());
        if i == 0 { path.move_to(x, y); } else { path.line_to(x, y); }
    }
    let Some(path) = path.finish() else { return };
    let mut paint = Paint::default();
    paint.set_color_rgba8(rgb[0], rgb[1], rgb[2], 255);
    paint.anti_alias = true;
    let stroke = tiny_skia::Stroke { width, line_cap: LineCap::Butt, line_join: LineJoin::Round, ..tiny_skia::Stroke::default() };
    pixmap.stroke_path(&path, &paint, &stroke, Transform::identity(), None);
}
/// The ring: the track (#2a2a2a, 3.5 of 22) and the arcs over it.
fn render(arcs: &[Arc], px: u32) -> Option<Pixmap> {
    let mut pixmap = Pixmap::new(px, px)?;
    let size = px as f32;
    let width = size * 3.5 / RING;
    let (centre, radius) = (size / 2.0, (size - width) / 2.0);
    stroke_arc(&mut pixmap, centre, radius, width, 0.0, 1.0, rustam_style::Role::UsageTrack.rgb());
    for arc in arcs { stroke_arc(&mut pixmap, centre, radius, width, f32::from(arc.start) / 1000.0, f32::from(arc.len) / 1000.0, arc.color); }
    Some(pixmap)
}

/// The arcs and the picture made from them.
#[derive(Default)]
pub struct Picture {
    arcs: Vec<Arc>,
    pixmap: Option<Pixmap>,
    /// Counts the changes of the arcs. The ring's leaf names it in its image source (`source`), so new arcs are a change
    /// of the tree that the diff of the next rebuild marks: the leaf's pixels come from here, not from the tree, and
    /// without it the screen kept the old ring until something else (the hover of the button) repainted its rectangle.
    generation: u32,
    /// How many times the picture was made.
    pub renders: usize,
}
impl Picture {
    /// New arcs; the picture is dropped only when they differ, and then it is a new picture (a new `source`). True when
    /// they did.
    pub fn set(&mut self, arcs: Vec<Arc>) -> bool {
        if self.arcs == arcs { return false; }
        self.arcs = arcs; self.pixmap = None; self.generation = self.generation.wrapping_add(1); true
    }
    /// The style changed: the arcs carry the colours of the old one and the track is in the picture, so both are made
    /// again, as a new picture (a new `source`).
    pub fn restyle(&mut self, arcs: Vec<Arc>) {
        self.arcs = arcs; self.pixmap = None; self.generation = self.generation.wrapping_add(1);
    }
    /// The image source of the ring's leaf: the ring's asset id with the generation of these arcs.
    pub fn source(&self) -> ImageSource { ImageSource::Raster(RING_ASSET | u64::from(self.generation) << 32) }
    /// The picture at `px` pixels a side, made again only when there is none of that size.
    pub fn pixmap(&mut self, px: u32) -> Option<&Pixmap> {
        if self.pixmap.as_ref().is_none_or(|p| p.width() != px) {
            self.pixmap = render(&self.arcs, px);
            self.renders += 1;
        }
        self.pixmap.as_ref()
    }
}

#[derive(Default)]
pub struct Usage {
    slots: [Slot; 6],
    /// The window reads the real sources (not the `--sample` one).
    live: bool,
    /// The folders the readings take their places from, given with `go_live`; `None` on the sample window.
    places: Option<std::sync::Arc<rustam_data::load::Places>>,
    pub open: bool,
    /// The widest short name of a shown limit as the tree measures it, logical points (`fit`, before every layout); the
    /// name's column is that wide when it is more than `SHORT`.
    name_w: f32,
    pub picture: Picture,
    inbox: Rc<RefCell<VecDeque<Done>>>,
    tx: Option<channel::Sender<Done>>,
    /// The wall-clock time the last reading came back: the footer's "Updated HH:MM".
    updated: Option<DateTime<Local>>,
    /// A fixed point of the wall clock against the loop's clock (a test sets it); `None`: the real clocks.
    clock: Option<(Instant, DateTime<Local>)>,
    /// When the ring reads Claude again (the old hub's 5-minute timer); `None` on the sample window.
    /// An exception named by the owner (the usage-ring-refresh card, 19.11).
    ring_due: Option<Instant>,
    /// The wall-clock time the reset column of the open window is written for (`stamp_labels`); `None` while closed.
    labels_at: Option<DateTime<Local>>,
    /// While the window is open: the next moment the reset column of a shown limit reads otherwise (a weekday turns into
    /// `HH:MM`, `store::reset_label_changes`), the earliest of them; `None` when no label will change or the window is closed.
    label_due: Option<Instant>,
    /// The readings asked for, for the tests (the worker is not started without a loop).
    #[cfg(test)]
    pub asked: Vec<Source>,
    /// The test plays a window whose channel did not come up: a reading fails at once, as it does outside the tests.
    /// Otherwise a test without a loop answers the reading by hand (`finish`).
    #[cfg(test)]
    pub no_loop: bool,
}
/// Why a worker's job could not start: the channel into the window's loop did not come up (`account::pipe`).
/// The texts the limits' rows take from the data (`rustam_data::store::usage`: a row's short name, the weekday of a reset),
/// translated where they are drawn with `tr_known`.
const _FROM_DATA: [&str; 14] = [
    tr_key("5h"), tr_key("Week"), tr_key("Gemini 5h"), tr_key("Gemini Week"), tr_key("Claude+GPT 5h"), tr_key("Claude+GPT Week"), tr_key("Argon Week"),
    tr_key("Mon"), tr_key("Tue"), tr_key("Wed"), tr_key("Thu"), tr_key("Fri"), tr_key("Sat"), tr_key("Sun"),
];
pub(super) const NO_LOOP: &str = tr_key("the window is not attached to its loop");
impl Usage {
    /// The `--sample` window: made-up limits in the shapes the sources give since 25.11.2026, nothing is read. Claude:
    /// the week and Fable's part of it (no 5-hour window); Antigravity: a week in use and an unused one.
    pub fn sample() -> Self {
        let mut usage = Self::default();
        let now = Local::now();
        let pool = |name: &str, short: &str, percent: f64, resets: chrono::Duration| {
            let at = now + resets;
            let detail = format!("resets {}", store::reset_label(at, now));
            Pool { name: name.into(), short: short.into(), used_percent: Some(percent), detail, resets_at: Some(at), week_share: None }
        };
        // the owner's case of 26.11: the week and Fable both red, Fable's part of the week light red
        let fable = Pool { week_share: Some(44.5), ..pool("Claude — Fable week", "Fable", 89.0, chrono::Duration::days(3)) };
        usage.slots[0].pools = vec![pool(CLAUDE_WEEK, "Week", 77.0, chrono::Duration::days(3)), fable];
        usage.slots[0].answered = true;
        let unused = Pool { detail: "not used since the window reset".into(), resets_at: None, ..pool("Antigravity main — Claude and GPT models · Weekly Limit", "Claude+GPT Week", 0.0, chrono::Duration::zero()) };
        let agy = &mut usage.slots[Source::AgyMain.index()];
        (agy.pools, agy.answered) = (vec![pool("Antigravity main — Gemini Models · Weekly Limit", "Gemini Week", 12.0, chrono::Duration::days(5)), unused], true);
        usage.picture.set(arcs_of(&usage.slots[0].pools));
        usage
    }
    /// A new style: the ring's arcs are worked out again from the pools by the new colours of the levels, and its picture
    /// is made again.
    pub fn style_changed(&mut self) { self.picture.restyle(arcs_of(&self.slots[0].pools)); }
    /// The window now reads the real sources: what the sample showed goes away.
    pub fn go_live(&mut self, places: std::sync::Arc<rustam_data::load::Places>) {
        self.places = Some(places);
        self.slots = Default::default(); self.live = true; self.open = false; self.updated = None; self.ring_due = None;
        (self.labels_at, self.label_due) = (None, None);
        self.picture.set(Vec::new());
    }
    /// The window starts: the ring's re-read is set for 5 minutes on (the old hub's timer starts with its button). The
    /// sample window sets nothing.
    pub fn arm(&mut self, now: Instant) {
        self.ring_due = self.live.then_some(now + RING_EVERY);
    }
    /// The ring's time and, while the window is open, the time its reset column changes, for the loop's slot.
    pub fn due(&self) -> Option<Instant> { [self.ring_due, self.label_due].into_iter().flatten().min() }
    /// The reset column is written for the wall clock at `now`, and the next moment one of its labels reads otherwise is
    /// taken from the limits shown (rows with a number: an "off" row has no reset column). Called whenever what the window
    /// shows changes (it opens, closes, a reading comes) and when that moment comes.
    fn stamp_labels(&mut self, now: Instant) {
        if !self.open { (self.labels_at, self.label_due) = (None, None); return; }
        let wall = self.wall(now);
        self.labels_at = Some(wall);
        let shown = Source::ALL.into_iter().filter(|source| !source.one_line()).map(|source| &self.slots[source.index()]).filter(|slot| slot.answered).flat_map(|slot| &slot.pools);
        let resets: Vec<DateTime<Local>> = shown.filter(|pool| pool.used_percent.is_some()).filter_map(|pool| pool.resets_at).collect();
        let change = resets.iter().filter_map(|&at| store::reset_label_changes(at, wall)).min();
        // A reset still to come is a moment too: when it passes, the reading that names it is outdated (`label_timer`).
        let passes = resets.iter().copied().filter(|&at| at > wall).min();
        self.label_due = change.into_iter().chain(passes).min().map(|at| now + (at - wall).to_std().unwrap_or_default());
    }
    /// The sources of the open window whose shown limit has a reset at or before `wall`: their reading tells of a window
    /// of use that is over.
    fn reset_passed(&self, wall: DateTime<Local>) -> Vec<Source> {
        Source::ALL.into_iter().filter(|source| !source.one_line()).filter(|source| {
            let slot = &self.slots[source.index()];
            slot.answered && !slot.reading && slot.pools.iter().any(|pool| pool.used_percent.is_some() && pool.resets_at.is_some_and(|at| at <= wall))
        }).collect()
    }
    /// The loop's exact time came: when it is the reset column's, the labels are written again for it, and a source
    /// whose shown reset has just passed is read again, so the window does not keep a reset that is over (and the
    /// numbers of the window before it) until it is opened again. True when the screen changes.
    pub fn label_timer(&mut self, now: Instant) -> bool {
        if !self.label_due.is_some_and(|due| due <= now) { return false; }
        if self.live { for source in self.reset_passed(self.wall(now)) { self.request(source); } }
        self.stamp_labels(now);
        true
    }
    /// The loop's exact time came: when it is the ring's, Claude is read (unless its reading still goes: the tick and
    /// "Refresh" do not stack, as in the old hub) and the time is set again. True when the screen changes.
    pub fn ring_timer(&mut self, now: Instant) -> bool {
        if !self.ring_due.is_some_and(|due| due <= now) { return false; }
        self.ring_due = Some(now + RING_EVERY);
        if self.slots[Source::Claude.index()].reading { return false; }
        self.request(Source::Claude);
        true
    }
    pub fn attach(&mut self, handle: &LoopHandle<'static, Win>) { self.tx = pipe(handle, self.inbox.clone(), "usage"); }
    /// Whether `source` is to be read at `now`: it is not being read, and its last reading is older than its limit.
    fn wanted(&self, source: Source, now: Instant) -> bool {
        let slot = &self.slots[source.index()];
        self.live && !slot.reading && match (source.max_age(), slot.at) {
            (Some(age), Some(at)) => now.saturating_duration_since(at) > age,
            _ => true,
        }
    }
    /// Start the reading of `source` on a worker; it is "being read" only once the worker is on its way. Without the
    /// channel no answer could ever come: the reading fails at once with the reason, shown in its section.
    fn request(&mut self, source: Source) {
        #[cfg(test)]
        self.asked.push(source);
        let Some(tx) = self.tx.clone() else {
            #[cfg(test)]
            if !self.no_loop { self.slots[source.index()].reading = true; return; }
            let slot = &mut self.slots[source.index()];
            (slot.reading, slot.answered, slot.error) = (false, true, Some(NO_LOOP.to_owned()));
            return;
        };
        self.slots[source.index()].reading = true;
        let places = self.places.clone();
        std::thread::spawn(move || {
            let result = match places {
                Some(places) => std::panic::catch_unwind(|| source.fetch(&places)).unwrap_or_else(|_| Err(tr_key("worker panicked").into())),
                None => Err(tr_key("the window has no folders to read from").into()),
            };
            let _ = tx.send((source, result));
        });
    }
    /// The start of the window: Codex (a local file) and Claude, so the ring is filled at once, as the old hub's
    /// `ring_refresh()` when its button is made (`usage.rs:242`), not only at the first 5-minute time.
    pub fn startup(&mut self, now: Instant) {
        for source in [Source::Codex, Source::Claude] {
            if self.wanted(source, now) { self.request(source); }
        }
    }
    /// The window of limits opens: the sources that are due are read. True when the screen changed.
    pub fn open_window(&mut self, now: Instant) -> bool {
        if self.open { return false; }
        self.open = true;
        for source in Source::ALL { if self.wanted(source, now) { self.request(source); } }
        self.stamp_labels(now);
        true
    }
    pub fn close(&mut self) -> bool {
        let was = std::mem::take(&mut self.open);
        (self.labels_at, self.label_due) = (None, None);
        was
    }
    /// The "Refresh" button: every source is read again whatever the age of its reading. While any reading is still
    /// going the click does nothing (one refresh at a time, as in the old hub). True when the screen changed.
    pub fn refresh(&mut self) -> bool {
        if !self.live || self.slots.iter().any(|s| s.reading) { return false; }
        for source in Source::ALL { self.request(source); }
        true
    }
    /// The wall-clock time at the loop's `now`.
    fn wall(&self, now: Instant) -> DateTime<Local> {
        // The loop's `now` is of the window's clock (`crate::clock`), which counts sleep as the wall clock does.
        let (at, wall) = self.clock.unwrap_or_else(|| (crate::clock::now(), Local::now()));
        let ahead = |d: Duration| chrono::Duration::from_std(d).unwrap_or_default();
        if now >= at { wall + ahead(now - at) } else { wall - ahead(at - now) }
    }
    /// The wall clock reads `wall` at the loop's `at` (for the tests).
    #[cfg(test)]
    pub fn set_clock(&mut self, at: Instant, wall: DateTime<Local>) { self.clock = Some((at, wall)); }
    /// The footer: "Refreshing…" while a non-Claude reading goes, else when the last one came back.
    fn footer_text(&self) -> String {
        if Source::ALL.iter().any(|source| *source != Source::Claude && self.slots[source.index()].reading) { return tr("Refreshing…").into_owned(); }
        self.updated.map_or_else(|| tr("Not updated yet").into_owned(), |at| trf("Updated {0}", &[&at.format("%H:%M")]))
    }
    /// A reading is done. An error keeps the numbers of the last good reading. True when the screen changes.
    pub fn finish(&mut self, source: Source, result: Result<Vec<Pool>, String>, now: Instant) -> bool {
        self.updated = Some(self.wall(now));
        let slot = &mut self.slots[source.index()];
        slot.reading = false; slot.answered = true;
        match result { Ok(pools) => { slot.pools = pools; slot.error = None; slot.at = Some(now); } Err(error) => slot.error = Some(error) }
        if source == Source::Claude { self.picture.set(arcs_of(&self.slots[0].pools)); }
        self.stamp_labels(now);
        true
    }
    /// The script's stand-in for a Claude reading (`usage-reading <percent>`): the week at `percent`, sent through the
    /// channel the workers answer by, so it comes to the window as a real reading does (`Ui::wake`).
    pub fn play_reading(&self, percent: f64) {
        let Some(tx) = &self.tx else { return };
        let week = Pool { name: CLAUDE_WEEK.into(), short: "Week".into(), used_percent: Some(percent), detail: String::new(), resets_at: None, week_share: None };
        let _ = tx.send((Source::Claude, Ok(vec![week])));
    }
    /// Take the finished readings from the loop; true when the screen changes.
    pub fn take(&mut self, now: Instant) -> bool {
        let mut changed = false;
        loop {
            let done = self.inbox.borrow_mut().pop_front();
            let Some((source, result)) = done else { break };
            changed |= self.finish(source, result, now);
        }
        changed
    }

    /// "Claude", then "Week 67% · Fable 82% of its limit (41% of the week)", then when the week resets; the failure of
    /// the last reading.
    fn tooltip(&self) -> String {
        let slot = &self.slots[0];
        let (Some(line), Some(week)) = (week_line(&slot.pools), slot.pools.iter().find(|p| p.name == CLAUDE_WEEK)) else {
            return if slot.reading { tr("Claude week: loading…").into_owned() } else if let Some(error) = &slot.error { trf("Claude week: not read — {0}", &[&tr_known(error)]) } else { tr("Usage: click to read").into_owned() };
        };
        let mut tip = format!("Claude\n{line}");
        if !week.detail.is_empty() { tip += &format!("\n{}", week.detail); }
        if let Some(error) = &slot.error { tip += &format!(" {}", trf("(last refresh failed: {0})", &[&tr_known(error)])); }
        tip
    }
    /// The button in the top row of the session column: the ring as a picture.
    pub fn ring_node(&self) -> Node {
        let mut button = Node::new(ring_key(), Kind::Row);
        button.size.w = fixed(BUTTON); button.size.h = fixed(BUTTON);
        button.flex = Flex { align: Align::Center, justify: Justify::Center, ..Flex::default() };
        button.style.radius = BUTTON / 2.0;
        button.style.fill = Some(Fills { normal: Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
        button.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tooltip: Some(self.tooltip()), ..Behave::default() };
        let mut ring = Node::new(ring_key().child_text("ring"), Kind::Leaf(Leaf::Image(ImageSpec { source: self.picture.source(), tint: None, round: false })));
        ring.size.w = fixed(RING); ring.size.h = fixed(RING);
        button.children.push(ring);
        button
    }

    /// A line of a section (an error, the empty window's line), at the left edge of the section's title: the text's own
    /// padding, as the title's row has.
    fn message(key: Key, value: &str, color: Color) -> (f32, Node) {
        let mut line = text(key, value, color, 11.0, true);
        line.size.h = fixed(22.0);
        line.style.padding = Edges { left: 10.0, top: 4.0, right: 10.0, bottom: 0.0 };
        (22.0, line)
    }
    /// The row of `pool`, one of `pools` (the limits of its source): Claude's week is drawn as the ring, the part of it
    /// one model took first, in the light colour of that model's own level (`model_level`), then a gap and the rest in the
    /// week's colour; the model's own row is drawn in the same light colour, the legend of that part.
    /// `wall`: the wall-clock time the reset column is written for.
    fn row(key: Key, pool: &Pool, pools: &[Pool], wall: DateTime<Local>, columns: Columns) -> (f32, Node) {
        let mut row = Node::new(key, Kind::Row);
        row.size.w = fill(); row.size.h = fixed(24.0);
        row.flex = Flex { gap: 8.0, align: Align::Center, ..Flex::default() };
        row.style.padding = Edges { left: 10.0, top: 0.0, right: 10.0, bottom: 0.0 };
        // Every part of the row carries the limit's tooltip, as the old hub's `pool_row` (label, bar, percent, reset, "off").
        // The week and the model inside it name both parts of the week.
        let is_week = pool.name == CLAUDE_WEEK;
        let mut tip = tooltip(pool);
        if let Some(line) = week_line(pools).filter(|_| is_week || pool.week_share.is_some()) {
            tip = match tip.split_once('\n') { Some((name, tail)) => format!("{name}\n{line}\n{tail}"), None => format!("{tip}\n{line}") };
        }
        row.behave.tooltip = Some(tip);
        let mut short = text(key.child_text("short"), tr_known(&pool.short), rustam_style::Role::Text.color(), 12.0, true);
        short.size.w = fixed(columns.name);
        row.children.push(short);
        if pool.used_percent.is_none() {
            // no number to draw: a limit that is switched off, or a row the source prints without saying what it counts
            let off = text(key.child_text("off"), if pool.detail == "disabled" { tr("off") } else { std::borrow::Cow::Borrowed(pool.detail.as_str()) }, rustam_style::Role::TextMuted.color(), 11.0, true);
            row.children.push(off);
            return (24.0, row);
        }
        let mut track = Node::new(key.child_text("track"), Kind::Row);
        track.size.w = fixed(columns.bar); track.size.h = fixed(6.0); track.style.radius = 3.0;
        if let Some(percent) = pool.used_percent {
            track.style.fill = Some(Fills { normal: rustam_style::Role::UsageTrack.color(), hover: None, pressed: None, disabled: None, selected: None });
            track.flex.gap = BAR_GAP;
            let week = percent.clamp(0.0, 100.0);
            let parts = match model_split(pools).filter(|_| is_week) {
                Some((_, own, share)) => { let share = share.clamp(0.0, week); vec![("model", share, model_level(own)), ("fill", week - share, level(week))] }
                None if pool.week_share.is_some() => vec![("fill", week, model_level(percent))],
                None => vec![("fill", week, level(percent))],
            };
            for (i, (name, part, [r, g, b])) in parts.into_iter().enumerate() {
                // the gap stands before every part but the first, out of that part's length
                let width = columns.bar * (part / 100.0) as f32 - if i > 0 { BAR_GAP } else { 0.0 };
                if width <= 0.0 { continue; }
                let mut bar = Node::new(key.child_text(name), Kind::Col);
                bar.size.w = fixed(width); bar.size.h = fixed(6.0); bar.style.radius = 3.0;
                bar.style.fill = Some(Fills { normal: rgba(r, g, b), hover: None, pressed: None, disabled: None, selected: None });
                track.children.push(bar);
            }
        }
        row.children.push(track);
        let mut percent = text(key.child_text("percent"), pool.used_percent.map(|n| format!("{n:.0}%")).unwrap_or_default(), rustam_style::Role::Text.color(), 12.0, true);
        percent.size.w = fixed(40.0);
        row.children.push(percent);
        // The reset column is the time of the reset (`HH:MM` within a day, else the day), as the old hub's `pool_row`.
        let reset = pool.resets_at.map(|at| store::reset_label(at, wall)).unwrap_or_default();
        let reset = tr_known(&reset).into_owned();
        row.children.push(text(key.child_text("detail"), reset, rustam_style::Role::TextMuted.color(), 11.0, true));
        (24.0, row)
    }
    /// The sections of the window: one for each source that has answered (the rows of its limits, or its error), as the
    /// old hub's `render`; while none has, the line "Open to load usage".
    fn entries(&self, columns: Columns) -> Vec<(f32, Node)> {
        let mut out = Vec::new();
        if !self.slots.iter().any(|s| s.answered) {
            out.push(Self::message(Key::from_text("usage-empty"), &tr("Open to load usage"), rustam_style::Role::TextMuted.color()));
            return out;
        }
        for source in Source::ALL {
            let slot = &self.slots[source.index()];
            if !slot.answered { continue; }
            let key = Key::from_text("usage-section").child_number(source.index() as u64);
            let mut head = Node::new(key.child_text("head"), Kind::Row);
            head.size.w = fill(); head.size.h = fixed(26.0);
            head.flex = Flex { gap: 8.0, align: Align::Center, ..Flex::default() };
            head.style.padding = Edges { left: 10.0, top: 8.0, right: 10.0, bottom: 0.0 };
            head.children.push(text(key.child_text("title"), tr(source.title()), rustam_style::Role::Text.color(), 12.0, true));
            let credits = slot.pools.first().filter(|_| source.one_line());
            if let Some(pool) = credits {
                head.children.push(text(key.child_text("credits"), pool.short.as_str(), rustam_style::Role::Text.color(), 12.0, false));
                head.behave.tooltip = Some(tooltip(pool));
            }
            out.push((26.0, head));
            let wall = self.labels_at.unwrap_or_else(Local::now);
            if !source.one_line() { for (i, pool) in slot.pools.iter().enumerate() { out.push(Self::row(key.child_number(i as u64), pool, &slot.pools, wall, columns)); } }
            let note = key.child_text("note");
            if let Some(error) = &slot.error {
                let line = if slot.pools.is_empty() { tr_known(error).into_owned() } else { trf("Not updated — the last read failed: {0}", &[&tr_known(error)]) };
                let mut message = Self::message(note, &line, rustam_style::Role::Danger.color());
                message.1.behave.tooltip = Some(line);
                out.push(message);
            }
        }
        out
    }
    /// The name's column is as wide as the widest name needs (a name in another language is longer), `SHORT` at least.
    pub fn fit(&mut self, measure: &impl Measure, scale120: u32) {
        let widest = self.slots.iter().flat_map(|slot| slot.pools.iter()).filter_map(|pool| match &text(Key::from_text("fit"), tr_known(&pool.short), rustam_style::Role::Text.color(), 12.0, true).kind {
            Kind::Leaf(Leaf::Text(spec)) => Some(measure.text(spec, None, scale120).w),
            _ => None,
        }).max().unwrap_or(0);
        self.name_w = (widest as f32 * 120.0 / scale120.max(1) as f32).ceil();
    }
    /// The window of limits as a branch over the root, under the ring; `None` when it is closed. `window`: the window's
    /// logical width, which the popup is never wider than (its name and reset text are cut with "…" in a narrow one).
    pub fn popup(&self, offset_px: i32, scale120: u32, window: f32) -> Option<Node> {
        if !self.open { return None; }
        let short = SHORT.max(self.name_w);
        let width = Columns::popup_for(window, short);
        let entries = self.entries(Columns::of_for(width, short));
        // the list scrolls up to 600; the footer stays under it
        let list = entries.iter().map(|e| e.0).sum::<f32>().min(MAX_HEIGHT);
        let height = list + FOOTER_GAP + FOOTER + 2.0 * PAD;
        let mut col = Node::new(popup_key(), Kind::Col);
        col.size.w = fixed(width); col.size.h = fixed(height);
        col.flex.gap = FOOTER_GAP;
        col.style.padding = Edges { left: PAD, top: PAD, right: PAD, bottom: PAD };
        col.style.radius = 8.0;
        col.style.fill = Some(Fills { normal: rustam_style::Role::Popup.color(), hover: None, pressed: None, disabled: None, selected: None });
        col.style.stroke = Some(Stroke { color: rustam_style::Role::Edge.color(), width: 1.0 });
        col.overlay = Some(Overlay { anchor: Anchor::NodeRect(ring_key()), min_width_of_anchor: false, prefer: Side::Below, modal: true });
        col.children.push(vscroll(USAGE_SCROLL, entries, offset_px, logical_px(list, scale120), scale120));
        col.children.push(self.footer());
        Some(col)
    }
    /// "Updated HH:MM" (or "Refreshing…", "Not updated yet") and the "Refresh" button.
    fn footer(&self) -> Node {
        let key = popup_key().child_text("footer");
        let mut row = Node::new(key, Kind::Row);
        row.size.w = fill(); row.size.h = fixed(FOOTER);
        row.flex = Flex { gap: 8.0, align: Align::Center, ..Flex::default() };
        row.style.padding = Edges { left: 10.0, top: 0.0, right: 6.0, bottom: 0.0 };
        row.children.push(text(key.child_text("updated"), self.footer_text(), rustam_style::Role::TextMuted.color(), 11.0, true));
        let mut button = Node::new(refresh_key(), Kind::Row);
        button.size.w = fixed(76.0); button.size.h = fixed(26.0);
        button.flex = Flex { align: Align::Center, justify: Justify::Center, ..Flex::default() };
        button.style.radius = 6.0;
        button.style.fill = Some(Fills { normal: rustam_style::Role::Choice.color(), hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
        button.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, ..Behave::default() };
        button.children.push(text(refresh_key().child_text("label"), tr("Refresh"), rustam_style::Role::Text.color(), 12.0, false));
        row.children.push(button);
        row
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_claude_ring_read_does_not_refresh_the_footer_but_codex_does() {
        let mut usage = Usage::default();
        usage.slots[Source::Claude.index()].reading = true;
        assert_eq!(usage.footer_text(), "Not updated yet");
        let at = DateTime::parse_from_rfc3339("2026-11-23T12:34:00+00:00").unwrap().with_timezone(&Local);
        usage.updated = Some(at);
        assert_eq!(usage.footer_text(), format!("Updated {}", at.format("%H:%M")));
        usage.slots[Source::Codex.index()].reading = true;
        assert_eq!(usage.footer_text(), "Refreshing…");
    }
    /// A new style: the ring's arcs and track are in the new colours, and the leaf's image source changed so the diff marks it.
    #[test]
    fn the_ring_is_made_again_in_the_colours_of_a_new_style() {
        let mut usage = Usage::sample();
        let (source, before) = (usage.picture.source(), usage.picture.pixmap(44).unwrap().data().to_vec());
        let (style, _) = rustam_style::Style::from_text("t", "[colors]\nusage_track = \"#FF00FF\"\nusage_low = \"#00FFFF\"\nusage_mid = \"#00FFFF\"\nusage_high = \"#00FFFF\"\nusage_full = \"#00FFFF\"\n");
        rustam_style::set(style);
        usage.style_changed();
        assert_ne!(usage.picture.source(), source);
        assert_ne!(usage.picture.pixmap(44).unwrap().data(), &before[..]);
        let renders = usage.picture.renders;
        usage.picture.pixmap(44);
        assert_eq!(usage.picture.renders, renders, "made once for the new style");
    }
    /// The ring is a still picture whatever its reading does: a reading that goes, fails or brings the same week keeps
    /// the leaf's image source (no change for the diff, no frame), and only a new week makes a new picture. The rig's
    /// frames every 16 ms (2755 px) were the project column's bar fading out, not the ring.
    #[test]
    fn the_ring_asks_for_no_frame_while_its_reading_goes_fails_or_brings_the_same_week() {
        let mut usage = Usage::default();
        let now = Instant::now();
        let empty = usage.ring_node();
        let leaf = |node: &Node| node.children[0].kind.clone();
        usage.slots[Source::Claude.index()].reading = true;
        assert_eq!(leaf(&usage.ring_node()), leaf(&empty), "a reading that goes");
        usage.finish(Source::Claude, Err("offline".into()), now);
        assert_eq!(leaf(&usage.ring_node()), leaf(&empty), "a reading that failed: the state of no data, still");
        let week = || Ok(vec![limit(CLAUDE_WEEK, "Week", 40.0, None)]);
        usage.finish(Source::Claude, week(), now);
        let read = usage.ring_node();
        assert_ne!(leaf(&read), leaf(&empty), "a new week is a new picture");
        usage.finish(Source::Claude, week(), now);
        usage.finish(Source::Claude, Err("offline".into()), now);
        assert_eq!(leaf(&usage.ring_node()), leaf(&read), "the same week, then a failure, keep the picture");
    }
    fn limit(name: &str, short: &str, percent: f64, week_share: Option<f64>) -> Pool {
        Pool { name: name.into(), short: short.into(), used_percent: Some(percent), detail: "resets Thu 03:00".into(), resets_at: None, week_share }
    }
    /// The parts of a row's bar: (key name, width, colour).
    fn parts(row: &Node, key: Key) -> Vec<(&'static str, f32, Color)> {
        let track = row.children.iter().find(|c| c.key == key.child_text("track")).unwrap();
        track.children.iter().map(|part| {
            let name = ["model", "fill"].into_iter().find(|n| part.key == key.child_text(n)).unwrap();
            let rustam_tree::SizeRule::Fixed(width) = part.size.w.rule else { panic!("a part has a fixed width") };
            (name, width, part.style.fill.as_ref().unwrap().normal)
        }).collect()
    }
    fn colour(percent: f64) -> Color { let [r, g, b] = level(percent); rgba(r, g, b) }
    fn light(percent: f64) -> Color { let [r, g, b] = model_level(percent); rgba(r, g, b) }
    #[test]
    fn the_week_bar_shows_fables_part_in_the_light_colour_of_its_own_level_and_the_rest_in_the_weeks() {
        let pools = [limit(CLAUDE_WEEK, "Week", 67.0, None), limit("Claude — Fable week", "Fable", 82.0, Some(41.0))];
        let key = Key::from_text("week");
        let (_, week) = Usage::row(key, &pools[0], &pools, Local::now(), Columns::FULL);
        assert_eq!(parts(&week, key), [("model", 41.0, light(82.0)), ("fill", 24.0, colour(67.0))], "Fable's 41 of the week light red (82% of its own limit), the other 26 yellow less the gap");
        assert_eq!((colour(82.0), colour(67.0)), (rgba(229, 72, 77), rgba(232, 197, 71)));
        assert_eq!(light(82.0), rgba(240, 154, 157), "red lightened 45% towards white");
        let line = "Week 67% · Fable 82% of its limit (41% of the week)";
        assert_eq!(week.behave.tooltip.as_deref(), Some(format!("{CLAUDE_WEEK}\n{line}\nresets Thu 03:00 · 33% remaining").as_str()));
        let (_, fable) = Usage::row(key, &pools[1], &pools, Local::now(), Columns::FULL);
        assert_eq!(parts(&fable, key), [("fill", 82.0, light(82.0))], "Fable's own row: its own limit, one bar in the light colour of its part of the week (the legend)");
        assert!(fable.behave.tooltip.as_deref().is_some_and(|t| t.contains(line)));
        let mut usage = Usage::default();
        usage.slots[0].pools = pools.to_vec();
        assert_eq!(usage.tooltip(), format!("Claude\n{line}\nresets Thu 03:00"));
    }
    #[test]
    fn the_levels_are_the_owners_quarters() {
        for (percent, rgb) in [(0.0, [27, 167, 233]), (25.0, [27, 167, 233]), (25.5, [82, 200, 120]), (50.0, [82, 200, 120]), (50.5, [232, 197, 71]), (75.0, [232, 197, 71]), (75.5, [229, 72, 77]), (100.0, [229, 72, 77])] {
            assert_eq!(level(percent), rgb, "{percent}%");
        }
    }
    #[test]
    fn the_ring_and_the_bar_are_the_week_with_or_without_a_five_hour_window() {
        let week = limit(CLAUDE_WEEK, "Week", 40.0, None);
        let five = limit("Claude — 5 hours", "5h", 90.0, None);
        for pools in [vec![week.clone()], vec![five, week]] {
            let arcs = arcs_of(&pools);
            assert_eq!(arcs, [Arc { start: 0, len: 400, color: level(40.0) }], "{pools:?}");
            let mut usage = Usage::default();
            usage.slots[0].pools = pools.clone();
            assert_eq!(usage.tooltip(), "Claude\nWeek 40%\nresets Thu 03:00", "no 5-hour words in the ring's tooltip");
            let key = Key::from_text("week");
            let (_, row) = Usage::row(key, pools.last().unwrap(), &pools, Local::now(), Columns::FULL);
            assert_eq!(parts(&row, key), [("fill", 40.0, colour(40.0))]);
        }
        assert!(arcs_of(&[limit("Claude — 5 hours", "5h", 90.0, None)]).is_empty(), "a 5-hour window alone draws no ring");
    }
    #[test]
    fn the_rings_first_arc_is_fables_part_in_its_light_colour_apart_from_the_rest_at_the_same_level() {
        // the owner's case of 26.11: both red, the week 77%, Fable 89% of its own limit and 44.5% of the week
        let pools = [limit(CLAUDE_WEEK, "Week", 77.0, None), limit("Claude — Fable week", "Fable", 89.0, Some(44.5))];
        assert_eq!(arcs_of(&pools), [Arc { start: 0, len: 445, color: model_level(89.0) }, Arc { start: 475, len: 325, color: level(77.0) }]);
        assert_ne!(model_level(89.0), level(77.0), "the two red parts differ");
    }
    /// The popup is never wider than the window: at 200 points its name column and bar give way, the names and the reset
    /// texts are cut with "…", and no part of it (a row, the bar, the percent, Refresh) passes the window's edge.
    #[test]
    fn the_popup_is_never_wider_than_the_window_and_nothing_of_it_passes_the_edge() {
        use crate::app::{Content, Cx, Size};
        use super::super::{Ui, UiStats, model::Model};
        assert_eq!([1500.0, 420.0, 400.0, 300.0, 200.0].map(Columns::popup), [420.0, 420.0, 400.0, 300.0, 200.0]);
        assert_eq!(Columns::of(420.0), Columns::FULL, "wide: the owner's widths stand");
        let narrow = Columns::of(Columns::popup(200.0));
        assert!(narrow.name < SHORT && narrow.bar < BAR && narrow.name + narrow.bar >= Columns::PARTS_LEAST, "{narrow:?}");
        let mut ui = Ui::new(Model::sample(), std::sync::Arc::new(UiStats::default()), std::sync::Arc::default(), Vec::new());
        let mut cx = Cx::default();
        for w in [1500, 420, 300, 200] {
            ui.resize(Size { w, h: 800 }, 120, &mut cx);
            ui.run_script(super::super::script::ScriptAction::UsageOpen, &mut cx);
            let at = ui.laid.index[&popup_key()];
            let under = |mut i: usize| loop { if i == at { break true; } match ui.laid.items[i].parent { Some(p) => i = p, None => break false } };
            let popup = ui.laid.items[at].rect;
            assert!(popup.w <= w as i32 && popup.x >= 0 && popup.right() <= w as i32, "at {w}: the popup {popup:?} is inside the window");
            let outside: Vec<_> = ui.laid.items.iter().enumerate().filter(|(n, i)| under(*n) && i.rect.w > 0 && (i.rect.x < 0 || i.rect.right() > w as i32)).map(|(_, i)| (i.key, i.rect)).collect();
            assert!(outside.is_empty(), "at {w}: past the window's edge: {outside:?}");
            let refresh = ui.laid.get(refresh_key()).expect("Refresh stands").rect;
            assert!(refresh.right() <= popup.right(), "at {w}: Refresh {refresh:?} is inside the popup {popup:?}");
            ui.run_script(super::super::script::ScriptAction::UsageClose, &mut cx);
        }
    }
    #[test]
    fn the_short_name_column_holds_the_longest_pool_name_whole() {
        // The column is a fixed width (the layout of a test has no fonts), and the names are measured with the font: the
        // widest short name, shaped at the row's 12 px, is not wider than the column. DejaVu Sans is wider than the usual
        // interface fonts, so a name that fits it fits them.
        let pool = Pool { name: "Claude+GPT week".into(), short: "Claude+GPT Week".into(), used_percent: Some(10.0), detail: String::new(), resets_at: None, week_share: None };
        let (_, row) = Usage::row(Key::from_text("pool"), &pool, &[], Local::now(), Columns::FULL);
        let short = row.children.iter().find(|c| c.key == Key::from_text("pool").child_text("short")).unwrap();
        assert_eq!(short.size.w.rule, rustam_tree::SizeRule::Fixed(SHORT));
        if !std::path::Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let mut fonts = crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap();
        let style = crate::panel_render::text::TextStyle { family: crate::fonts::UI.into(), size_px: 12.0, colour: [255; 4], tabular_figures: false, bold: false, italic: false, dpr: 1.0, opacity: 1.0 };
        for name in ["Claude+GPT Week", "Gemini Week", "Argon Week"] {
            let width = fonts.shape(name, &style).width;
            assert!(width <= f64::from(SHORT), "{name} is {width} px wide in a column of {SHORT} px");
        }
    }
}
