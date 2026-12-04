use crate::anim::Players;
use crate::app::{Canvas, Content, Rect};
use crate::term::Pane;
use crate::panel_render::text::TextStyle;
use rustam_tree::{AnimSpec, Color, ImageSource, ImageSpec, Key, Painter, RectPx, Stroke, TermSpec, TextSpec};
use super::icons::{Cache as Icons, Picture as IconPicture};
use super::reader::Thumbs;
use super::text::{LaidTexts, layout};
use super::usage::{Picture, is_ring};

pub fn app_rect(r: RectPx) -> Rect { Rect::new(r.x, r.y, r.right(), r.bottom()) }
pub fn tree_rect(r: Rect) -> RectPx { RectPx { x: r.x0, y: r.y0, w: r.width(), h: r.height() } }
fn color(c: Color, opacity: f32) -> [u8; 4] { [c.r, c.g, c.b, (f32::from(c.a) * opacity.clamp(0.0, 1.0)).round() as u8] }
/// The initials on a plate `side` device pixels wide: 0.4 of the side. `size_px` is logical — the canvas's text engine
/// multiplies it by the scale (`Canvas::draw_text` sets `dpr`) — so the device side is brought back to logical here.
fn plate_style(side: i32, scale120: u32, opacity: f32) -> TextStyle {
    let logical_side = side as f32 * 120.0 / scale120.max(1) as f32;
    TextStyle { family: crate::fonts::UI.into(), size_px: logical_side * 0.4, colour: rustam_style::Role::TextOnStrong.rgba(), tabular_figures: false, bold: true, italic: false, dpr: 1.0, opacity: f64::from(opacity) }
}
/// The stand-in glyph of a theme icon no theme has: `GLYPH_SIZE` logical pixels (the text engine applies the scale).
fn glyph_style(tint: Color, opacity: f32) -> TextStyle {
    TextStyle { family: crate::fonts::UI.into(), size_px: super::theme_icons::GLYPH_SIZE, colour: [tint.r, tint.g, tint.b, tint.a], tabular_figures: false, bold: false, italic: false, dpr: 1.0, opacity: f64::from(opacity) }
}

/// A picture (a badge, a theme icon, the ring) as it is, one pixel for one, from the top left `(x0, y0)` of a square of
/// `side` that cuts it, inside `clip`.
fn square(canvas: &mut Canvas, clip: Rect, (x0, y0): (i32, i32), side: i32, picture: &tiny_skia::Pixmap, opacity: f32) {
    let at = Rect::new(x0, y0, x0 + picture.width() as i32, y0 + picture.height() as i32);
    canvas.with_clip(clip.intersect(Rect::new(x0, y0, x0 + side, y0 + side)), |canvas| canvas.blend_picture(at, picture, opacity));
}

