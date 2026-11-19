//! Device-pixel terminal cell rasterizer. The caller owns the row buffer: opaque pixels in byte order R, G, B, A
//! (A = 255), the order of the window's canvas, so the picture is copied into it row by row without a swap.
mod drawing;

use std::collections::HashMap;
use std::path::PathBuf;
use freetype::{Library, bitmap::PixelMode, face::LoadFlag};
use rustam_panel::render::text::{fc, ft};

pub struct FontSpec { pub family: String, pub px: f64 }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Metrics { pub cell_w: u32, pub cell_h: u32, pub baseline: u32 }
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Underline { None, Single, Double, Curly, Dotted, Dashed }
pub struct Cell<'a> {
    pub col: u16, pub c: char, pub extra: &'a [char], pub fg: [u8; 3], pub bg: [u8; 3],
    pub bold: bool, pub italic: bool, pub underline: Underline, pub strike: bool, pub wide: bool,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape { Block, Beam, Underline, HollowBlock }
/// `color` fills the cursor; `text` is the colour of the character under a block cursor (VTE's cursor foreground).
#[derive(Clone, Copy, Debug)]
pub struct CursorPaint { pub col: u16, pub shape: CursorShape, pub color: [u8; 3], pub text: [u8; 3], pub wide: bool }

struct FontFace { path: PathBuf, index: i32, qt: Option<ft::QtFace> }
#[derive(Clone, Copy, Hash, Eq, PartialEq)]
struct Key { face: usize, ch: char, bold: bool, italic: bool }
enum GlyphImage { Mask { w: usize, h: usize, left: i32, top: i32, data: Vec<u8> },
    Color { w: usize, h: usize, left: i32, top: i32, data: Vec<u8> }, Empty }

pub struct Glyphs {
    spec: FontSpec, metrics: Metrics, config: fc::FcConfig, faces: Vec<FontFace>,
    styles: [usize; 4], fallback: HashMap<char, Option<usize>>, cache: HashMap<Key, GlyphImage>,
}

impl Glyphs {
    pub fn new(spec: FontSpec) -> Result<Self, String> {
        if !spec.px.is_finite() || spec.px <= 0.0 { return Err("font size must be positive and finite".into()); }
        let config = fc::FcConfig::current();
        // `spec.family` may be a fontconfig pattern with style properties ("Consolas:bold"): the faces are matched by
        // the whole pattern, the rendering settings are asked for the family alone.
        let family_only = spec.family.split(':').next().unwrap_or(&spec.family).to_string();
        let regular = fc::match_pattern(&config, &spec.family).ok_or("fontconfig found no primary font")?;
        let settings = fc::FontSettings::query(&config, &family_only, spec.px, Some((&regular.file, regular.index))).resolve(1.0);
        let qt = ft::QtFace::new_indexed(&regular.file, regular.index, spec.px, settings, false).map_err(|e| format!("primary font: {e:?}"))?;
        let m = qt.glyph_index('M').or_else(|| qt.glyph_index('0')).ok_or("primary font has no M or 0")?;
        let metrics = Metrics { cell_w: ((qt.advance(m, 0) as f64 / 64.0).ceil() as u32).max(1),
            cell_h: ((qt.ascent() + qt.descent() + qt.leading()).ceil() as u32).max(1),
            baseline: (qt.ascent().ceil() as u32) };
        let mut faces = vec![FontFace { path: regular.file.clone(), index: regular.index, qt: Some(qt) }];
        let mut styles = [0; 4];
        for (i, suffix) in [(1, ":bold"), (2, ":italic"), (3, ":bold:italic")] {
            let Some(found) = fc::match_pattern(&config, &format!("{}{suffix}", spec.family)) else { continue };
            if found.file == regular.file && found.index == regular.index && i != 1 { continue; }
            if let Some(pos) = faces.iter().position(|f| f.path == found.file && f.index == found.index) {
                styles[i] = pos; continue;
            }
            let s = fc::FontSettings::query(&config, &family_only, spec.px, Some((&found.file, found.index))).resolve(1.0);
            if let Ok(face) = ft::QtFace::new_indexed(&found.file, found.index, spec.px, s, i == 1 || i == 3) {
                styles[i] = faces.len(); faces.push(FontFace { path: found.file, index: found.index, qt: Some(face) });
            }
        }
        if styles[3] == 0 { styles[3] = styles[1]; }
        Ok(Self { spec, metrics, config, faces, styles, fallback: HashMap::new(), cache: HashMap::new() })
    }

