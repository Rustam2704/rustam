//! Pure, device-pixel tree layout. Rendering and input use the resulting item paths.
#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::ops::Range;
use unicode_segmentation::UnicodeSegmentation;

mod bars;
mod draw;
mod input;
pub use bars::{bars_frame, BarPaint, Bars};
pub use draw::{anim_rects, diff, diff_scrolled, paint, Painter, Shift};
pub use input::{hit, reconcile, still_pointer, tooltip_at, Action, Button, KeyInput, Outcome, OverlayId, TreeState};

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd, Hash)]
pub struct Key(pub u64);

impl Key {
    const BASIS: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;

    pub fn from_text(value: &str) -> Self {
        Self::segment(Self::BASIS, 1, value.as_bytes())
    }

    pub fn from_number(value: u64) -> Self {
        Self::segment(Self::BASIS, 2, &value.to_le_bytes())
    }

    pub fn child_text(self, value: &str) -> Self {
        Self::segment(self.0, 1, value.as_bytes())
    }

    pub fn child_number(self, value: u64) -> Self {
        Self::segment(self.0, 2, &value.to_le_bytes())
    }

    fn service(self, value: u64) -> Self {
        Self::segment(self.0, 3, &value.to_le_bytes())
    }

    fn segment(start: u64, tag: u8, bytes: &[u8]) -> Self {
        let hash = Self::feed(start, &[tag]);
        let hash = Self::feed(hash.0, &(bytes.len() as u64).to_le_bytes());
        Self::feed(hash.0, bytes)
    }

