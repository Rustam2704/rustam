use rustam_tree::{Align, AnimSpec, AxisRule, Behave, Color, Cursor, Edges, Fills, Flex, ImageSource, ImageSpec, Key, Kind, Leaf, Node, ScrollAxis, ScrollSpec, SizeRule, Span, TextSpec, visible_range};
use super::model::Status;
use super::text::rgba;

pub const BG: Color = Color { r: 0, g: 0, b: 0, a: 255 };
pub const PANEL_BG: Color = Color { r: 14, g: 17, b: 20, a: 255 };
pub const ACCENT: Color = Color { r: 13, g: 142, b: 203, a: 255 };
pub const MUTED: Color = Color { r: 145, g: 157, b: 166, a: 255 };
const CLEAR: Color = Color { r: 0, g: 0, b: 0, a: 0 };

pub fn fixed(n: f32) -> AxisRule { AxisRule::new(SizeRule::Fixed(n)) }
pub fn fill() -> AxisRule { AxisRule::new(SizeRule::Fill(1)) }
pub fn text(key: Key, value: impl Into<String>, color: Color, size: f32, ellipsis: bool) -> Node {
    let mut n = Node::new(key, Kind::Leaf(Leaf::Text(TextSpec { spans: vec![Span { text: value.into(), color, size, weight: 400, italic: false, image: None }], ellipsis, ..TextSpec::default() })));
    if ellipsis { n.size.w = fill(); }
    n
}
pub fn panel(key: Key, width: Option<f32>, children: Vec<Node>) -> Node {
    let mut n = Node::new(key, Kind::Col);
    n.size.w = width.map_or_else(fill, fixed);
    n.size.h = fill();
    n.style.fill = Some(Fills { normal: PANEL_BG, hover: None, pressed: None, disabled: None, selected: None });
    n.children = children;
    n
}
/// The strip between two columns: one line on its left edge, the rest is what the pointer takes to drag it.
pub fn divider(key: Key) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fixed(super::columns::DIVIDER); n.size.h = fill();
    n.behave = Behave { drag: true, cursor: Cursor::ResizeHorizontal, ..Behave::default() };
    let mut line = Node::new(key.child_text("line"), Kind::Col);
    line.size.w = fixed(1.0); line.size.h = fill();
    line.style.fill = Some(Fills { normal: rgba(40, 45, 50), hover: None, pressed: None, disabled: None, selected: None });
    n.children.push(line); n
}
pub fn icon_button(key: Key, label: &str) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fixed(40.0); n.size.h = fixed(40.0);
    n.flex.align = Align::Center;
    n.style.radius = 6.0;
    n.style.fill = Some(Fills { normal: CLEAR, hover: Some(rgba(28, 50, 62)), pressed: Some(rgba(20, 65, 87)), disabled: None, selected: None });
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Hand, tooltip: Some(label.into()), ..Behave::default() };
    n.children.push(text(key.child_text("label"), label, rgba(225, 235, 240), 13.0, false)); n
}
/// A labelled button for the work area (the icon button is a 40 px square).
pub fn text_button(key: Key, label: &str) -> Node {
    let mut n = icon_button(key, label);
    n.size.w = fixed(170.0); n.style.padding.left = 12.0;
    n.style.fill = Some(Fills { normal: rgba(18, 28, 34), hover: Some(rgba(28, 50, 62)), pressed: Some(rgba(20, 65, 87)), disabled: None, selected: None });
    n.behave.tooltip = None;
    n
}
pub fn section_header(key: Key, label: &str, expanded: bool) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill(); n.size.h = fixed(48.0);
    n.style.padding = Edges { left: 12.0, top: 14.0, right: 8.0, bottom: 0.0 };
    n.style.fill = Some(Fills { normal: rgba(22, 22, 22), hover: Some(rgba(30, 37, 41)), pressed: None, disabled: None, selected: None });
    n.behave = Behave { hover: true, click: true, cursor: Cursor::Hand, ..Behave::default() };
    n.children.push(text(key.child_text("label"), format!("{}  {}", if expanded { "▾" } else { "▸" }, label), MUTED, 11.0, false)); n
}
pub fn status_color(status: Status) -> Color {
    match status { Status::Working => rgba(232, 197, 71), Status::Blocked => rgba(240, 138, 60), Status::Done => rgba(82, 200, 120), Status::Gone => rgba(105, 111, 117), Status::Idle => rgba(27, 167, 233) }
}
fn rail_row(key: Key, title: &str, selected: bool) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill(); n.size.h = fixed(40.0);
    n.flex = Flex { gap: 2.0, align: Align::Center, ..Flex::default() };
    n.style.padding = Edges { left: 6.0, top: 3.0, right: 2.0, bottom: 3.0 };
    n.style.fill = Some(Fills { normal: CLEAR, hover: Some(rgba(28, 43, 50)), pressed: Some(rgba(24, 58, 75)), disabled: None, selected: Some(rgba(13, 52, 73)) });
    n.behave = Behave { hover: true, click: true, selected, cursor: Cursor::Hand, tab_stop: true, tooltip: Some(title.into()), ..Behave::default() };
    n
}
/// The badge of a project in place of the plain plate of a row's first child (the image of `row_item` and `rail_badge`).
pub fn with_badge(mut row: Node, name: &str, icon: Option<&str>) -> Node {
    if let Some(Kind::Leaf(Leaf::Image(spec))) = row.children.first_mut().map(|c| &mut c.kind) { spec.source = super::icons::source(name, icon); }
    row
}
/// A project in the rail: the badge and the status dot, no text.
pub fn rail_badge(key: Key, title: &str, status: Status, selected: bool) -> Node {
    let mut n = rail_row(key, title, selected);
    let mut icon = Node::new(key.child_text("icon"), Kind::Leaf(Leaf::Image(ImageSpec { source: ImageSource::Theme(title.into()), tint: None, round: true })));
    icon.size.w = fixed(32.0); icon.size.h = fixed(32.0);
    n.children.push(icon);
    if status != Status::Gone {
        let mut dot = Node::new(key.child_text("dot"), Kind::Col);
        dot.style.fill = Some(Fills { normal: status_color(status), hover: None, pressed: None, disabled: None, selected: None });
        dot.style.radius = 5.0; dot.size.w = fixed(10.0); dot.size.h = fixed(10.0);
        n.children.push(dot);
    }
    n
}
/// A session in the rail: two or three letters of its name, in the colour of its status.
pub fn rail_letters(key: Key, title: &str, status: Status, selected: bool) -> Node {
    let mut n = rail_row(key, title, selected);
    n.style.padding.left = 8.0;
    let color = if status == Status::Gone { MUTED } else { status_color(status) };
    n.children.push(text(key.child_text("letters"), abbreviation(title), color, 13.0, false));
    n
}
/// The first letters of up to three words; one word gives its first two.
pub fn abbreviation(name: &str) -> String {
    let words: Vec<&str> = name.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    let letters: String = if words.len() >= 2 { words.iter().take(3).filter_map(|w| w.chars().next()).collect() } else { words.first().map(|w| w.chars().take(2).collect()).unwrap_or_default() };
    letters.to_uppercase()
}
pub fn row_item(key: Key, title: &str, subtitle: &str, trailing: &str, status: Status, selected: bool, animated: bool) -> Node {
    let mut n = Node::new(key, Kind::Row);
    n.size.w = fill(); n.size.h = fixed(40.0);
    n.flex = Flex { gap: 7.0, align: Align::Center, ..Flex::default() };
    n.style.padding = Edges { left: 6.0, top: 3.0, right: 8.0, bottom: 3.0 };
    n.style.fill = Some(Fills { normal: CLEAR, hover: Some(rgba(28, 43, 50)), pressed: Some(rgba(24, 58, 75)), disabled: None, selected: Some(rgba(13, 52, 73)) });
    n.behave = Behave { hover: true, click: true, selected, cursor: Cursor::Hand, tab_stop: true, ..Behave::default() };
    let mut icon = Node::new(key.child_text("icon"), Kind::Leaf(Leaf::Image(ImageSpec { source: ImageSource::Theme(title.into()), tint: None, round: true })));
    icon.size.w = fixed(32.0); icon.size.h = fixed(32.0);
    n.children.push(icon);
    let mut labels = Node::new(key.child_text("labels"), Kind::Col);
    labels.size.w = fill(); labels.size.h = fixed(34.0);
    labels.children.push(text(key.child_text("title"), title, rgba(230, 237, 241), 13.0, true));
    labels.children.push(text(key.child_text("subtitle"), subtitle, MUTED, 11.0, true));
    n.children.push(labels);
    let mut right = Node::new(key.child_text("right"), Kind::Col);
    right.size.w = fixed(27.0); right.size.h = fixed(34.0);
    if status == Status::Gone {
        right.children.push(text(key.child_text("time"), trailing, MUTED, 11.0, false));
        n.children.push(right); return n;
    }
    let color = status_color(status);
    let mut dot = if animated && status == Status::Working {
        Node::new(key.child_text("dot"), Kind::Leaf(Leaf::Anim(AnimSpec { asset: 1, running: true, fps: 5 })))
    } else {
        let mut dot = Node::new(key.child_text("dot"), Kind::Col);
        dot.style.fill = Some(Fills { normal: color, hover: None, pressed: None, disabled: None, selected: None });
        dot.style.radius = 5.0; dot
    };
    dot.size.w = fixed(10.0); dot.size.h = fixed(10.0);
    right.children.push(dot); n.children.push(right); n
}