    pub fn metrics(&self) -> Metrics { self.metrics }
    pub fn cache_len(&self) -> usize { self.cache.len() }

    fn face_for(&mut self, ch: char, style: usize) -> Option<usize> {
        if is_emoji(ch) {
            if let Some(&id) = self.fallback.get(&ch) { return id; }
            if let Some(id) = self.choose_fallback(ch, "emoji") { self.fallback.insert(ch, Some(id)); return Some(id); }
        }
        let primary = self.styles[style];
        if self.faces[primary].qt.as_ref().and_then(|f| f.glyph_index(ch)).is_some() { return Some(primary); }
        if let Some(&id) = self.fallback.get(&ch) { return id; }
        let family = self.spec.family.split(':').next().unwrap_or(&self.spec.family).to_string();
        let chosen = self.choose_fallback(ch, &family);
        self.fallback.insert(ch, chosen);
        chosen
    }

    fn choose_fallback(&mut self, ch: char, family: &str) -> Option<usize> {
        let mut chosen = None;
        for (path, index) in fc::fallback_for(&self.config, family, ch) {
            let id = if let Some(id) = self.faces.iter().position(|f| f.path == path && f.index == index) { id } else {
                let s = fc::FontSettings::query(&self.config, family, self.spec.px, Some((&path, index))).resolve(1.0);
                let qt = ft::QtFace::new_indexed(&path, index, self.spec.px, s, false).ok();
                let id = self.faces.len(); self.faces.push(FontFace { path, index, qt }); id
            };
            if self.faces[id].qt.as_ref().and_then(|f| f.glyph_index(ch)).is_some() || has_glyph(&self.faces[id], ch) {
                chosen = Some(id); break;
            }
        }
        chosen
    }

    fn image(&mut self, face: usize, ch: char, bold: bool, italic: bool) -> &GlyphImage {
        let key = Key { face, ch, bold, italic };
        if !self.cache.contains_key(&key) {
            if self.cache.len() >= 4096 { self.cache.clear(); }
            let font = &self.faces[face];
            let img = color_bitmap(font, ch, self.metrics.cell_h).or_else(|| {
                let qt = font.qt.as_ref()?;
                let idx = qt.glyph_index(ch)?;
                let bitmap = qt.bitmap(idx, 1.0, 0)?;
                Some(GlyphImage::Mask { w: bitmap.width, h: bitmap.rows, left: bitmap.left, top: bitmap.top, data: bitmap.data })
            }).unwrap_or(GlyphImage::Empty);
            self.cache.insert(key, img);
        }
        &self.cache[&key]
    }