    fn feed(start: u64, bytes: &[u8]) -> Self {
        let mut hash = start;
        for byte in bytes {
            hash = (hash ^ u64::from(*byte)).wrapping_mul(Self::PRIME);
        }
        Self(hash)
    }
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct SizePx {
    pub w: i32,
    pub h: i32,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Point {
    pub x: i32,
    pub y: i32,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct Offset {
    pub x: i32,
    pub y: i32,
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RectPx {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl RectPx {
    pub fn right(self) -> i32 {
        self.x.saturating_add(self.w)
    }
    pub fn bottom(self) -> i32 {
        self.y.saturating_add(self.h)
    }
    pub fn intersect(self, other: Self) -> Self {
        let x = self.x.max(other.x);
        let y = self.y.max(other.y);
        Self {
            x,
            y,
            w: self.right().min(other.right()).saturating_sub(x).max(0),
            h: self.bottom().min(other.bottom()).saturating_sub(y).max(0),
        }
    }
    pub fn size(self) -> SizePx {
        SizePx {
            w: self.w,
            h: self.h,
        }
    }
}

pub use rustam_style::Color;
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Stroke {
    pub color: Color,
    pub width: f32,
}
/// The ring of the shown focus on a node: its line, and how far out of the node's edge it stands (0: at the edge, inside).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ring {
    pub stroke: Stroke,
    pub outset: i32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Fills {
    pub normal: Color,
    pub hover: Option<Color>,
    pub pressed: Option<Color>,
    pub disabled: Option<Color>,
    pub selected: Option<Color>,
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Edges {
    pub left: f32,
    pub top: f32,
    pub right: f32,
    pub bottom: f32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Style {
    pub fill: Option<Fills>,
    pub stroke: Option<Stroke>,
    /// A line along the bottom edge only, over the fill (a CSS `border-bottom`: the old hub's row separators).
    pub underline: Option<Stroke>,
    pub radius: f32,
    pub padding: Edges,
    pub opacity: f32,
}
impl Default for Style {
    fn default() -> Self {
        Self {
            fill: None,
            stroke: None,
            underline: None,
            radius: 0.0,
            padding: Edges::default(),
            opacity: 1.0,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SizeRule {
    Fixed(f32),
    Content,
    Fill(u16),
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AxisRule {
    pub rule: SizeRule,
    pub min: Option<f32>,
    pub max: Option<f32>,
}
impl AxisRule {
    pub const fn new(rule: SizeRule) -> Self {
        Self {
            rule,
            min: None,
            max: None,
        }
    }
}
impl Default for AxisRule {
    fn default() -> Self {
        Self::new(SizeRule::Content)
    }
}
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SizeRule2 {
    pub w: AxisRule,
    pub h: AxisRule,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Align {
    Start,
    Center,
    End,
    Stretch,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Justify {
    Start,
    Center,
    End,
    Between,
}
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Wrap {
    pub cell_w: f32,
    pub columns: usize,
    /// A flow (GTK's `GtkFlowBox` line by line): each child keeps its own width instead of a cell of `cell_w`, a child
    /// that does not fit after the others starts the next line, and a child wider than the line is narrowed to it
    /// (`cell_w` and `columns` are not used). The children give their width themselves (fixed or content).
    pub own_widths: bool,
    /// With `own_widths`: a child is never narrowed. One wider than the room left — even on the first line, which then
    /// stays empty — starts the next line at its whole width, so a flow in a clip one line high (a bar's buttons) shows
    /// whole children or none, never the sliver of one cut to the room.
    pub whole: bool,
} // columns = 0: fit available width
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Flex {
    pub gap: f32,
    pub align: Align,
    pub justify: Justify,
    pub wrap: Option<Wrap>,
}
impl Default for Flex {
    fn default() -> Self {
        Self {
            gap: 0.0,
            align: Align::Stretch,
            justify: Justify::Start,
            wrap: None,
        }
    }
}
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum Cursor {
    #[default]
    Arrow,
    Hand,
    Text,
    ResizeHorizontal,
    ResizeVertical,
    Hidden,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Behave {
    pub hover: bool,
    pub click: bool,
    pub focus: bool,
    pub disabled: bool,
    pub selected: bool,
    pub drag: bool,
    pub tooltip: Option<String>,
    pub cursor: Cursor,
    pub modal: bool,
    pub tab_stop: bool,
    /// A text field: the keyboard walk that reaches it (a `tab_stop`) clicks it, so it takes the keyboard as a click on it
    /// gives it, as GTK's focus that goes into an entry is the entry's keyboard (`Action::Click`, `TreeState::focus_step`).
    pub takes_keys: bool,
    /// The node and everything in it take no pointer: the search for the node under the pointer looks through them to
    /// what lies below (a tooltip's plate over the window must not hold the pointer that comes onto it).
    pub no_pointer: bool,
    /// The tooltip is shown only while this text leaf of the node is cut ("…", `Item::cut`): a tooltip that repeats the
    /// row's own name says nothing while the whole name is on screen (lead's decision B2, 26.11).
    pub tooltip_when_cut: Option<Key>,
}

pub type AssetId = u64;
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ImageSource {
    Raster(AssetId),
    Svg(AssetId),
    Theme(String),
}
#[derive(Clone, Debug, PartialEq)]
pub struct ImageRef {
    pub source: ImageSource,
    pub width: f32,
    pub height: f32,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Span {
    pub text: String,
    pub color: Color,
    pub size: f32,
    pub weight: u16,
    pub italic: bool,
    pub image: Option<ImageRef>,
    /// The font family of the piece, a fontconfig name ("Consolas", "monospace"); `None`: the window's interface font.
    pub family: Option<std::sync::Arc<str>>,
}
impl Span {
    /// A piece of plain text in the interface font: regular, upright, no picture.
    pub fn plain(text: impl Into<String>, color: Color, size: f32) -> Self {
        Self { text: text.into(), color, size, weight: 400, italic: false, image: None, family: None }
    }
}
/// How many characters an ellipsizing text keeps before its "…" at the least (its least width, the owner's word 26.11: "at
/// least 3 characters, the dots past the edge"): narrower than that, its row overflows and is clipped.
pub const ELLIPSIS_KEEPS: usize = 3;
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TextSpec {
    pub spans: Vec<Span>,
    pub wrap: bool,
    pub ellipsis: bool,
    pub selectable: bool,
    /// The caret of an editable text: drawn as a line at its place, taking no room in the text.
    pub caret: Option<Caret>,
}
/// Where the caret of a text stands and how it is drawn: before the byte `at` of the span `span` (`at` up to the span's
/// length; `span` equal to the number of spans: after the last), a line of `color` as high as a line of text of `size`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Caret {
    pub span: usize,
    pub at: usize,
    pub color: Color,
    pub size: f32,
    /// `Some`: the text is one line of a field with the keyboard and keeps its caret in view (GTK's `GtkText`, which has no
    /// ellipsis): it is scrolled left by this many device pixels, moved only as far as brings the caret inside the text's
    /// width (`gtk_text_adjust_scroll`). The field's owner keeps the scroll as laid out (`Lines::scroll`) for the next one.
    pub scroll: Option<i32>,
    /// The selection of the editable text: the spans `from..to` (`(from, to, background)`) are selected and drawn on
    /// `background` boxes under their text, as GTK's `selection` node is drawn (the text keeps its colour); `None`: nothing
    /// is selected.
    pub selection: Option<(usize, usize, Color)>,
}
#[derive(Clone, Debug, PartialEq)]
pub struct ImageSpec {
    pub source: ImageSource,
    pub tint: Option<Color>,
    pub round: bool,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AnimSpec {
    pub asset: AssetId,
    pub running: bool,
    pub fps: u16,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TermSpec {
    pub id: u64,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Leaf {
    Text(TextSpec),
    Image(ImageSpec),
    Anim(AnimSpec),
    Term(TermSpec),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScrollAxis {
    Vertical,
    Horizontal,
    Both,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ScrollSpec {
    pub axis: ScrollAxis,
    pub external: bool,
    pub bar: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub enum Kind {
    Row,
    Col,
    Stack,
    Clip,
    Scroll(ScrollSpec),
    Leaf(Leaf),
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Anchor {
    Point(Point),
    NodeRect(Key),
    /// A laid node's rectangle grown by so many logical points at its left and right, and at its top and bottom: a box
    /// beside an item of a padded box anchors to the item and stands at the padded box's edge, its own first row level
    /// with the item (a list beside its menu). The growth is the same on both sides, so a flip keeps the join.
    NodeGrown(Key, i32, i32),
    /// A rectangle the builder knows (a tooltip's: the pointer and the cursor under it); it flips as a node's does.
    Rect(RectPx),
    /// The middle of the window: the box stands centred in both axes (a GTK dialog over its parent), moved inside the
    /// window when it is larger. `prefer` does not apply.
    Centre,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Side {
    Below,
    Above,
    Right,
    Left,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Overlay {
    pub anchor: Anchor,
    pub min_width_of_anchor: bool,
    pub prefer: Side,
    pub modal: bool,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub key: Key,
    pub kind: Kind,
    pub style: Style,
    pub size: SizeRule2,
    pub flex: Flex,
    pub behave: Behave,
    pub children: Vec<Node>,
    pub overlay: Option<Overlay>,
}
impl Node {
    pub fn new(key: Key, kind: Kind) -> Self {
        Self {
            key,
            kind,
            style: Style::default(),
            size: SizeRule2::default(),
            flex: Flex::default(),
            behave: Behave::default(),
            children: Vec::new(),
            overlay: None,
        }
    }
}

pub trait Measure {
    fn text(&self, spec: &TextSpec, max_width_px: Option<i32>, scale120: u32) -> SizePx;
    fn image(&self, spec: &ImageSpec, scale120: u32) -> SizePx;
}

pub type ScrollOffsets = BTreeMap<Key, Offset>;
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KindTag {
    Row,
    Col,
    Stack,
    Clip,
    Scroll,
    Text,
    Image,
    Anim,
    Term,
    ScrollTrack,
    ScrollThumb,
}
#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    pub key: Key,
    pub parent: Option<usize>,
    pub rect: RectPx,
    /// The content box: `rect` less the node's padding. A leaf's text or picture is drawn here.
    pub inner: RectPx,
    pub clip: RectPx,
    pub depth: usize,
    pub kind_tag: KindTag,
    pub node: Vec<usize>,
    pub round_clip: Option<f32>,
    pub content_size: Option<SizePx>,
    pub scroll_viewport: Option<SizePx>,
    pub culled: bool,
    pub paint_hash: u64,
    pub fill: Option<Color>,
    pub opacity: f32,
    pub behave: Behave,
    pub scroll_spec: Option<ScrollSpec>,
    pub overlay: Option<Overlay>,
    pub anim: Option<AnimSpec>,
    pub dim: Option<Color>,
    pub hover_paints: bool,
    pub pressed_paints: bool,
    /// The ring of the focus the keyboard walk put here (`TreeState::focus_visible`): drawn over the item's fill.
    pub ring: Option<Ring>,
    /// A text leaf that ellipsizes and is wider than its content box: it is drawn cut, with "…".
    pub cut: bool,
}
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Laid {
    pub items: Vec<Item>,
    pub index: BTreeMap<Key, usize>,
    pub modal_top: Option<usize>,
    pub hit_bins: BTreeMap<i32, Vec<usize>>,
    pub hit_global: Vec<usize>,
    /// What each scroll node's bar draws now, by the node's key (`bars_frame` puts it here; the layout leaves it empty).
    pub bars: BTreeMap<Key, BarPaint>,
    /// The node this layout lit as hovered: the one under the last known point of the pointer (`TreeState::pointer`), or
    /// the state's hover when the pointer is not the tree's to light by. `reconcile` makes it the state's.
    pub hover: Option<Key>,
}
impl Laid {
    pub fn get(&self, key: Key) -> Option<&Item> {
        self.index.get(&key).map(|&i| &self.items[i])
    }
}

pub fn logical_px(value: f32, scale120: u32) -> i32 {
    if !value.is_finite() {
        return 0;
    }
    ((f64::from(value) * f64::from(scale120) / 120.0).round())
        .clamp(f64::from(i32::MIN), f64::from(i32::MAX)) as i32
}

pub fn clamp_scroll(offset: Offset, content: SizePx, viewport: SizePx, axis: ScrollAxis) -> Offset {
    let x = if matches!(axis, ScrollAxis::Horizontal | ScrollAxis::Both) {
        offset
            .x
            .clamp(0, content.w.saturating_sub(viewport.w).max(0))
    } else {
        0
    };
    let y = if matches!(axis, ScrollAxis::Vertical | ScrollAxis::Both) {
        offset
            .y
            .clamp(0, content.h.saturating_sub(viewport.h).max(0))
    } else {
        0
    };
    Offset { x, y }
}

/// The node `key` comes into view in the nearest vertical scroll holding it: that scroll's offset in `offsets` moves the
/// least that shows the node whole (its top when it is taller than the view), as a GTK scrolled window follows the
/// focused child. Only the offset changes; the caller lays out again. `true`: it moved.
pub fn reveal(laid: &Laid, offsets: &mut ScrollOffsets, key: Key) -> bool {
    let Some(&at) = laid.index.get(&key) else { return false };
    let target = laid.items[at].rect;
    let mut parent = laid.items[at].parent;
    while let Some(p) = parent {
        let item = &laid.items[p];
        let scrolled = match (item.kind_tag, item.scroll_spec, item.content_size, item.scroll_viewport) {
            (KindTag::Scroll, Some(spec), Some(content), Some(viewport)) if !matches!(spec.axis, ScrollAxis::Horizontal) && !spec.external => Some((spec, content, viewport)),
            _ => None,
        };
        if let Some((spec, content, viewport)) = scrolled {
            let view = item.inner;
            let now = offsets.get(&item.key).copied().unwrap_or_default();
            let shift = if target.y < view.y || target.h > view.h { target.y - view.y } else if target.y + target.h > view.y + view.h { target.y + target.h - (view.y + view.h) } else { 0 };
            let wanted = clamp_scroll(Offset { x: now.x, y: now.y + shift }, content, viewport, spec.axis);
            if wanted == now { return false; }
            offsets.insert(item.key, wanted);
            return true;
        }
        parent = item.parent;
    }
    false
}

/// Includes one row of overscan at each edge; builders can use it before creating nodes.
pub fn visible_range(count: usize, row_h: i32, offset: i32, viewport: i32) -> Range<usize> {
    if row_h <= 0 || count == 0 || viewport <= 0 {
        return 0..0;
    }
    let start = ((i64::from(offset.max(0)) / i64::from(row_h)) - 1).max(0) as usize;
    let end_px = i64::from(offset.max(0)).saturating_add(i64::from(viewport));
    let end = (end_px.saturating_add(i64::from(row_h) - 1) / i64::from(row_h))
        .saturating_add(1)
        .min(count as i64) as usize;
    start.min(count)..end.max(start.min(count))
}

pub fn layout(
    root: &Node,
    window: SizePx,
    scale120: u32,
    measure: &dyn Measure,
    scroll: &ScrollOffsets,
) -> Laid {
    let mut laid = place_all(root, window, scale120, measure, scroll, None);
    draw::resolve(&mut laid, root, &TreeState::default());
    laid
}

/// The least width of a node in device pixels, as the layout gives it (`Context::min_width`): what a row needs so that
/// none of its texts is shorter than its first characters and "…". The window asks it of a column's rows to know how
/// far the column may give way.
pub fn least_width(node: &Node, scale120: u32, measure: &dyn Measure) -> i32 {
    let scroll = ScrollOffsets::new();
    let ctx = Context { scale120, measure, scroll: &scroll, bars: None, window: RectPx::default(), laid: Laid::default() };
    ctx.min_width(node)
}

/// The width of a node in device pixels when it is given no width to fill: every text whole, every button as wide as it
/// is. What a row needs to show all of its content with nothing cut (the least's counterpart, `least_width`). A child
/// that fills its row has no width of its own here: the caller gives it a content width before asking.
pub fn natural_width(node: &Node, scale120: u32, measure: &dyn Measure) -> i32 {
    let scroll = ScrollOffsets::new();
    let ctx = Context { scale120, measure, scroll: &scroll, bars: None, window: RectPx::default(), laid: Laid::default() };
    ctx.intrinsic(node, None).w
}

fn place_all(
    root: &Node,
    window: SizePx,
    scale120: u32,
    measure: &dyn Measure,
    scroll: &ScrollOffsets,
    bars: Option<&Bars>,
) -> Laid {
    let bounds = RectPx {
        x: 0,
        y: 0,
        w: window.w.max(0),
        h: window.h.max(0),
    };
    let mut ctx = Context {
        scale120,
        measure,
        scroll,
        bars,
        window: bounds,
        laid: Laid::default(),
    };
    ctx.place(root, bounds, bounds, None, &mut Vec::new());
    ctx.laid
}

/// The layout with the window's state: its scroll offsets, and its bars' width (a bar the pointer is over is wider).
pub fn layout_with_state(
    root: &Node,
    window: SizePx,
    scale120: u32,
    measure: &dyn Measure,
    state: &TreeState,
) -> Laid {
    let mut laid = place_all(root, window, scale120, measure, &state.scroll, Some(&state.bars));
    draw::resolve(&mut laid, root, state);
    laid
}

struct Context<'a> {
    scale120: u32,
    measure: &'a dyn Measure,
    scroll: &'a ScrollOffsets,
    bars: Option<&'a Bars>,
    window: RectPx,
    laid: Laid,
}

impl Context<'_> {
    fn px(&self, value: f32) -> i32 {
        logical_px(value, self.scale120).max(0)
    }
    fn limits(&self, rule: AxisRule) -> (i32, i32) {
        let min = rule.min.map(|v| self.px(v)).unwrap_or(0);
        let max = rule.max.map(|v| self.px(v)).unwrap_or(i32::MAX).max(min);
        (min, max)
    }
    fn resolved(&self, rule: AxisRule, content: i32, fill_space: i32) -> i32 {
        let base = match rule.rule {
            SizeRule::Fixed(v) => self.px(v),
            SizeRule::Content => content,
            SizeRule::Fill(_) => fill_space,
        };
        let (min, max) = self.limits(rule);
        base.clamp(min, max)
    }
    fn padding(&self, node: &Node) -> (i32, i32, i32, i32) {
        let p = node.style.padding;
        (
            self.px(p.left),
            self.px(p.top),
            self.px(p.right),
            self.px(p.bottom),
        )
    }
    fn inner(&self, node: &Node, rect: RectPx) -> RectPx {
        let (l, t, r, b) = self.padding(node);
        RectPx {
            x: rect.x.saturating_add(l),
            y: rect.y.saturating_add(t),
            w: rect.w.saturating_sub(l).saturating_sub(r).max(0),
            h: rect.h.saturating_sub(t).saturating_sub(b).max(0),
        }
    }
    fn intrinsic(&self, node: &Node, width: Option<i32>) -> SizePx {
        // A node of a fixed width is that wide whatever its parent offers (an overlay is asked with no width at all):
        // its children, a wrapped text among them, are measured in that width, or their height is one line's.
        // An overlay is never wider than the window (`place`), so its children are measured in that width, not in a fixed
        // one past it: a hint that wraps in the narrow window is its real lines tall, not one line.
        let width = match node.size.w.rule {
            SizeRule::Fixed(_) if node.overlay.is_some() => Some(self.resolved(node.size.w, 0, 0).min(self.window.w)),
            SizeRule::Fixed(_) => Some(self.resolved(node.size.w, 0, 0)),
            _ => width,
        };
        let (l, t, r, b) = self.padding(node);
        // A node that fills or has a fixed size on both axes is that size whatever its content asks (`resolved`): its
        // content is not measured. A wrapped text that fills its room is laid out in the width it is placed in, never
        // asked its one-line size: inside a vertical scroll that was a second whole layout of every new paragraph.
        if !matches!(node.size.w.rule, SizeRule::Content) && !matches!(node.size.h.rule, SizeRule::Content) {
            return SizePx { w: self.resolved(node.size.w, 0, width.unwrap_or(0)), h: self.resolved(node.size.h, 0, 0) };
        }
        let child_w = width.map(|w| w.saturating_sub(l).saturating_sub(r).max(0));
        let gap = self.px(node.flex.gap);
        let raw =
            match &node.kind {
                Kind::Leaf(Leaf::Text(spec)) => self.measure.text(spec, child_w, self.scale120),
                Kind::Leaf(Leaf::Image(spec)) => self.measure.image(spec, self.scale120),
                Kind::Leaf(Leaf::Anim(_)) | Kind::Leaf(Leaf::Term(_)) => SizePx::default(),
                Kind::Row if node.flex.wrap.is_some_and(|w| w.own_widths) => {
                    let lines = self.flow_lines(node, child_w);
                    let width = |line: &[(usize, i32)]| {
                        line.iter().map(|&(_, w)| w).sum::<i32>().saturating_add(
                            gap.saturating_mul(line.len().saturating_sub(1) as i32),
                        )
                    };
                    let heights: Vec<_> =
                        lines.iter().map(|line| self.flow_line_height(node, line)).collect();
                    SizePx {
                        w: lines.iter().map(|line| width(line)).max().unwrap_or(0),
                        h: heights.iter().sum::<i32>().saturating_add(
                            gap.saturating_mul(heights.len().saturating_sub(1) as i32),
                        ),
                    }
                }
                Kind::Row if node.flex.wrap.is_some() => {
                    let wrap = node.flex.wrap.expect("checked");
                    let cell = self.px(wrap.cell_w).max(1);
                    let cols = if wrap.columns > 0 {
                        wrap.columns
                    } else {
                        (child_w.unwrap_or(cell).max(cell) / cell).max(1) as usize
                    };
                    let heights: Vec<_> = node
                        .children
                        .chunks(cols)
                        .map(|row| {
                            row.iter()
                                .map(|c| self.intrinsic(c, Some(cell)).h)
                                .max()
                                .unwrap_or(0)
                        })
                        .collect();
                    SizePx {
                        w: (cell + gap).saturating_mul(cols as i32).saturating_sub(gap),
                        h: heights.iter().sum::<i32>().saturating_add(
                            gap.saturating_mul(heights.len().saturating_sub(1) as i32),
                        ),
                    }
                }
                Kind::Row => {
                    // A flow among the children is as tall as its lines in the width the row gives it (as it is
                    // placed), not as one line: the row's height is taken at those widths.
                    let flows = node.children.iter().any(|c| c.flex.wrap.is_some_and(|w| w.own_widths) || matches!(&c.kind, Kind::Leaf(Leaf::Text(spec)) if spec.wrap));
                    // Then a child is asked its size with no width only for a content width: a fill's or a fixed width
                    // does not use its content (`resolved`), and its height is taken at its width below. Before, a
                    // wrapped title filling a row beside its time was laid out whole in one line for nothing.
                    let at_widths = child_w.is_some() && flows;
                    let sizes: Vec<_> = node
                        .children
                        .iter()
                        .map(|c| if at_widths && !matches!(c.size.w.rule, SizeRule::Content) {
                            SizePx { w: self.resolved(c.size.w, 0, 0), h: 0 }
                        } else { self.intrinsic(c, None) })
                        .collect();
                    let h = match child_w {
                        Some(w) if flows => {
                            let lengths = self.linear_lengths(node, w, 0, true);
                            node.children
                                .iter()
                                .zip(lengths)
                                .map(|(c, len)| self.intrinsic(c, Some(len)).h)
                                .max()
                                .unwrap_or(0)
                        }
                        _ => sizes.iter().map(|s| s.h).max().unwrap_or(0),
                    };
                    SizePx {
                        w: sizes.iter().map(|s| s.w).sum::<i32>().saturating_add(
                            gap.saturating_mul(sizes.len().saturating_sub(1) as i32),
                        ),
                        h,
                    }
                }
                Kind::Col => {
                    let sizes: Vec<_> = node
                        .children
                        .iter()
                        .map(|c| self.intrinsic(c, child_w))
                        .collect();
                    SizePx {
                        w: sizes.iter().map(|s| s.w).max().unwrap_or(0),
                        h: sizes.iter().map(|s| s.h).sum::<i32>().saturating_add(
                            gap.saturating_mul(sizes.len().saturating_sub(1) as i32),
                        ),
                    }
                }
                Kind::Stack => SizePx {
                    w: node
                        .children
                        .iter()
                        .filter(|c| c.overlay.is_none())
                        .map(|c| self.intrinsic(c, child_w).w)
                        .max()
                        .unwrap_or(0),
                    h: node
                        .children
                        .iter()
                        .filter(|c| c.overlay.is_none())
                        .map(|c| self.intrinsic(c, child_w).h)
                        .max()
                        .unwrap_or(0),
                },
                Kind::Clip | Kind::Scroll(_) => node
                    .children
                    .first()
                    .map(|c| self.intrinsic(c, child_w))
                    .unwrap_or_default(),
            };
        SizePx {
            w: self.resolved(
                node.size.w,
                raw.w.saturating_add(l).saturating_add(r),
                width.unwrap_or(0),
            ),
            h: self.resolved(node.size.h, raw.h.saturating_add(t).saturating_add(b), 0),
        }
    }
    fn tag(kind: &Kind) -> KindTag {
        match kind {
            Kind::Row => KindTag::Row,
            Kind::Col => KindTag::Col,
            Kind::Stack => KindTag::Stack,
            Kind::Clip => KindTag::Clip,
            Kind::Scroll(_) => KindTag::Scroll,
            Kind::Leaf(Leaf::Text(_)) => KindTag::Text,
            Kind::Leaf(Leaf::Image(_)) => KindTag::Image,
            Kind::Leaf(Leaf::Anim(_)) => KindTag::Anim,
            Kind::Leaf(Leaf::Term(_)) => KindTag::Term,
        }
    }
    fn add(&mut self, item: Item) -> usize {
        let index = self.laid.items.len();
        self.laid.index.insert(item.key, index);
        self.laid.items.push(item);
        index
    }
    fn place(
        &mut self,
        node: &Node,
        rect: RectPx,
        clip: RectPx,
        parent: Option<usize>,
        path: &mut Vec<usize>,
    ) {
        let own = rect.intersect(clip);
        let inner = self.inner(node, rect);
        let index = self.add(Item {
            key: node.key,
            parent,
            rect,
            inner,
            clip,
            depth: path.len(),
            kind_tag: Self::tag(&node.kind),
            node: path.clone(),
            round_clip: (matches!(node.kind, Kind::Clip) && node.style.radius > 0.0)
                .then_some(node.style.radius),
            content_size: None,
            scroll_viewport: None,
            culled: own.w == 0 || own.h == 0,
            paint_hash: 0,
            fill: None,
            opacity: node.style.opacity,
            behave: node.behave.clone(),
            scroll_spec: match node.kind {
                Kind::Scroll(spec) => Some(spec),
                _ => None,
            },
            overlay: node.overlay,
            anim: match node.kind {
                Kind::Leaf(Leaf::Anim(spec)) => Some(spec),
                _ => None,
            },
            dim: None,
            hover_paints: false,
            pressed_paints: false,
            ring: None,
            cut: match &node.kind {
                // With no width a text is not cut: its own size there is its whole width, the size the leaf is sized by (one
                // measure for every width of a text that does not wrap). Before, a copy of its spans without the ellipsis was
                // made and measured at every place: one more text, cloned and measured, per label per layout.
                Kind::Leaf(Leaf::Text(spec)) if spec.ellipsis && !spec.wrap => {
                    self.measure.text(spec, None, self.scale120).w > inner.w
                }
                _ => false,
            },
        });
        let child_clip = if matches!(node.kind, Kind::Clip | Kind::Scroll(_)) {
            clip.intersect(rect)
        } else {
            clip
        };
        match &node.kind {
            Kind::Row | Kind::Col if node.flex.wrap.is_none() => self.place_linear(
                node,
                inner,
                child_clip,
                index,
                path,
                matches!(node.kind, Kind::Row),
            ),
            Kind::Row if node.flex.wrap.is_some_and(|w| w.own_widths) => {
                self.place_flow(node, inner, child_clip, index, path)
            }
            Kind::Row => self.place_wrap(node, inner, child_clip, index, path),
            Kind::Col => self.place_linear(node, inner, child_clip, index, path, false),
            Kind::Stack => {
                for (i, child) in node
                    .children
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.overlay.is_none())
                {
                    path.push(i);
                    self.place(child, inner, child_clip, Some(index), path);
                    path.pop();
                }
                for (i, child) in node
                    .children
                    .iter()
                    .enumerate()
                    .filter(|(_, c)| c.overlay.is_some())
                {
                    let overlay = child.overlay.expect("checked");
                    let desired = self.intrinsic(child, None);
                    let anchor = match overlay.anchor {
                        // An anchor of no size at the place that centres the box: below it the box fits the window
                        // whenever it is not larger, and when it is, `overlay_rect` moves it in as any other box.
                        Anchor::Centre => RectPx {
                            x: self.window.x.saturating_add((self.window.w.saturating_sub(desired.w)) / 2),
                            y: self.window.y.saturating_add((self.window.h.saturating_sub(desired.h)) / 2),
                            w: 0,
                            h: 0,
                        },
                        Anchor::Point(p) => RectPx {
                            x: p.x,
                            y: p.y,
                            w: 0,
                            h: 0,
                        },
                        Anchor::Rect(r) => r,
                        Anchor::NodeRect(key) => {
                            self.laid.get(key).map(|item| item.rect).unwrap_or(RectPx {
                                x: inner.x,
                                y: inner.y,
                                w: 0,
                                h: 0,
                            })
                        }
                        Anchor::NodeGrown(key, dx, dy) => {
                            let (dx, dy) = (logical_px(dx as f32, self.scale120), logical_px(dy as f32, self.scale120));
                            self.laid
                                .get(key)
                                .map(|item| RectPx {
                                    x: item.rect.x - dx,
                                    y: item.rect.y - dy,
                                    w: item.rect.w + 2 * dx,
                                    h: item.rect.h + 2 * dy,
                                })
                                .unwrap_or(RectPx { x: inner.x, y: inner.y, w: 0, h: 0 })
                        }
                    };
                    // Never larger than the window: a box wider or taller than a narrow window is given the window's
                    // size, its parts that fill it narrowing and its scroll areas scrolling, instead of going past its
                    // edges.
                    let size = SizePx {
                        w: desired
                            .w
                            .max(if overlay.min_width_of_anchor {
                                anchor.w
                            } else {
                                0
                            })
                            .min(self.window.w),
                        h: desired.h.min(self.window.h),
                    };
                    let rect = self.overlay_rect(anchor, size, overlay.prefer);
                    path.push(i);
                    self.place(child, rect, self.window, Some(index), path);
                    path.pop();
                }
            }
            Kind::Clip => {
                for (i, child) in node.children.iter().enumerate() {
                    path.push(i);
                    self.place(child, inner, child_clip, Some(index), path);
                    path.pop();
                }
            }
            Kind::Scroll(spec) => self.place_scroll(node, *spec, inner, child_clip, index, path),
            Kind::Leaf(_) => {}
        }
    }
    fn overlay_rect(&self, anchor: RectPx, size: SizePx, preferred: Side) -> RectPx {
        let positioned = |side| match side {
            Side::Below => (anchor.x, anchor.bottom()),
            Side::Above => (anchor.x, anchor.y - size.h),
            Side::Right => (anchor.right(), anchor.y),
            Side::Left => (anchor.x - size.w, anchor.y),
        };
        let opposite = match preferred {
            Side::Below => Side::Above,
            Side::Above => Side::Below,
            Side::Right => Side::Left,
            Side::Left => Side::Right,
        };
        // Only the axis of the side decides the flip: across it the box is moved inside the window below anyway, so a
        // box too wide for the right edge still goes above an anchor at the bottom edge.
        let vertical = matches!(preferred, Side::Below | Side::Above);
        let fits = |(x, y): (i32, i32)| {
            if vertical {
                y >= self.window.y && y.saturating_add(size.h) <= self.window.bottom()
            } else {
                x >= self.window.x && x.saturating_add(size.w) <= self.window.right()
            }
        };
        let first = positioned(preferred);
        let (x, y) = if fits(first) {
            first
        } else {
            let second = positioned(opposite);
            if fits(second) {
                second
            } else {
                first
            }
        };
        RectPx {
            x: x.clamp(
                self.window.x,
                self.window
                    .right()
                    .saturating_sub(size.w)
                    .max(self.window.x),
            ),
            y: y.clamp(
                self.window.y,
                self.window
                    .bottom()
                    .saturating_sub(size.h)
                    .max(self.window.y),
            ),
            w: size.w,
            h: size.h,
        }
    }
    fn place_wrap(
        &mut self,
        node: &Node,
        inner: RectPx,
        clip: RectPx,
        parent: usize,
        path: &mut Vec<usize>,
    ) {
        let wrap = node.flex.wrap.expect("checked");
        let gap = self.px(node.flex.gap);
        let cell = self.px(wrap.cell_w).max(1);
        let columns = if wrap.columns > 0 {
            wrap.columns
        } else {
            ((inner.w + gap) / (cell + gap)).max(1) as usize
        };
        let mut y = inner.y;
        for row in node.children.chunks(columns).enumerate() {
            let (row_index, children) = row;
            let row_h = children
                .iter()
                .map(|c| self.intrinsic(c, Some(cell)).h)
                .max()
                .unwrap_or(0);
            for (column, child) in children.iter().enumerate() {
                let i = row_index * columns + column;
                let x = inner
                    .x
                    .saturating_add((column as i32).saturating_mul(cell + gap));
                path.push(i);
                self.place(
                    child,
                    RectPx {
                        x,
                        y,
                        w: cell,
                        h: row_h,
                    },
                    clip,
                    Some(parent),
                    path,
                );
                path.pop();
            }
            y = y.saturating_add(row_h + gap);
        }
    }
    /// The lines of a flow (`Wrap::own_widths`) `width` wide (`None`: one line), as (child, width) in order: each child
    /// at its own width, narrowed to the line when it is wider; a child that does not fit after the others of a line
    /// starts the next one.
    fn flow_lines(&self, node: &Node, width: Option<i32>) -> Vec<Vec<(usize, i32)>> {
        let gap = self.px(node.flex.gap);
        let mut lines: Vec<Vec<(usize, i32)>> = Vec::new();
        let mut used = 0_i32;
        let whole = node.flex.wrap.is_some_and(|w| w.whole);
        for (i, child) in node.children.iter().enumerate() {
            let natural = self.intrinsic(child, None).w;
            let w = if whole { natural } else { width.map_or(natural, |line| natural.min(line.max(0))) };
            match lines.last_mut() {
                Some(line) if width.is_none_or(|line_w| used.saturating_add(gap).saturating_add(w) <= line_w) => {
                    line.push((i, w));
                    used = used.saturating_add(gap).saturating_add(w);
                }
                _ => {
                    // A whole child wider than the first line leaves that line empty (`Wrap::whole`).
                    if whole && lines.is_empty() && width.is_some_and(|line_w| w > line_w) { lines.push(Vec::new()); }
                    lines.push(vec![(i, w)]);
                    used = w;
                }
            }
        }
        lines
    }
    /// A line of a flow is as tall as its tallest child at the width the line gives it.
    fn flow_line_height(&self, node: &Node, line: &[(usize, i32)]) -> i32 {
        // The empty first line of a flow of whole children (`Wrap::whole`) is a line all the same, as tall as the
        // tallest child: the line under it starts below it, so a clip one line high shows none of that line.
        if line.is_empty() {
            return node.children.iter().map(|c| self.intrinsic(c, None).h).max().unwrap_or(0);
        }
        line.iter()
            .map(|&(i, w)| self.intrinsic(&node.children[i], Some(w)).h)
            .max()
            .unwrap_or(0)
    }
    fn place_flow(
        &mut self,
        node: &Node,
        inner: RectPx,
        clip: RectPx,
        parent: usize,
        path: &mut Vec<usize>,
    ) {
        let gap = self.px(node.flex.gap);
        let mut y = inner.y;
        for line in self.flow_lines(node, Some(inner.w)) {
            let line_h = self.flow_line_height(node, &line);
            let mut x = inner.x;
            for (i, w) in line {
                let child = &node.children[i];
                let h = self.intrinsic(child, Some(w)).h.min(line_h);
                let dy = match node.flex.align {
                    Align::Center => (line_h - h) / 2,
                    Align::End => line_h - h,
                    Align::Start | Align::Stretch => 0,
                };
                let h = if matches!(node.flex.align, Align::Stretch) { line_h } else { h };
                path.push(i);
                self.place(child, RectPx { x, y: y.saturating_add(dy), w, h }, clip, Some(parent), path);
                path.pop();
                x = x.saturating_add(w).saturating_add(gap);
            }
            y = y.saturating_add(line_h).saturating_add(gap);
        }
    }
    /// The length of each child of a row (`row`) or a column along it, in `main` (the cross extent `cross`): the fixed
    /// and content ones first, the fills share what is left, and content that can shrink (a text that wraps or ends in
    /// "…") gives up what does not fit.
    fn linear_lengths(&self, node: &Node, main: i32, cross: i32, row: bool) -> Vec<i32> {
        let count = node.children.len();
        let gap = self.px(node.flex.gap);
        let budget = main
            .saturating_sub(gap.saturating_mul(count.saturating_sub(1) as i32))
            .max(0);
        let mut lengths = vec![0_i32; count];
        let mut fill = Vec::new();
        for (i, child) in node.children.iter().enumerate() {
            let axis = if row { child.size.w } else { child.size.h };
            let (min, max) = self.limits(axis);
            match axis.rule {
                SizeRule::Fill(weight) => {
                    // GTK's `size_allocate` never gives a child less than its minimum: along a row a fill starts from its
                    // content's least width (`min_width`), and a row too narrow for it overflows, clipped by the clip
                    // or scroll around it, instead of squeezing a name's "…" to a sliver.
                    lengths[i] = if row { self.min_width(child) } else { min };
                    fill.push((i, weight, max));
                }
                SizeRule::Fixed(v) => lengths[i] = self.px(v).clamp(min, max),
                // Only a content length asks the child its size (a fill or a fixed one does not use it).
                SizeRule::Content => {
                    let natural = self.intrinsic(child, if row { None } else { Some(cross) });
                    lengths[i] = if row { natural.w } else { natural.h }.clamp(min, max);
                }
            }
        }
        let used: i32 = lengths.iter().sum();
        if used < budget && !fill.is_empty() {
            self.allocate_fill(&mut lengths, &fill, budget - used);
        }
        let mut excess = lengths.iter().sum::<i32>().saturating_sub(budget);
        if excess > 0 {
            for (i, child) in node.children.iter().enumerate() {
                let axis = if row { child.size.w } else { child.size.h };
                if matches!(axis.rule, SizeRule::Content) && Self::shrinkable(child) {
                    let (min, _) = self.limits(axis);
                    let take = excess.min(lengths[i].saturating_sub(min));
                    lengths[i] -= take;
                    excess -= take;
                }
            }
        }
        lengths
    }
    fn place_linear(
        &mut self,
        node: &Node,
        inner: RectPx,
        clip: RectPx,
        parent: usize,
        path: &mut Vec<usize>,
        row: bool,
    ) {
        let count = node.children.len();
        if count == 0 {
            return;
        }
        let gap = self.px(node.flex.gap);
        let main = if row { inner.w } else { inner.h };
        let cross = if row { inner.h } else { inner.w };
        let lengths = self.linear_lengths(node, main, cross, row);
        let remaining = main
            .saturating_sub(lengths.iter().sum::<i32>())
            .saturating_sub(gap.saturating_mul(count.saturating_sub(1) as i32))
            .max(0);
        let start = match node.flex.justify {
            Justify::Start | Justify::Between => 0,
            Justify::Center => remaining / 2,
            Justify::End => remaining,
        };
        let mut cursor = if row { inner.x } else { inner.y }.saturating_add(start);
        let between = if matches!(node.flex.justify, Justify::Between) && count > 1 {
            remaining / (count - 1) as i32
        } else {
            0
        };
        let between_rem = if matches!(node.flex.justify, Justify::Between) && count > 1 {
            remaining % (count - 1) as i32
        } else {
            0
        };
        for (i, child) in node.children.iter().enumerate() {
            let cross_rule = if row { child.size.h } else { child.size.w };
            let natural = self.intrinsic(child, if row { Some(lengths[i]) } else { Some(cross) });
            let natural_cross = if row { natural.h } else { natural.w };
            // Stretch fills the cross axis only where the child did not give its own size (as CSS flex does with a
            // definite cross size): a fixed size wins over the stretch.
            let extent = if matches!(node.flex.align, Align::Stretch)
                && !matches!(cross_rule.rule, SizeRule::Fixed(_))
            {
                self.resolved(cross_rule, natural_cross, cross)
                    .max(cross.min(self.limits(cross_rule).1))
            } else {
                self.resolved(cross_rule, natural_cross, cross)
            };
            let across = match node.flex.align {
                Align::Start | Align::Stretch => 0,
                Align::Center => (cross - extent) / 2,
                Align::End => cross - extent,
            };
            let rect = if row {
                RectPx {
                    x: cursor,
                    y: inner.y.saturating_add(across),
                    w: lengths[i],
                    h: extent,
                }
            } else {
                RectPx {
                    x: inner.x.saturating_add(across),
                    y: cursor,
                    w: extent,
                    h: lengths[i],
                }
            };
            path.push(i);
            self.place(child, rect, clip, Some(parent), path);
            path.pop();
            cursor = cursor
                .saturating_add(lengths[i])
                .saturating_add(gap)
                .saturating_add(between)
                .saturating_add(i32::from((i as i32) < between_rem));
        }
    }
    fn shrinkable(node: &Node) -> bool {
        match &node.kind {
            Kind::Leaf(Leaf::Text(text)) => text.wrap || text.ellipsis,
            // A clip is the old hub's `Clip` (`clip.rs`): it asks for its child's width and needs none (`min_width`), so a
            // row short of room narrows it and it cuts its child at its edge.
            Kind::Clip => true,
            // A scroll area gives up the room its content wants: a column too short for it scrolls it.
            Kind::Scroll(_) => true,
            _ => node.children.iter().any(Self::shrinkable),
        }
    }
    /// The least width of a node (GTK's minimum width). A text that ends in "…" needs its first characters and the "…"
    /// (`ellipsis_width`; GTK's needs the "…" alone, `gtklabel.c` `get_static_size` 1177-1182, and a narrow column showed
    /// nothing but "…", which the owner turned down 26.11). A text that wraps, a terminal, an animation
    /// and anything that clips or scrolls may go down to nothing (the old hub's `clip.rs` reports a minimum of 0); any other
    /// text and a picture need their own width. A row needs the sum of its children's and its gaps, a column or a stack
    /// the widest of its children's; then the node's padding, and its own `min`/`max` and fixed width decide.
    fn min_width(&self, node: &Node) -> i32 {
        let (min, max) = self.limits(node.size.w);
        if let SizeRule::Fixed(v) = node.size.w.rule {
            return self.px(v).clamp(min, max);
        }
        let (l, _, r, _) = self.padding(node);
        let children = node.children.iter().filter(|c| c.overlay.is_none()).map(|c| self.min_width(c));
        let content = match &node.kind {
            Kind::Leaf(Leaf::Text(spec)) if spec.wrap => 0,
            Kind::Leaf(Leaf::Text(spec)) if spec.ellipsis => self.ellipsis_width(spec),
            Kind::Leaf(Leaf::Text(spec)) => self.measure.text(spec, None, self.scale120).w,
            Kind::Leaf(Leaf::Image(spec)) => self.measure.image(spec, self.scale120).w,
            Kind::Leaf(Leaf::Anim(_) | Leaf::Term(_)) | Kind::Clip | Kind::Scroll(_) => 0,
            // A row that wraps puts its children on more lines (a flow narrows its widest to the line): like a text that
            // wraps, it may go down to nothing.
            Kind::Row if node.flex.wrap.is_some() => 0,
            Kind::Row => {
                let gaps = self.px(node.flex.gap).saturating_mul(node.children.len().saturating_sub(1) as i32);
                children.fold(gaps, i32::saturating_add)
            }
            Kind::Col | Kind::Stack => children.max().unwrap_or(0),
        };
        content.saturating_add(l).saturating_add(r).clamp(min, max)
    }
    /// The least width of an ellipsizing text: its first `ELLIPSIS_KEEPS` characters (grapheme clusters, pictures in the
    /// text kept whole) and the "…" in the style of the last of them, as the painter shortens it (the kept text, then the
    /// "…" measured on its own); a text that is whole in less needs only its own width. A row narrower than that overflows
    /// and its clip cuts what is past its edge: a name is never shortened to a lone "…" (the owner, 26.11).
    /// With no width a text is not cut: the whole width is the text's own size there (no copy of its spans, as `Item::cut`).
    fn ellipsis_width(&self, spec: &TextSpec) -> i32 {
        let whole = TextSpec { spans: Vec::new(), wrap: false, ellipsis: spec.ellipsis, selectable: false, caret: None };
        let mut kept = whole.clone();
        let mut left = ELLIPSIS_KEEPS;
        let mut cut = false;
        for span in &spec.spans {
            if span.image.is_some() { kept.spans.push(span.clone()); continue; }
            let clusters: Vec<&str> = span.text.graphemes(true).collect();
            if clusters.len() > left {
                kept.spans.push(Span { text: clusters[..left].concat(), ..span.clone() });
                cut = true;
                break;
            }
            left -= clusters.len();
            kept.spans.push(span.clone());
        }
        let whole_w = self.measure.text(spec, None, self.scale120).w;
        let Some(last) = kept.spans.iter().rev().find(|s| s.image.is_none()).filter(|_| cut) else { return whole_w };
        let dots = TextSpec { spans: vec![Span { text: "…".into(), ..last.clone() }], ..whole.clone() };
        let shortened = self.measure.text(&kept, None, self.scale120).w.saturating_add(self.measure.text(&dots, None, self.scale120).w);
        shortened.min(whole_w)
    }
    fn allocate_fill(&self, lengths: &mut [i32], fill: &[(usize, u16, i32)], mut free: i32) {
        let mut active: Vec<_> = fill.to_vec();
        while free > 0 && !active.is_empty() {
            let weight_sum: i64 = active.iter().map(|(_, w, _)| i64::from((*w).max(1))).sum();
            let mut spent = 0;
            let mut next = Vec::new();
            let mut carry = 0_i64;
            for (i, weight, max) in active {
                carry += i64::from(free) * i64::from(weight.max(1));
                let share = (carry / weight_sum) as i32;
                carry %= weight_sum;
                let add = share.min(max.saturating_sub(lengths[i]));
                lengths[i] += add;
                spent += add;
                if lengths[i] < max {
                    next.push((i, weight, max));
                }
            }
            if spent == 0 {
                break;
            }
            free -= spent;
            active = next;
        }
    }
    fn place_scroll(
        &mut self,
        node: &Node,
        spec: ScrollSpec,
        inner: RectPx,
        clip: RectPx,
        index: usize,
        path: &mut Vec<usize>,
    ) {
        let Some(child) = node.children.first() else {
            return;
        };
        let natural = self.intrinsic(
            child,
            match spec.axis {
                ScrollAxis::Vertical => Some(inner.w),
                _ => None,
            },
        );
        let content = SizePx {
            w: if matches!(spec.axis, ScrollAxis::Horizontal | ScrollAxis::Both) {
                natural.w.max(inner.w)
            } else {
                inner.w
            },
            h: if matches!(spec.axis, ScrollAxis::Vertical | ScrollAxis::Both) {
                natural.h.max(inner.h)
            } else {
                inner.h
            },
        };
        self.laid.items[index].content_size = Some(content);
        self.laid.items[index].scroll_viewport = Some(inner.size());
        let offset = clamp_scroll(
            *self.scroll.get(&node.key).unwrap_or(&Offset::default()),
            content,
            inner.size(),
            spec.axis,
        );
        let applied = if spec.external {
            Offset::default()
        } else {
            offset
        };
        let child_rect = RectPx {
            x: inner.x.saturating_sub(applied.x),
            y: inner.y.saturating_sub(applied.y),
            w: content.w,
            h: content.h,
        };
        path.push(0);
        self.place(child, child_rect, clip.intersect(inner), Some(index), path);
        path.pop();
        let vertical = !matches!(spec.axis, ScrollAxis::Horizontal);
        let viewport = if vertical { inner.h } else { inner.w };
        let total = if vertical { content.h } else { content.w };
        // The bar is there only when there is something to scroll (GTK's automatic scrollbar of the old hub). Its items
        // are what takes the pointer: across the axis the overlay indicator's widget (thin, or wide while the pointer
        // is over it, `bars::widget_width`), along it the trough, 9 px from both ends; the slider at least 40 px long.
        // What it draws is `bars_frame`'s.
        if spec.bar && total > viewport {
            let pos = if vertical { offset.y } else { offset.x };
            let over = self.bars.is_some_and(|b| b.is_over(node.key));
            let across = self.px(bars::widget_width(over));
            let end = self.px(bars::END_MARGIN);
            let lane = (viewport - 2 * end).max(0);
            let track = if vertical {
                RectPx {
                    x: inner.right().saturating_sub(across.min(inner.w)),
                    y: inner.y + end.min(inner.h / 2),
                    w: across.min(inner.w),
                    h: lane,
                }
            } else {
                RectPx {
                    x: inner.x + end.min(inner.w / 2),
                    y: inner.bottom().saturating_sub(across.min(inner.h)),
                    w: lane,
                    h: across.min(inner.h),
                }
            };
            let thumb_len = if total <= 0 {
                lane
            } else {
                ((i64::from(lane) * i64::from(viewport)) / i64::from(total)) as i32
            }
            .max(self.px(bars::MIN_LEN))
            .clamp(0, lane);
            let travel = lane - thumb_len;
            let shift = if total <= viewport {
                0
            } else {
                ((i64::from(pos) * i64::from(travel)) / i64::from(total - viewport)) as i32
            };
            let thumb = if vertical {
                RectPx {
                    x: track.x,
                    y: track.y + shift,
                    w: track.w,
                    h: thumb_len,
                }
            } else {
                RectPx {
                    x: track.x + shift,
                    y: track.y,
                    w: thumb_len,
                    h: track.h,
                }
            };
            for (suffix, tag, rect) in [
                (1_u64, KindTag::ScrollTrack, track),
                (2, KindTag::ScrollThumb, thumb),
            ] {
                self.add(Item {
                    key: node.key.service(suffix),
                    parent: Some(index),
                    rect,
                    inner: rect,
                    clip: clip.intersect(inner),
                    depth: path.len() + 1,
                    kind_tag: tag,
                    node: path.clone(),
                    round_clip: None,
                    content_size: None,
                    scroll_viewport: None,
                    culled: rect.intersect(clip).w == 0 || rect.intersect(clip).h == 0,
                    paint_hash: 0,
                    fill: None,
                    opacity: 1.0,
                    behave: Behave { hover: tag == KindTag::ScrollThumb, ..Behave::default() },
                    scroll_spec: None,
                    overlay: None,
                    anim: None,
                    dim: None,
                    hover_paints: tag == KindTag::ScrollThumb,
                    pressed_paints: false,
                    ring: None,
                    cut: false,
                });
            }
        }
    }
}