// Fixed-height rows permit a small overscan. Spacers preserve full scroll extent.
pub fn vscroll(key: Key, entries: Vec<(f32, Node)>, offset_px: i32, viewport_px: i32, scale120: u32) -> Node {
    let approximate = visible_range(entries.len(), (40 * scale120 / 120) as i32, offset_px, viewport_px);
    let mut prefix = Vec::with_capacity(entries.len() + 1); prefix.push(0_i32);
    for (height, _) in &entries { prefix.push(prefix.last().copied().unwrap_or(0) + rustam_tree::logical_px(*height, scale120)); }
    let mut start = approximate.start.min(entries.len());
    while start > 0 && prefix[start] > offset_px.saturating_sub(50) { start -= 1; }
    while start + 1 < entries.len() && prefix[start + 1] < offset_px.saturating_sub(50) { start += 1; }
    let mut end = approximate.end.max(start).min(entries.len());
    while end < entries.len() && prefix[end] < offset_px.saturating_add(viewport_px).saturating_add(50) { end += 1; }
    let mut content = Node::new(key.child_text("content"), Kind::Col);
    content.size.w = fill();
    if start > 0 { let mut space = Node::new(key.child_text("before"), Kind::Col); space.size.h = fixed(prefix[start] as f32 * 120.0 / scale120 as f32); content.children.push(space); }
    content.children.extend(entries.into_iter().skip(start).take(end - start).map(|(_, node)| node));
    if end < prefix.len() - 1 { let mut space = Node::new(key.child_text("after"), Kind::Col); space.size.h = fixed((prefix[prefix.len()-1] - prefix[end]) as f32 * 120.0 / scale120 as f32); content.children.push(space); }
    let mut scroll = Node::new(key, Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
    scroll.size.w = fill(); scroll.size.h = fill(); scroll.children.push(content); scroll
}