    /// Paint one opaque row in byte order R, G, B, A (A = 255). A short buffer is left untouched.
    pub fn paint_row(&mut self, buf: &mut [u8], cols: u16, default_bg: [u8; 3], cells: &[Cell<'_>], cursor: Option<CursorPaint>) {
        let m = self.metrics;
        let len = cols as usize * m.cell_w as usize * m.cell_h as usize * 4;
        if buf.len() < len { return; }
        let buf = &mut buf[..len];
        for p in buf.as_chunks_mut::<4>().0 { p.copy_from_slice(&[default_bg[0], default_bg[1], default_bg[2], 255]); }
        for cell in cells {
            if cell.col >= cols { continue; }
            let width = if cell.wide { 2 } else { 1 };
            let x = cell.col as u32 * m.cell_w;
            drawing::rect(buf, cols, m, x, 0, (x + width * m.cell_w).min(cols as u32 * m.cell_w), m.cell_h, cell.bg);
        }
        if let Some(cur) = cursor.filter(|c| c.col < cols && c.shape == CursorShape::Block) {
            let x = cur.col as u32 * m.cell_w;
            drawing::cursor(buf, cols, m, x, if cur.wide { 2 } else { 1 }, cur.shape, cur.color);
        }
        for cell in cells {
            if cell.col >= cols { continue; }
            let x = cell.col as u32 * m.cell_w;
            let width = if cell.wide { 2 } else { 1 };
            let under_block = cursor.filter(|c| c.col == cell.col && c.shape == CursorShape::Block);
            let fg = under_block.map_or(cell.fg, |c| c.text);
            if drawing::special(buf, cols, m, x, cell.c, fg, cell.bg) {
                // special glyphs occupy the exact cell area
            } else {
                self.paint_char(buf, cols, x, width, cell.c, fg, cell.bold, cell.italic);
            }
            for &ch in cell.extra { self.paint_char(buf, cols, x, width, ch, fg, cell.bold, cell.italic); }
            drawing::decoration(buf, cols, m, x, width, cell.underline, cell.strike, fg);
        }
        if let Some(cur) = cursor.filter(|c| c.col < cols && c.shape != CursorShape::Block) {
            let x = cur.col as u32 * m.cell_w;
            let w = if cur.wide { 2 } else { 1 };
            drawing::cursor(buf, cols, m, x, w, cur.shape, cur.color);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_char(&mut self, buf: &mut [u8], cols: u16, x: u32, cells: u32, ch: char, fg: [u8; 3], bold: bool, italic: bool) {
        if ch == ' ' || ch == '\0' { return; }
        let style = usize::from(bold) + usize::from(italic) * 2;
        let Some(id) = self.face_for(ch, style) else { drawing::missing(buf, cols, self.metrics, x, fg); return; };
        let m = self.metrics;
        let img = self.image(id, ch, bold, italic);
        let area_w = m.cell_w * cells;
        let (w, h, left, top) = match img { GlyphImage::Mask { w,h,left,top,.. } | GlyphImage::Color { w,h,left,top,.. } => (*w,*h,*left,*top), GlyphImage::Empty => return };
        let start_x = x as i32 + if cells == 2 { ((area_w as i32 - w as i32) / 2).max(0) } else { left.max(0) };
        let start_y = if matches!(img, GlyphImage::Color { .. }) { (m.cell_h as i32-h as i32)/2 } else { m.baseline as i32 - top };
        for sy in 0..h { for sx in 0..w {
            let dx = start_x + sx as i32; let dy = start_y + sy as i32;
            if dx < x as i32 || dx >= (x + area_w).min(cols as u32 * m.cell_w) as i32 || dy < 0 || dy >= m.cell_h as i32 { continue; }
            let off = (dy as usize * cols as usize * m.cell_w as usize + dx as usize) * 4;
            match img {
                GlyphImage::Mask { w, data, .. } => blend(&mut buf[off..off+4], [fg[0],fg[1],fg[2],255], data[sy * w + sx]),
                // FreeType's colour images are B, G, R, A: channel k of the row is byte 2-k of the image
                GlyphImage::Color { w, data, .. } => { let p = &data[(sy*w+sx)*4..][..4]; let inv=255-p[3] as u16;
                    for k in 0..3 { buf[off+k]=(p[2-k] as u16+(buf[off+k] as u16*inv+127)/255).min(255) as u8; } },
                GlyphImage::Empty => {}
            }
        }}
    }
}

fn has_glyph(font: &FontFace, ch: char) -> bool {
    let Ok(lib) = Library::init() else { return false };
    let Ok(face) = lib.new_face(&font.path, font.index as isize) else { return false };
    face.get_char_index(ch as usize).is_some()
}

fn is_emoji(ch: char) -> bool { matches!(ch as u32, 0x2600..=0x27bf | 0x1f000..=0x1faff) }

fn color_bitmap(font: &FontFace, ch: char, cell_h: u32) -> Option<GlyphImage> {
    let lib = Library::init().ok()?;
    let face = lib.new_face(&font.path, font.index as isize).ok()?;
    if !face.has_color() { return None; }
    let idx = face.get_char_index(ch as usize)?;
    let raw = face.raw();
    if raw.num_fixed_sizes > 0 {
        let strikes = unsafe { std::slice::from_raw_parts(raw.available_sizes, raw.num_fixed_sizes as usize) };
        let choice = strikes.iter().enumerate().filter(|(_, s)| s.height >= cell_h as i16)
            .min_by_key(|(_, s)| s.height).or_else(|| strikes.iter().enumerate().max_by_key(|(_, s)| s.height))?.0;
        face.select_size(choice as i32).ok()?;
    } else { face.set_pixel_sizes(0, cell_h).ok()?; }
    face.load_glyph(idx, LoadFlag::COLOR | LoadFlag::DEFAULT).ok()?;
    let slot = face.glyph();
    if slot.bitmap().pixel_mode().ok()? != PixelMode::Bgra { slot.render_glyph(freetype::RenderMode::Normal).ok()?; }
    let bmp = slot.bitmap();
    if bmp.pixel_mode().ok()? != PixelMode::Bgra { return None; }
    let (w,h,pitch) = (bmp.width() as usize,bmp.rows() as usize,bmp.pitch().unsigned_abs() as usize);
    if w == 0 || h == 0 { return None; }
    let mut data = Vec::with_capacity(w*h*4);
    for y in 0..h { data.extend_from_slice(&bmp.buffer()[y*pitch..y*pitch+w*4]); }
    let target_h = h.min(cell_h as usize).max(1);
    if target_h < h {
        let target_w = (w*target_h/h).max(1);
        let mut scaled = vec![0; target_w*target_h*4];
        for y in 0..target_h { for x in 0..target_w {
            let (x0,x1) = (x*w/target_w, ((x+1)*w/target_w).max(x*w/target_w+1));
            let (y0,y1) = (y*h/target_h, ((y+1)*h/target_h).max(y*h/target_h+1));
            let mut sum = [0u32;4]; let n = ((x1-x0)*(y1-y0)) as u32;
            for yy in y0..y1 { for xx in x0..x1 { for k in 0..4 { sum[k] += data[(yy*w+xx)*4+k] as u32; } } }
            for k in 0..4 { scaled[(y*target_w+x)*4+k] = (sum[k]/n) as u8; }
        }}
        return Some(GlyphImage::Color { w: target_w, h: target_h, left: 0, top: target_h as i32, data: scaled });
    }
    Some(GlyphImage::Color { w, h, left: slot.bitmap_left(), top: slot.bitmap_top(), data })
}

fn blend(dst: &mut [u8], color: [u8;4], alpha: u8) {
    let a = alpha as u16; let inv = 255-a;
    for k in 0..3 { dst[k] = ((color[k] as u16*a + dst[k] as u16*inv + 127)/255) as u8; }
}

/// A colour picture of one character: `size` x `size` pixels, premultiplied RGBA, row after row.
pub struct ColorPicture { pub size: u32, pub rgba: Vec<u8> }

/// The colour image of `ch` (an emoji) from the colour font fontconfig picks for the family "emoji", fitted into a
/// `size` square and centred (shrunk when the font's image is larger, never enlarged). `None`: no font has a colour image of `ch`.
pub fn color_picture(ch: char, size: u32) -> Option<ColorPicture> {
    if size == 0 { return None; }
    let config = fc::FcConfig::current();
    fc::fallback_for(&config, "emoji", ch).into_iter().find_map(|(path, index)| {
        let font = FontFace { path, index, qt: None };
        match color_bitmap(&font, ch, size) {
            Some(GlyphImage::Color { w, h, data, .. }) => Some(fit_square(w, h, &data, size)),
            _ => None,
        }
    })
}

/// A BGRA image (premultiplied, as FreeType makes it) put into an `n` square as premultiplied RGBA.
fn fit_square(w: usize, h: usize, bgra: &[u8], n: u32) -> ColorPicture {
    let n = n as usize;
    let long = w.max(h);
    let (tw, th) = if long > n { ((w * n / long).max(1), (h * n / long).max(1)) } else { (w, h) };
    let (ox, oy) = ((n - tw) / 2, (n - th) / 2);
    let mut rgba = vec![0u8; n * n * 4];
    for y in 0..th { for x in 0..tw {
        let (x0, y0) = (x * w / tw, y * h / th);
        let (x1, y1) = (((x + 1) * w / tw).max(x0 + 1), ((y + 1) * h / th).max(y0 + 1));
        let count = ((x1 - x0) * (y1 - y0)) as u32;
        let mut sum = [0u32; 4];
        for yy in y0..y1 { for xx in x0..x1 { for (k, s) in sum.iter_mut().enumerate() { *s += u32::from(bgra[(yy * w + xx) * 4 + k]); } } }
        let at = ((oy + y) * n + ox + x) * 4;
        let avg = |k: usize| (sum[k] / count) as u8;
        rgba[at..at + 4].copy_from_slice(&[avg(2), avg(1), avg(0), avg(3)]);
    }}
    ColorPicture { size: n as u32, rgba }
}

#[doc(hidden)]
pub fn test_paint_special(buf: &mut [u8], cell_w: u32, cell_h: u32, ch: char) {
    if buf.len() < cell_w as usize * cell_h as usize * 4 { return; }
    drawing::special(buf, 1, Metrics { cell_w, cell_h, baseline: cell_h*3/4 }, 0, ch, [255;3], [0;3]);
}