pub struct CanvasPainter<'a, 'b> {
    canvas: &'a mut Canvas<'b>,
    players: &'a mut Players,
    /// The terminal node of the visible tab with the tree id of its leaf.
    pane: Option<(u64, &'a mut Pane)>,
    /// The picture of the usage ring (see `usage.rs`).
    ring: Option<&'a mut Picture>,
    /// The pictures of the project badges (see `icons.rs`); with none, a badge is not drawn.
    icons: Option<&'a mut Icons>,
    /// The pictures of the reader's thumbnails, by the id their text piece names (`ImageSource::Raster`); see `reader.rs`.
    thumbs: Option<&'a Thumbs>,
    /// The picture of the last screen of the shown card (`card_screen.rs`), drawn into the node that names `SCREEN_ASSET`.
    card_screen: Option<&'a tiny_skia::Pixmap>,
    /// The pictures of the thumbnail strips and the viewer (`gallery.rs`), drawn into the nodes that name a gallery id.
    gallery: Option<&'a super::gallery::Gallery>,
    /// The texts laid out by the paints before (`text.rs`); with none, each text is laid out again.
    laid: Option<&'a mut LaidTexts>,
    clips: Vec<Rect>,
    scale120: u32,
    /// The style's `[shape] roundness`, read once for this paint: every corner radius is multiplied by it.
    roundness: f32,
}
impl<'a, 'b> CanvasPainter<'a, 'b> {
    pub fn new(canvas: &'a mut Canvas<'b>, players: &'a mut Players, pane: Option<(u64, &'a mut Pane)>, ring: Option<&'a mut Picture>) -> Self { let scale120 = canvas.scale120(); Self { canvas, players, pane, ring, icons: None, thumbs: None, card_screen: None, gallery: None, laid: None, clips: Vec::new(), scale120, roundness: rustam_style::current().roundness() } }
    pub fn with_icons(mut self, icons: &'a mut Icons) -> Self { self.icons = Some(icons); self }
    pub fn with_thumbs(mut self, thumbs: Option<&'a Thumbs>) -> Self { self.thumbs = thumbs; self }
    pub fn with_card_screen(mut self, picture: Option<&'a tiny_skia::Pixmap>) -> Self { self.card_screen = picture; self }
    pub fn with_gallery(mut self, gallery: &'a super::gallery::Gallery) -> Self { self.gallery = Some(gallery); self }
    pub fn with_laid(mut self, laid: &'a mut LaidTexts) -> Self { self.laid = Some(laid); self }
    /// The badge of a project in `rect` (a square, centred in it): its picture, or the plate with the initials.
    fn badge(&mut self, rect: RectPx, clip: Rect, (name, icon, dim): (&str, Option<&str>, bool), opacity: f32) {
        let side = rect.w.min(rect.h).max(1);
        let (x0, y0) = (rect.x + (rect.w - side) / 2, rect.y + (rect.h - side) / 2);
        let Some(icons) = self.icons.as_deref_mut() else { return };
        let (opacity, scale120) = (opacity.clamp(0.0, 1.0), self.scale120);
        match icons.badge(name, icon, side as u32, dim) {
            IconPicture::Pixels(pixmap) => square(self.canvas, clip, (x0, y0), side, pixmap, opacity),
            IconPicture::Plate { color: [r, g, b], letters, ink } => self.canvas.with_clip(clip, |canvas| {
                let plate = [*r, *g, *b, (255.0 * opacity).round() as u8];
                canvas.rounded_rect(Rect::new(x0, y0, x0 + side, y0 + side), (side / 2) as u32, plate, plate, 0.0);
                let mut st = plate_style(side, scale120, opacity);
                st.colour = [*ink, *ink, *ink, 255];
                let glyph = canvas.measure_text(letters, &st);
                canvas.draw_text(x0 + (side - glyph.w as i32) / 2, y0 + (side - glyph.h as i32) / 2, letters, &st);
            }),
        }
    }
    /// The theme icon `name` in `rect` (a square, centred in it) in `tint`, or `glyph` in that colour when no theme has it.
    fn symbol(&mut self, rect: RectPx, clip: Rect, name: &str, glyph: &str, tint: Color, opacity: f32) {
        let side = rect.w.min(rect.h).max(1);
        let (x0, y0) = (rect.x + (rect.w - side) / 2, rect.y + (rect.h - side) / 2);
        let opacity = opacity.clamp(0.0, 1.0);
        let picture = self.icons.as_deref_mut().and_then(|icons| icons.symbols().picture(name, side as u32, self.scale120, [tint.r, tint.g, tint.b]));
        let alpha = f32::from(tint.a) / 255.0 * opacity;
        match picture {
            Some(pixmap) => square(self.canvas, clip, (x0, y0), side, pixmap, alpha),
            None => {
                let st = glyph_style(tint, opacity);
                self.canvas.with_clip(clip, |canvas| {
                    let drawn = canvas.measure_text(glyph, &st);
                    canvas.draw_text(rect.x + (rect.w - drawn.w as i32) / 2, rect.y + (rect.h - drawn.h as i32) / 2, glyph, &st);
                });
            }
        }
    }
    fn clip(&self) -> Rect { self.clips.last().copied().unwrap_or(Rect::new(0, 0, i32::MAX, i32::MAX)) }
    // Radii and stroke widths in the tree are logical; the canvas works in device pixels.
    fn device(&self, logical: f32) -> u32 { (logical * self.scale120 as f32 / 120.0).ceil().max(0.0) as u32 }
    /// A corner radius of a fill or a stroke of the tree, in device pixels: the style's roundness is the one factor of all.
    fn corner(&self, logical: f32) -> u32 { self.device(logical * self.roundness) }
}
impl Painter for CanvasPainter<'_, '_> {
    fn push_clip(&mut self, rect: RectPx, _round: Option<f32>) {
        let next = self.clip().intersect(app_rect(rect)); self.clips.push(next);
    }
    fn pop_clip(&mut self) { self.clips.pop(); }
    fn fill(&mut self, rect: RectPx, c: Color, radius: f32, opacity: f32) {
        let clip = self.clip(); let radius = self.corner(radius);
        self.canvas.with_clip(clip, |canvas| {
            if radius > 0 { canvas.rounded_rect(app_rect(rect), radius, color(c, opacity), color(c, opacity), 0.0); }
            else { canvas.fill_rect(app_rect(rect), color(c, opacity)); }
        });
    }
    fn stroke(&mut self, rect: RectPx, stroke: &Stroke, radius: f32, opacity: f32) {
        let clip = self.clip(); let transparent = [0, 0, 0, 0];
        // The line keeps its part of a pixel (the ring's 1.2 px); the canvas covers that part of the edge pixel.
        let (radius, width) = (self.corner(radius), (stroke.width * self.scale120 as f32 / 120.0).max(1.0));
        self.canvas.with_clip(clip, |canvas| canvas.rounded_rect(app_rect(rect), radius, transparent, color(stroke.color, opacity), width));
    }
    /// The line is as thick as the scale makes its logical width (1 px of the old hub's CSS is 1.5 px at 150 %).
    fn underline(&mut self, rect: RectPx, stroke: &Stroke, opacity: f32) {
        let h = rustam_tree::logical_px(stroke.width, self.scale120).clamp(1, rect.h.max(1));
        self.fill(RectPx { x: rect.x, y: rect.y + rect.h - h, w: rect.w, h }, stroke.color, 0.0, opacity);
    }
    /// `rect` is the content box of the leaf; the tree has already cut the drawing at the leaf's own edge (its padding
    /// stays drawable, as a CSS overflow is cut at the padding box).
    fn text(&mut self, rect: RectPx, spec: &TextSpec, opacity: f32) {
        // A field's text that scrolls to its caret (`Caret::scroll`) is cut at its own box, as a GTK entry's text area.
        let clip = if !spec.wrap && spec.caret.is_some_and(|c| c.scroll.is_some()) { self.clip().intersect(app_rect(rect)) } else { self.clip() };
        let scale120 = self.scale120;
        let canvas = &mut *self.canvas;
        let fresh;
        let (lines, bottoms) = match self.laid.as_deref_mut() {
            Some(laid) => { let (l, b) = laid.get(spec, Some(rect.w), scale120, || layout(spec, Some(rect.w), scale120, |s, st| canvas.measure_text(s, st))); (l, b.as_slice()) }
            None => { fresh = layout(spec, Some(rect.w), scale120, |s, st| canvas.measure_text(s, st)); (&fresh, &[][..]) }
        };
        let thumbs = self.thumbs;
        // A piece whose line is above or below the painted area is not drawn: drawing a piece shapes it and puts its glyphs
        // on a picture of their own before the cut (`Canvas::draw_text`). The text glyphs stand inside their line; 2 px of room.
        let outside = |i: usize, piece: &super::text::Piece| bottoms.get(i).is_some_and(|&bottom| rect.y + bottom + 2 < clip.y0 || rect.y + piece.y - 2 >= clip.y1);
        self.canvas.with_clip(clip, |canvas| {
            // The caret: a line over the text at its place from the same layout (`caret::line`), drawn after the text.
            let caret = spec.caret.filter(|c| c.color.a > 0).and_then(|c| Some((super::caret::line(lines, (rect.x, rect.y), scale120)?, c.color)));
            // The selection: its ground under the selected text, from the same layout (GTK's `selection` node), drawn first.
            if let Some((_, _, ground)) = spec.caret.and_then(|c| c.selection) {
                for b in super::text::selection_boxes(lines, (rect.x, rect.y)) { canvas.fill_rect(b, color(ground, opacity)); }
            }
            for (i, piece) in lines.pieces.iter().enumerate() {
                if outside(i, piece) { continue; }
                // A picture in the text: the reader's thumbnail, drawn from its pixels (nearest pixel) into its piece.
                if let Some(image) = &piece.span.image {
                    let ImageSource::Raster(id) = &image.source else { continue };
                    let Some(pixmap) = thumbs.and_then(|t| t.get(id)) else { continue };
                    let (w, h) = (rustam_tree::logical_px(image.width, scale120).max(1), rustam_tree::logical_px(image.height, scale120).max(1));
                    let (x0, y0) = (rect.x + piece.x, rect.y + piece.y);
                    canvas.blend_picture(Rect::new(x0, y0, x0 + w, y0 + h), pixmap, opacity);
                    continue;
                }
                let st = super::text::style(&piece.span, opacity);
                canvas.draw_text(rect.x + piece.x, rect.y + piece.y, &piece.text, &st);
            }
            if let Some((line, c)) = caret { canvas.fill_rect(line, color(c, opacity)); }
        });
    }
    fn image(&mut self, rect: RectPx, spec: &ImageSpec, opacity: f32) {
        let clip = self.clip().intersect(app_rect(rect));
        if is_ring(&spec.source) {
            // The ring is a picture made from the data (see `usage.rs`); it is blended pixel by pixel, centred in its leaf.
            let side = rect.w.min(rect.h).max(1);
            let Some(pixmap) = self.ring.as_mut().and_then(|ring| ring.pixmap(side as u32)) else { return };
            let (x0, y0) = (rect.x + (rect.w - side) / 2, rect.y + (rect.h - side) / 2);
            square(self.canvas, clip, (x0, y0), side, pixmap, opacity);
            return;
        }
        if super::settings_style::is_palette(&spec.source) {
            // The square or the strip of the palette: worked out from the number in the source, one pixel for one, in the leaf's box.
            if let Some(pixmap) = super::settings_style::picture(&spec.source, rect.w.max(1) as u32, rect.h.max(1) as u32) {
                self.canvas.with_clip(clip, |canvas| canvas.blend_picture(app_rect(rect), &pixmap, opacity));
            }
            return;
        }
        if super::card_screen::is_screen(&spec.source) {
            // The last screen of the shown card: its pixels into the node's box (the view sized the box to the picture or
            // to the room, keeping the aspect).
            if let Some(pixmap) = self.card_screen { self.canvas.with_clip(clip, |canvas| canvas.blend_picture(app_rect(rect), pixmap, opacity)); }
            return;
        }
        if let ImageSource::Raster(id) = spec.source.clone() && super::gallery::is_gallery_id(id) {
            // A thumbnail or the viewer's picture: fitted into the leaf keeping its aspect, centred (nothing until it is made).
            if let Some(pixmap) = self.gallery.and_then(|g| g.pixmap(id)) {
                let at = super::gallery::fit(rect, pixmap.width(), pixmap.height());
                self.canvas.with_clip(clip, |canvas| canvas.blend_picture(app_rect(at), pixmap, opacity));
            }
            return;
        }
        if let Some(section) = super::icons::Section::of(&spec.source) {
            // A project section's picture: the old hub's PNG at the leaf's side, centred in it.
            let side = rect.w.min(rect.h).max(1);
            let (x0, y0) = (rect.x + (rect.w - side) / 2, rect.y + (rect.h - side) / 2);
            let Some(pixmap) = self.icons.as_deref_mut().and_then(|icons| icons.section(section, side as u32)) else { return };
            square(self.canvas, clip, (x0, y0), side, pixmap, opacity);
            return;
        }
        if let Some(chevron) = super::icons::Chevron::of(&spec.source) {
            // A column's fold toggle: the old hub's drawn chevron at the leaf's side, centred, in the tint.
            let side = rect.w.min(rect.h).max(1);
            let (x0, y0) = (rect.x + (rect.w - side) / 2, rect.y + (rect.h - side) / 2);
            let tint = spec.tint.unwrap_or(rustam_style::Role::Text.color());
            let Some(pixmap) = self.icons.as_deref_mut().and_then(|icons| icons.chevron(chevron, side as u32, [tint.r, tint.g, tint.b])) else { return };
            square(self.canvas, clip, (x0, y0), side, pixmap, opacity * f32::from(tint.a) / 255.0);
            return;
        }
        if let Some(arrow) = super::icons::Arrow::of(&spec.source) {
            // A menu's arrow: drawn at the leaf's own size, its edge as wide as the menu's (`stroke`).
            let scale120 = self.scale120;
            let Some(pixmap) = self.icons.as_deref_mut().and_then(|icons| icons.arrow(arrow, rect.w.max(1) as u32, rect.h.max(1) as u32, scale120)) else { return };
            self.canvas.with_clip(clip, |canvas| canvas.blend_picture(app_rect(rect), pixmap, opacity));
            return;
        }
        if let ImageSource::Theme(text) = &spec.source && let Some((name, glyph)) = super::theme_icons::decode(text) {
            self.symbol(rect, clip, name, glyph, spec.tint.unwrap_or(rustam_style::Role::Text.color()), opacity);
            return;
        }
        if let ImageSource::Theme(text) = &spec.source && let Some(badge) = super::icons::decode_badge(text) {
            self.badge(rect, clip, badge, opacity);
            return;
        }
        let bg = spec.tint.unwrap_or(rustam_style::Role::IconPlate.color());
        let initial = match &spec.source { ImageSource::Theme(s) => s.chars().next().unwrap_or('?').to_uppercase().to_string(), _ => "?".into() };
        let radius = self.device(if spec.round { 7.0 } else { 2.0 });
        // Placeholder plate: raster and SVG icons arrive in a later step.
        self.canvas.with_clip(clip, |canvas| {
            canvas.rounded_rect(app_rect(rect), radius, color(bg, opacity), color(bg, opacity), 0.0);
            let st = TextStyle { family: crate::fonts::UI.into(), size_px: 13.0, colour: rustam_style::Role::IconLetter.rgba(), tabular_figures: false, bold: true, italic: false, dpr: 1.0, opacity: opacity as f64 };
            let glyph = canvas.measure_text(&initial, &st);
            canvas.draw_text(rect.x + (rect.w - glyph.w as i32) / 2, rect.y + (rect.h - glyph.h as i32) / 2, &initial, &st);
        });
    }
    fn anim(&mut self, _rect: RectPx, _spec: &AnimSpec, key: Key, opacity: f32) {
        let clip = self.clip();
        self.canvas.with_clip(clip, |canvas| self.players.draw(key.0, canvas, &[clip], opacity));
    }
    fn term(&mut self, rect: RectPx, spec: &TermSpec, damage: RectPx) {
        let clip = self.clip();
        // The node draws itself inside its own rectangle; with no node for this leaf the area is plain background.
        match &mut self.pane {
            Some((id, pane)) if *id == spec.id => {
                let part = clip.intersect(app_rect(damage));
                if !part.empty() { self.canvas.with_clip(clip, |canvas| pane.draw(canvas, &[part])); }
            }
            _ => self.canvas.with_clip(clip, |canvas| canvas.fill_rect(app_rect(rect), rustam_style::Role::Ground.rgba())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Cx, Size};
    use std::{cell::RefCell, path::Path, rc::Rc};

    /// The device size of `text` in `style`, measured as the canvas measures and draws it at `scale120`.
    fn measured(text: &str, style: &TextStyle, scale120: u32) -> Size {
        let fonts = Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap()));
        Cx::with_text(fonts, scale120, std::time::Instant::now()).measure_text(text, style)
    }
    /// The style's `[shape] roundness` is the one factor of the corner radii of fills and strokes: 0 is square, 1 is as the
    /// tree asks, 3 rounds three times as much (the painter reads it once when it is made, for the paint).
    #[test]
    fn the_styles_roundness_multiplies_the_corner_radius_of_a_fill_and_a_stroke() {
        let Ok(mut fonts) = crate::fonts::Fonts::new(Some("DejaVu Sans")) else { eprintln!("skipped: no fonts"); return };
        // the alpha at the corner pixel (0, 0) and at (2, 2): a radius of 8 leaves (0, 0) clear and reaches (2, 2); a radius
        // of 24 (three times 8) clears both; no radius covers the corner
        let mut painted = |roundness: &str, stroke: bool| -> (u8, u8) {
            rustam_style::set(rustam_style::Style::from_text("t", &format!("[shape]\nroundness = {roundness}\n")).0);
            let mut data = vec![0u8; 40 * 40 * 4];
            let mut canvas = Canvas::new(crate::app::Target { data: &mut data, w: 40, h: 40 }, &mut fonts, 120);
            let mut players = Players::new(std::time::Instant::now(), std::sync::Arc::default());
            let mut painter = CanvasPainter::new(&mut canvas, &mut players, None, None);
            let rect = RectPx { x: 0, y: 0, w: 40, h: 40 };
            let white = Color { r: 255, g: 255, b: 255, a: 255 };
            if stroke { painter.stroke(rect, &Stroke { color: white, width: 2.0 }, 8.0, 1.0); } else { painter.fill(rect, white, 8.0, 1.0); }
            drop(painter);
            (data[3], data[(2 * 40 + 2) * 4 + 3])
        };
        let (square, as_asked, round) = (painted("0", false), painted("1", false), painted("3", false));
        assert_eq!((square.0 > 0, as_asked.0, as_asked.1 > 0, round), (true, 0, true, (0, 0)), "fill: {square:?} {as_asked:?} {round:?}");
        let (square, as_asked, round) = (painted("0", true), painted("1", true), painted("3", true));
        assert_eq!((square.0 > 0, as_asked.0, as_asked.1 > 0, round), (true, 0, true, (0, 0)), "stroke: {square:?} {as_asked:?} {round:?}");
    }
    /// At 1.4 the plate's initials and the stand-in glyph grow 1.4 times with the plate, not 1.4² (the engine applies the
    /// scale; the size handed to it is logical).
    #[test]
    fn the_plate_initials_and_the_stand_in_glyph_grow_once_with_the_scale() {
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let near = |a: u32, b: f32, what: &str| assert!((a as f32 - b).abs() <= 2.0, "{what}: {a} device px, want {b}");
        // A 40-logical plate: 40 device px at 1.0, 56 at 1.4.
        let (plate, plate14) = (measured("AB", &plate_style(40, 120, 1.0), 120), measured("AB", &plate_style(56, 168, 1.0), 168));
        near(plate14.h, plate.h as f32 * 1.4, "initials' height");
        near(plate14.w, plate.w as f32 * 1.4, "initials' width");
        let (glyph, glyph14) = (measured("?", &glyph_style(rustam_style::Role::Text.color(), 1.0), 120), measured("?", &glyph_style(rustam_style::Role::Text.color(), 1.0), 168));
        near(glyph14.h, glyph.h as f32 * 1.4, "stand-in glyph's height");
    }
}
