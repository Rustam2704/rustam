//! Text: shaping and drawing of the panel's fallback texts and workspace digits, plus the `sky_text.py` helpers.
//!
//! Step 1.3a-fix (owner rejection of D-1.6-1 "text raster != Qt"): the pixels now come from FreeType called the way Qt calls
//! it (`QFontEngineFT`, see `ft.rs`: hint style by the DPR rule, load flags, design or hinted advances, subpixel positions, fake
//! bold by `FT_GlyphSlot_Embolden`, scale by FreeType's transform, `blend_pixel` without gamma). Shaping (glyph ids) is
//! cosmic-text (harfrust); the advances are FreeType's, as Qt replaces HarfBuzz's with the font engine's. The faces used by the panel
//! (Diablo, Diablo Cyr) have no GPOS/kern, so no pair adjustment is lost.
//!
//! The glyph OUTLINE drawing through tiny-skia stays available (`Raster::Outline`, used by `glyphs.rs` paths).

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use cosmic_text::{
    Attrs, Buffer, Command, Family, FeatureTag, FontFeatures, FontSystem, Metrics, Shaping,
    SwashCache,
};
use tiny_skia::{Color, FillRule, Paint, PathBuilder, Pixmap, Transform};

pub mod fc;
pub mod ft;
use fc::{EngineSettings, FcConfig, FontSettings};
use ft::{GlyphBitmap, QtFace, blend_pixel, pen_premultiplied};

/// Which rasteriser draws the glyphs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Raster {
    /// FreeType as Qt calls it (the default of the panel).
    Freetype,
    /// glyph outlines filled by tiny-skia (unhinted vector).
    Outline,
}

/// How a run of text looks: the font family as the font database names it, LOGICAL size in px, colour, features.
#[derive(Clone, Debug, PartialEq)]
pub struct TextStyle {
    pub family: String,
    /// Logical pixel size (`pointSize * 96 / 72`): Qt lays text out and sizes the face at the logical size.
    pub size_px: f32,
    pub colour: [u8; 4],
    /// `font.features: {"tnum": 1}` (the workspace digits).
    pub tabular_figures: bool,
    /// `font.bold` (weight 700): the family's bold file when one is loaded (see [`TextEngine::file_for`]), else synthesised by
    /// `FT_GlyphSlot_Embolden` for a face without a bold style.
    pub bold: bool,
    /// `font.italic`: the family's italic (or oblique) file when one is loaded, else the upright face slanted by
    /// `FT_GlyphSlot_Oblique` (what Qt does for a face without an italic style).
    pub italic: bool,
    /// Device pixels per logical pixel (`QT_SCALE_FACTOR` / the output scale).
    pub dpr: f64,
    /// Item opacity (`Item.opacity`): Qt multiplies the pen alpha by `(int)(opacity * 256) / 256`.
    pub opacity: f64,
}

/// One glyph of a shaped line: index and pen position in 26.6 logical px from the item origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct PlacedGlyph {
    id: u32,
    x: i64,
    face: usize,
}

struct LoadedFile {
    family: String,
    path: PathBuf,
    index: i32,
    id: cosmic_text::fontdb::ID,
    /// The face is a bold style: fontdb's weight of the face (OS/2 `usWeightClass`) is >= 700 (`QFont::Bold`).
    bold: bool,
    /// fontdb's weight of the face (OS/2 `usWeightClass`) and whether it is an italic or oblique face: among many faces of
    /// one family (a collection such as Inter.ttc: Thin to Black, each upright and italic) they choose the one a style means.
    weight: u16,
    italic: bool,
    /// fontdb's style of the face, handed to the shaper with `weight` (see [`TextEngine::shape_ids`]).
    slant: cosmic_text::Style,
}
impl LoadedFile {
    fn of(face: &cosmic_text::fontdb::FaceInfo, path: &Path) -> Option<Self> {
        let (name, _) = face.families.first()?;
        Some(Self {
            family: name.clone(),
            path: path.to_path_buf(),
            index: face.index as i32,
            id: face.id,
            bold: face.weight.0 >= 700,
            weight: face.weight.0,
            italic: face.style != cosmic_text::fontdb::Style::Normal,
            slant: face.style,
        })
    }
}

/// A shaped single line.
pub struct Run {
    /// Logical width of the item (`implicitWidth`): the sum of the advances.
    pub width: f64,
    /// Logical distance from the top of the item to the baseline (the ascent).
    pub baseline: f64,
    /// Logical height of the item (ascent + descent: `QTextLine` height).
    pub height: f64,
    glyphs: Vec<PlacedGlyph>,
    font: usize,
}

impl Run {
    /// Device size of the picture Qt grabs for an item of this run's size (`grabToImage`: the logical size times the DPR,
    /// rounded).
    pub fn device_size(&self, dpr: f64) -> (u32, u32) {
        (
            (self.width * dpr).round() as u32,
            (self.height * dpr).round() as u32,
        )
    }
}

/// What a drawn face is made for: the loaded file, the pixel size, the settings, bold, italic.
type FaceKey = (usize, u32, EngineSettings, bool, bool);

/// Loaded fonts plus the glyph caches.
pub struct TextEngine {
    fs: FontSystem,
    swash: SwashCache,
    files: Vec<LoadedFile>,
    faces: Vec<(FaceKey, QtFace)>,
    fallback: HashMap<char, Option<usize>>,
    /// The fontconfig configuration the settings are asked from (`FcConfig::current()` = what Qt uses).
    fc: FcConfig,
    /// fontconfig answers per (file index, pixel size bits): one `FcFontMatch` per font, as `setupFontEngine` runs once per engine.
    settings: Vec<((usize, u32), FontSettings)>,
}

impl TextEngine {
    /// Load exactly these font files (no system fonts: the panel's faces are the repo's Diablo/Consolas files plus the
    /// installed Nerd Font and DSEG7 given by path).
    pub fn new(files: &[&Path]) -> std::io::Result<Self> {
        Self::with_fontconfig(files, FcConfig::current())
    }

    /// As [`TextEngine::new`] with an explicit fontconfig configuration (tests build a private one).
    pub fn with_fontconfig(files: &[&Path], fc: FcConfig) -> std::io::Result<Self> {
        let fs = FontSystem::new_with_locale_and_db("en-US".to_string(), Default::default());
        let mut engine = Self {
            fs,
            swash: SwashCache::new(),
            files: Vec::new(),
            faces: Vec::new(),
            fallback: HashMap::new(),
            fc,
            settings: Vec::new(),
        };
        for f in files {
            engine.load_file(f)?;
        }
        Ok(engine)
    }

    /// Add the faces of the font file `path` to the database (all faces of a collection), in the order of the file.
    fn load_file(&mut self, path: &Path) -> std::io::Result<()> {
        let before: Vec<_> = self.fs.db().faces().map(|x| x.id).collect();
        self.fs.db_mut().load_font_file(path)?;
        let added: Vec<LoadedFile> = self
            .fs
            .db()
            .faces()
            .filter(|x| !before.contains(&x.id))
            .filter_map(|face| LoadedFile::of(face, path))
            .collect();
        self.files.extend(added);
        Ok(())
    }

    /// The family name a style has to give to draw with face `index` of the font file `path` (as fontconfig names a file:
    /// `fc::match_pattern`); the file is loaded on the first call and stays loaded. `None`: the file has no such face.
    pub fn load_face(&mut self, path: &Path, index: i32) -> std::io::Result<Option<String>> {
        if !self.files.iter().any(|f| f.path == path) {
            self.load_file(path)?;
        }
        Ok(self
            .files
            .iter()
            .find(|f| f.path == path && f.index == index)
            .map(|f| f.family.clone()))
    }

    /// The family names of the loaded faces (first name of each face).
    pub fn families(&self) -> Vec<String> {
        self.fs
            .db()
            .faces()
            .filter_map(|f| f.families.first().map(|(n, _)| n.clone()))
            .collect()
    }

    /// What fontconfig says about the font `files[file]` at the logical pixel size `size_px` (`QFontconfigDatabase::setupFontEngine`:
    /// family, file and index of the face, pixel size), asked once per font.
    fn font_settings(&mut self, file: usize, size_px: f32) -> FontSettings {
        let key = (file, size_px.to_bits());
        if let Some((_, s)) = self.settings.iter().find(|(k, _)| *k == key) {
            return s.clone();
        }
        let loaded = &self.files[file];
        let s = FontSettings::query(
            &self.fc,
            &loaded.family,
            f64::from(size_px),
            Some((&loaded.path, loaded.index)),
        );
        self.settings.push((key, s.clone()));
        s
    }

    /// The fontconfig-derived settings of the face a style names (hint style, anti-aliasing, subpixel layout, autohint, lcd filter).
    pub fn engine_settings(&mut self, style: &TextStyle) -> Option<EngineSettings> {
        let file = self.file_for(style)?;
        Some(self.font_settings(file, style.size_px).resolve(style.dpr))
    }

    /// The loaded file a style names: among the files of `style.family` one whose boldness is `style.bold` (a family with
    /// a bold file draws bold with it, as fontconfig gives Qt and Pango the bold file), else the family's first file (a bold
    /// style of a family without a bold file is then synthesised by [`QtFace`]). Among several faces of that boldness (a
    /// collection of many weights) the upright one nearest to 700 for bold and 400 for regular, as fontconfig matches
    /// `weight=bold` / `regular`; an equal choice goes to the first in loading order.
    fn file_for(&self, style: &TextStyle) -> Option<usize> {
        let target = if style.bold { 700 } else { 400 };
        self.files
            .iter()
            .enumerate()
            .filter(|(_, f)| f.family == style.family)
            .min_by_key(|(i, f)| (f.bold != style.bold, f.italic != style.italic, f.weight.abs_diff(target), *i))
            .map(|(i, _)| i)
    }

    /// The font file and the index of the face in it that the engine draws `style` with (the face [`TextEngine::shape`]
    /// measures and draws every character it has): a caller that chose a face through fontconfig can see whether the engine
    /// draws that one. `None`: no loaded face of `style.family`.
    pub fn face_for(&self, style: &TextStyle) -> Option<(PathBuf, i32)> {
        let loaded = &self.files[self.file_for(style)?];
        Some((loaded.path.clone(), loaded.index))
    }

    fn face_index(&mut self, style: &TextStyle) -> Option<usize> {
        let file = self.file_for(style)?;
        self.face_index_for_file(file, style)
    }

    fn face_index_for_file(&mut self, file: usize, style: &TextStyle) -> Option<usize> {
        let engine = self.font_settings(file, style.size_px).resolve(style.dpr);
        let key = (file, style.size_px.to_bits(), engine, style.bold, style.italic);
        if let Some(i) = self.faces.iter().position(|(k, _)| *k == key) {
            return Some(i);
        }
        let face = QtFace::new_indexed(
            &self.files[file].path,
            self.files[file].index,
            f64::from(style.size_px),
            engine,
            style.bold,
        )
        .ok()?
        // an italic style drawn with a face that is not italic: the upright glyphs slanted
        .with_oblique(style.italic && !self.files[file].italic);
        self.faces.push((key, face));
        Some(self.faces.len() - 1)
    }

    fn fallback_file(&mut self, ch: char, style: &TextStyle) -> Option<usize> {
        if let Some(cached) = self.fallback.get(&ch) {
            return *cached;
        }
        // A font that already stood in for another char is asked first: a title in one script takes one fontconfig sort, not
        // one per character.
        let used: Vec<usize> = self.fallback.values().flatten().copied().collect();
        for file in used {
            if self.face_index_for_file(file, style).is_some_and(|face| self.faces[face].1.glyph_index(ch).is_some()) {
                self.fallback.insert(ch, Some(file));
                return Some(file);
            }
        }
        let mut chosen = None;
        for (path, index) in fc::fallback_for(&self.fc, &style.family, ch) {
            if index < 0 {
                continue;
            }
            let existing = self
                .files
                .iter()
                .position(|f| f.path == path && f.index == index);
            if let Some(file) = existing {
                if self
                    .face_index_for_file(file, style)
                    .is_some_and(|face| self.faces[face].1.glyph_index(ch).is_some())
                {
                    chosen = Some(file);
                    break;
                }
                continue;
            }
            // Test sizing and character coverage before adding a font to the shaping database.
            let settings = FontSettings::default().resolve(style.dpr);
            if !QtFace::new_indexed(&path, index, f64::from(style.size_px), settings, style.bold)
                .is_ok_and(|face| face.glyph_index(ch).is_some())
            {
                continue;
            }
            if self.load_file(&path).is_err() {
                continue;
            }
            chosen = self
                .files
                .iter()
                .position(|f| f.path == path && f.index == index);
            if chosen.is_some() {
                break;
            }
        }
        self.fallback.insert(ch, chosen);
        chosen
    }

    /// Shape one line of text the way Qt's Text item does it: glyph ids from the shaper, advances from the FreeType engine (26.6
    /// logical px, design or hinted by the hint style), item size = ascent + descent (+ the rich-text margins).
    pub fn shape(&mut self, text: &str, style: &TextStyle) -> Run {
        let Some(font) = self.face_index(style) else {
            return Run {
                width: 0.0,
                baseline: 0.0,
                height: 0.0,
                glyphs: Vec::new(),
                font: usize::MAX,
            };
        };
        let primary_file = self.faces[font].0.0;
        let mut spans = Vec::new();
        let (mut start, mut current_file) = (0, primary_file);
        for (at, ch) in text.char_indices() {
            let file = if carries_no_own_glyph(ch) {
                current_file
            } else if self.faces[font].1.glyph_index(ch).is_some() {
                primary_file
            } else {
                self.fallback_file(ch, style)
                    .filter(|&f| self.face_index_for_file(f, style).is_some())
                    .unwrap_or(primary_file)
            };
            if file != current_file {
                spans.push((start, at, current_file));
                start = at;
                current_file = file;
            }
        }
        spans.push((start, text.len(), current_file));
        let mut pen = 0i64;
        let mut glyphs = Vec::new();
        for (start, end, file) in spans {
            let face_index = if file == primary_file {
                font
            } else {
                self.face_index_for_file(file, style).unwrap_or(font)
            };
            let (family, weight, slant) = (self.files[file].family.clone(), self.files[file].weight, self.files[file].slant);
            let shaped = self.shape_ids(&text[start..end], style, &family, cosmic_text::Weight(weight), slant);
            let kerned = !self.faces[face_index].1.is_scaled_bitmap();
            let face = &self.faces[face_index].1;
            let upem = face.units_per_em() as f64;
            for (id, w) in shaped {
                glyphs.push(PlacedGlyph {
                    id,
                    x: pen,
                    face: face_index,
                });
                // the pair adjustment HarfBuzz applied (GPOS `kern`): the shaper's advance in font units minus the plain one; a
                // bitmap-only face has no unscaled advance to compare with (its glyphs load at a strike), and no GPOS kern
                let kern_units = if kerned {
                    (f64::from(w) * upem / f64::from(style.size_px)).round() as i64 - face.units_advance(id)
                } else {
                    0
                };
                pen += face.advance(id, face.scale_units(kern_units, f64::from(style.size_px)));
            }
        }
        let face = &self.faces[font].1;
        let (ascent, descent) = (face.ascent(), face.descent());
        // A fallback face never changes the line height or baseline; this deliberately differs from Qt.
        Run {
            width: pen as f64 / 64.0,
            baseline: ascent,
            height: (ascent + descent).ceil(),
            glyphs,
            font,
        }
    }

    /// Ink rectangle of the shaped glyphs, measured from the run's top-left.
    /// Advances and line metrics include empty space, so neither describes the visible glyph centre.
    pub fn ink_bounds(&self, run: &Run) -> Option<(f64, f64, f64, f64)> {
        self.faces.get(run.font)?;
        let mut bounds: Option<(f64, f64, f64, f64)> = None;
        for glyph in &run.glyphs {
            let face = &self.faces[glyph.face].1;
            let (left, top, width, height) = face.metrics_box(glyph.id);
            let x0 = glyph.x as f64 / 64.0 + left as f64;
            let x1 = x0 + width as f64;
            let y0 = run.baseline - top as f64;
            let y1 = y0 + height as f64;
            bounds = Some(bounds.map_or((x0, y0, x1, y1), |(lx, ty, rx, by)| {
                (lx.min(x0), ty.min(y0), rx.max(x1), by.max(y1))
            }));
        }
        bounds
    }

    /// `weight`, `slant`: those of the face the glyph ids are for (the one [`TextEngine::file_for`] chose), so the shaper's own
    /// match lands on that face of the family and no other (the faces of a family need not number their glyphs alike).
    fn shape_ids(&mut self, text: &str, style: &TextStyle, family: &str, weight: cosmic_text::Weight, slant: cosmic_text::Style) -> Vec<(u32, f32)> {
        let size = style.size_px;
        let mut buffer = Buffer::new(&mut self.fs, Metrics::new(size, size));
        buffer.set_size(None, None);
        let mut features = FontFeatures::new();
        if style.tabular_figures {
            features.set(FeatureTag::new(b"tnum"), 1);
        }
        let attrs = Attrs::new()
            .family(Family::Name(family))
            .weight(weight)
            .style(slant)
            .font_features(features);
        buffer.set_text(text, &attrs, Shaping::Advanced, None);
        buffer.shape_until_scroll(&mut self.fs, false);
        let mut ids = Vec::new();
        for run in buffer.layout_runs() {
            for g in run.glyphs {
                ids.push((u32::from(g.glyph_id), g.w));
            }
        }
        ids
    }

    /// Draw a shaped run with its top-left at the LOGICAL position `(x, y)` onto `pixmap` (device px, premultiplied RGBA,
    /// source-over like Qt's `blend_pixel`).
    pub fn draw(
        &mut self,
        pixmap: &mut Pixmap,
        run: &Run,
        style: &TextStyle,
        x: f64,
        y: f64,
        raster: Raster,
    ) {
        match raster {
            Raster::Freetype => self.draw_freetype(pixmap, run, style, x, y),
            Raster::Outline => self.draw_outline(pixmap, run, style, x, y),
        }
    }

    /// Device-pixel ink bounds of the exact FreeType glyphs that `draw_freetype` paints.
    /// Half-open bounds; zero-coverage bitmap pixels and the glyph-node clip are excluded.
    pub fn freetype_ink_bounds(
        &self,
        run: &Run,
        style: &TextStyle,
        x: f64,
        y: f64,
    ) -> Option<(i64, i64, i64, i64)> {
        if run.font == usize::MAX {
            return None;
        }
        let clip = self.node_clip(run, style, x, y);
        let mut bounds: Option<(i64, i64, i64, i64)> = None;
        self.for_each_freetype_glyph(run, style, x, y, |bx, by, bmp| {
            for index in 0..bmp.width * bmp.rows {
                // a colour glyph's coverage is the alpha of its BGRA pixel
                let coverage = if bmp.colour { bmp.data[index * 4 + 3] } else { bmp.data[index] };
                if coverage == 0 {
                    continue;
                }
                let px = bx + (index % bmp.width) as i64;
                let py = by + (index / bmp.width) as i64;
                if px < clip.0 || px >= clip.2 || py < clip.1 || py >= clip.3 {
                    continue;
                }
                bounds = Some(bounds.map_or((px, py, px + 1, py + 1), |(x0, y0, x1, y1)| {
                    (x0.min(px), y0.min(py), x1.max(px + 1), y1.max(py + 1))
                }));
            }
        });
        bounds
    }

    /// The one source of raster positions and bitmaps for drawing and ink measurement.
    fn for_each_freetype_glyph(
        &self,
        run: &Run,
        style: &TextStyle,
        x: f64,
        y: f64,
        mut visit: impl FnMut(i64, i64, GlyphBitmap),
    ) {
        if self.faces.get(run.font).is_none() {
            return;
        }
        let fixed_y = ((y + run.baseline) * style.dpr * 64.0) as i64;
        for g in &run.glyphs {
            let face = &self.faces[g.face].1;
            let fixed_x = ((g.x as f64 / 64.0 * style.dpr + x * style.dpr) * 64.0) as i64;
            let Some(bmp) = face.bitmap(g.id, style.dpr, face.subpixel_for(fixed_x)) else {
                continue;
            };
            let bx = (fixed_x >> 6) + i64::from(bmp.left);
            let by = (((fixed_y + 32) & !63) >> 6) - i64::from(bmp.top);
            visit(bx, by, bmp);
        }
    }

    fn draw_freetype(&mut self, pixmap: &mut Pixmap, run: &Run, style: &TextStyle, x: f64, y: f64) {
        if run.font == usize::MAX {
            return;
        }
        let src = pen_premultiplied(style.colour, style.opacity);
        let src_bgra = [src[2], src[1], src[0], src[3]];
        // the painter opacity as Qt's integer alpha (`(int)(opacity * 256)`), as a coverage for `blend_pixel`
        let colour_cov = ((style.opacity * 256.0) as u32).min(255);
        let (pw, ph) = (pixmap.width() as i64, pixmap.height() as i64);
        let stride = pw as usize * 4;
        let clip = self.node_clip(run, style, x, y);
        self.for_each_freetype_glyph(run, style, x, y, |bx, by, bmp| {
            let data = pixmap.data_mut();
            for my in 0..bmp.rows as i64 {
                let py = by + my;
                if py < 0 || py >= ph {
                    continue;
                }
                for mx in 0..bmp.width as i64 {
                    let px = bx + mx;
                    if px < 0
                        || px >= pw
                        || px < clip.0
                        || px >= clip.2
                        || py < clip.1
                        || py >= clip.3
                    {
                        continue;
                    }
                    let at = (my * bmp.width as i64 + mx) as usize;
                    // a colour glyph (emoji) is its own premultiplied BGRA picture, weighted by the item opacity only: the pen
                    // colour does not tint it; any other glyph is a coverage mask of the pen colour
                    let (src, cov) = if bmp.colour {
                        let p = &bmp.data[at * 4..at * 4 + 4];
                        ([p[0], p[1], p[2], p[3]], if p[3] == 0 { 0 } else { colour_cov })
                    } else {
                        (src_bgra, u32::from(bmp.data[at]))
                    };
                    if cov == 0 {
                        continue;
                    }
                    let o = py as usize * stride + px as usize * 4;
                    // tiny-skia stores premultiplied RGBA; Qt's blend_pixel runs on the same bytes in any channel order
                    let mut d = [data[o + 2], data[o + 1], data[o], data[o + 3]];
                    blend_pixel(&mut d, src, cov);
                    data[o] = d[2];
                    data[o + 1] = d[1];
                    data[o + 2] = d[0];
                    data[o + 3] = d[3];
                }
            }
        });
    }

    /// The clip of the glyph node (`QSGSoftwareRenderableNode`): the glyph run's bounding rectangle (`calculateBoundingRect`: per glyph
    /// the unscaled whole-pixel box at the glyph's pen position), mapped to the world and aligned outward (`toAlignedRect`, logical px),
    /// then set as a region under the painter's DPR scale, i.e. `qt_mapFillRect`: both corners `qRound(x * dpr)`. Device rect
    /// `(x0, y0, x1, y1)`, end exclusive. Without it Qt's faint antialiasing rows outside the logical box would show.
    fn node_clip(&self, run: &Run, style: &TextStyle, x: f64, y: f64) -> (i64, i64, i64, i64) {
        if run.glyphs.is_empty() {
            return (0, 0, 0, 0);
        }
        let fixed = |r: f64| (r * 64.0) as i64; // QFixed::fromReal
        let (mut min_x, mut min_y, mut max_x, mut max_y) = (i64::MAX, i64::MAX, i64::MIN, i64::MIN);
        let ascent = fixed(run.baseline);
        for g in &run.glyphs {
            // each glyph's box comes from its own face: an id of a fallback font means another glyph in the primary one
            let (left, top, width, height) = self.faces[g.face].1.metrics_box(g.id);
            let gx = (left << 6) + g.x;
            let gy = (-top << 6) + ascent;
            min_x = min_x.min(gx);
            min_y = min_y.min(gy);
            max_x = max_x.max(gx + (width << 6));
            max_y = max_y.max(gy + (height << 6));
        }
        let (x0, x1) = (x + min_x as f64 / 64.0, x + max_x as f64 / 64.0);
        let (y0, y1) = (y + min_y as f64 / 64.0, y + max_y as f64 / 64.0);
        let qround = |v: f64| {
            if v >= 0.0 {
                (v + 0.5).trunc() as i64
            } else {
                (v - 0.5).trunc() as i64
            }
        };
        (
            qround(x0.floor() * style.dpr),
            qround(y0.floor() * style.dpr),
            qround(x1.ceil() * style.dpr),
            qround(y1.ceil() * style.dpr),
        )
    }

    fn draw_outline(&mut self, pixmap: &mut Pixmap, run: &Run, style: &TextStyle, x: f64, y: f64) {
        use cosmic_text::{CacheKey, CacheKeyFlags};
        let [r, g, b, a] = style.colour;
        let mut paint = Paint::default();
        paint.set_color(Color::from_rgba8(r, g, b, a));
        paint.anti_alias = true;
        if self.faces.get(run.font).is_none() {
            return;
        }
        for pg in &run.glyphs {
            let face_id = self.files[self.faces[pg.face].0.0].id;
            let Ok(gid) = u16::try_from(pg.id) else {
                continue;
            };
            let (key, _, _) = CacheKey::new(
                face_id,
                gid,
                style.size_px * style.dpr as f32,
                (0.0, 0.0),
                cosmic_text::Weight::NORMAL,
                CacheKeyFlags::DISABLE_HINTING,
            );
            let Some(cmds) = self.swash.get_outline_commands(&mut self.fs, key) else {
                continue;
            };
            let mut pb = PathBuilder::new();
            for c in cmds {
                match *c {
                    Command::MoveTo(p) => pb.move_to(p.x, -p.y),
                    Command::LineTo(p) => pb.line_to(p.x, -p.y),
                    Command::QuadTo(c1, p) => pb.quad_to(c1.x, -c1.y, p.x, -p.y),
                    Command::CurveTo(c1, c2, p) => pb.cubic_to(c1.x, -c1.y, c2.x, -c2.y, p.x, -p.y),
                    Command::Close => pb.close(),
                }
            }
            if let Some(path) = pb.finish() {
                let tx = ((x + pg.x as f64 / 64.0) * style.dpr) as f32;
                let ty = ((y + run.baseline) * style.dpr).round() as f32;
                pixmap.fill_path(
                    &path,
                    &paint,
                    FillRule::Winding,
                    Transform::from_translate(tx, ty),
                    None,
                );
            }
        }
    }
}

fn carries_no_own_glyph(ch: char) -> bool {
    matches!(ch as u32,
        0x200d | 0xfe0e | 0xfe0f |
        0x0300..=0x036f | 0x1ab0..=0x1aff | 0x1dc0..=0x1dff |
        0x20d0..=0x20ff | 0xfe20..=0xfe2f)
}

// ---------------------------------------------------------------------------------------------------------------
// sky_text.py helpers
// ---------------------------------------------------------------------------------------------------------------

/// `fixed_digits(text, colour, width, size, outer_features)`: a fixed-width digit cell with transparent zeroes on the left.
pub fn fixed_digits(
    text: &str,
    colour: &str,
    width: usize,
    size: &str,
    outer_features: bool,
) -> String {
    let room = "0".repeat(width.saturating_sub(text.chars().count()));
    if outer_features {
        format!(
            "<span font_features=\"tnum\" foreground=\"{colour}\"><span alpha=\"1\">{room}</span>{text}</span>"
        )
    } else {
        format!("<span{size} foreground=\"{colour}\"><span alpha=\"1\">{room}</span>{text}</span>")
    }
}

/// What `write_changed` was asked to write.
pub enum Content<'a> {
    Text(&'a str),
    Bytes(&'a [u8]),
}

/// `write_changed(path, content)`: replace the file atomically only when its contents change (`path.name + ".tmp"` in the
/// same directory, then rename). Returns whether it wrote. A text value is compared as text (a file that is not valid UTF-8
/// differs), bytes as bytes, like the original's `read_text()` / `read_bytes()` choice.
pub fn write_changed(path: &Path, content: &Content) -> std::io::Result<bool> {
    let old = std::fs::read(path);
    match (&old, content) {
        (Ok(bytes), Content::Bytes(b)) if bytes == b => return Ok(false),
        (Ok(bytes), Content::Text(t)) if std::str::from_utf8(bytes).is_ok_and(|s| s == *t) => {
            return Ok(false);
        }
        (Err(e), _) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(std::io::Error::new(e.kind(), e.to_string()));
        }
        _ => {}
    }
    let mut name = path
        .file_name()
        .map(std::ffi::OsStr::to_os_string)
        .unwrap_or_default();
    name.push(".tmp");
    let tmp = path.with_file_name(name);
    match content {
        Content::Bytes(b) => std::fs::write(&tmp, b)?,
        Content::Text(t) => std::fs::write(&tmp, t.as_bytes())?,
    }
    std::fs::rename(&tmp, path)?;
    Ok(true)
}

/// The `Xft.dpi` of `xrdb -query` output: the first line starting with `Xft.dpi:`, second whitespace-separated token as a
/// float. `Err` carries Python's message (`could not convert string to float: 'abc'`, `list index out of range`).
pub fn dpi_from_xrdb(stdout: &str) -> Option<Result<f64, String>> {
    let line = stdout.lines().find(|l| l.starts_with("Xft.dpi:"))?;
    Some(match line.split_whitespace().nth(1) {
        None => Err("list index out of range".into()),
        Some(tok) => tok
            .parse::<f64>()
            .map_err(|_| format!("could not convert string to float: '{tok}'")),
    })
}

/// The `Xft.dpi` of `~/.Xresources` text: the first line (stripped) starting with `Xft.dpi:`, value after the colon.
pub fn dpi_from_xresources(text: &str) -> Option<Result<f64, String>> {
    let line = text.lines().find(|l| l.trim().starts_with("Xft.dpi:"))?;
    let value = line.split_once(':').map_or("", |x| x.1).trim();
    Some(
        value
            .parse::<f64>()
            .map_err(|_| format!("could not convert string to float: '{value}'")),
    )
}

/// How `xrdb -query` ended (the original catches these separately).
pub enum XrdbResult {
    /// Exit code and stdout.
    Ran(i32, String),
    TimedOut,
    /// `OSError` text (e.g. the program is not installed).
    Failed(String),
}

/// `dpi()` without its cache: ask `xrdb -query`, then `~/.Xresources`, else 96. `log` receives the lines the original prints
/// (`sky_text: ...`). A failure is not cached by the caller (a display may appear later).
pub fn dpi(
    xrdb: &mut dyn FnMut() -> XrdbResult,
    xresources: &mut dyn FnMut() -> std::io::Result<String>,
    xresources_path: &str,
    log: &mut dyn FnMut(&str),
) -> f64 {
    match xrdb() {
        XrdbResult::Ran(0, out) => match dpi_from_xrdb(&out) {
            Some(Ok(v)) => return v,
            Some(Err(e)) => log(&format!("sky_text: xrdb -query failed: {e}")),
            None => {}
        },
        XrdbResult::Ran(..) => {}
        XrdbResult::TimedOut => log("sky_text: xrdb -query timed out"),
        XrdbResult::Failed(e) => log(&format!("sky_text: xrdb -query failed: {e}")),
    }
    match xresources() {
        Ok(text) => match dpi_from_xresources(&text) {
            Some(Ok(v)) => return v,
            Some(Err(e)) => log(&format!("sky_text: Xresources DPI unavailable: {e}")),
            None => {}
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            log(&format!(
                "sky_text: Xresources DPI unavailable: [Errno 2] No such file or directory: '{xresources_path}'"
            ));
        }
        Err(e) => log(&format!("sky_text: Xresources DPI unavailable: {e}")),
    }
    96.0
}

/// `panel_font(plugin_id)` fallback rule: the xfconf value when non-empty, else the theme's panel font.
pub fn panel_font(xfconf_stdout: &str, theme_panel_font: &str) -> String {
    let out = xfconf_stdout.trim();
    if out.is_empty() {
        theme_panel_font.to_string()
    } else {
        out.to_string()
    }
}

/// Measures Pango markup in Pango units (1/1024 px), for [`pad_to`]. The original asks Pango at the screen DPI; the Rust
/// panel supplies its own measurement (a cosmic-text based one, or a table in tests).
pub trait Measure {
    fn width(&mut self, markup: &str) -> i64;
}

/// `pad_to(markup, target, align, after, before)`: `markup` padded with transparent zeroes to exactly `target` Pango units,
/// the text against the right edge or centred. A direct translation of the original's arithmetic, branch by branch.
pub fn pad_to(
    m: &mut dyn Measure,
    markup: &str,
    target: i64,
    align_center: bool,
    after: Option<&str>,
    before: &str,
) -> String {
    let base = m.width(markup);
    if base >= target {
        return markup.to_string();
    }
    let zero = m.width("<span font_features=\"tnum\">0</span>");
    let tiny = m.width("<span alpha=\"1\" size=\"5%\">0</span>");
    let gap = target - base;
    let right_units = if align_center { gap.div_euclid(2) } else { 0 };
    let (n_r, rest) = (right_units.div_euclid(zero), right_units.rem_euclid(zero));
    // Python round(): half to even
    let mut m_r = py_round_div(rest, tiny);

    let right_filler = |n_r: i64, m_r: i64, right_units: i64| -> String {
        if right_units == 0 {
            return String::new();
        }
        let mut s = String::new();
        if n_r > 0 {
            s.push_str(&format!(
                "<span alpha=\"1\">{}</span>",
                "0".repeat(n_r as usize)
            ));
        }
        if m_r > 0 {
            s.push_str(&format!(
                "<span alpha=\"1\" size=\"5%\">{}</span>",
                "0".repeat(m_r as usize)
            ));
        }
        s
    };
    let left_budget = |m: &mut dyn Measure, n_r: i64, m_r: i64| -> i64 {
        let r = right_filler(n_r, m_r, right_units);
        target
            - base
            - if r.is_empty() {
                0
            } else {
                m.width(&format!("<span font_features=\"tnum\">{r}</span>"))
            }
    };
    let mut left = left_budget(m, n_r, m_r);
    if 0 < left && left < tiny && m_r != 0 {
        m_r -= 1;
        left = left_budget(m, n_r, m_r);
    }
    let n = ((left - tiny).div_euclid(zero)).max(0);
    let mut part: Option<(i64, i64)> = if left > 0 {
        Some((n, (left - (n * zero + tiny)).max(0)))
    } else {
        None
    };

    let left_filler = |part: Option<(i64, i64)>| -> String {
        let Some((n, spacing)) = part else {
            return String::new();
        };
        if n > 0 {
            format!(
                "<span alpha=\"1\" letter_spacing=\"{spacing}\">0</span><span alpha=\"1\">{}</span><span alpha=\"1\" size=\"5%\">0</span>",
                "0".repeat((n - 1) as usize)
            )
        } else {
            format!("<span alpha=\"1\" size=\"5%\" letter_spacing=\"{spacing}\">0</span>")
        }
    };
    let build = |part: Option<(i64, i64)>| {
        format!(
            "<span font_features=\"tnum\">{}{}{}</span>",
            left_filler(part),
            markup,
            right_filler(n_r, m_r, right_units)
        )
    };
    let mut out = build(part);
    let tail = after.map_or_else(|| "<span alpha=\"1\">0</span>".to_string(), str::to_string);
    for _ in 0..8 {
        let Some((n0, sp0)) = part else { break };
        let whole = m.width(&format!("{before}{out}{tail}"));
        let before_w = if before.is_empty() {
            0
        } else {
            m.width(before)
        };
        let tail_w = if tail.is_empty() { 0 } else { m.width(&tail) };
        let off = target - (whole - before_w - tail_w);
        if off == 0 {
            break;
        }
        let (mut n1, mut spacing) = (n0, sp0 + off);
        while spacing < 0 && n1 > 0 {
            n1 -= 1;
            spacing += zero;
        }
        part = Some((n1, spacing.max(0)));
        out = build(part);
    }
    out
}

/// Python `round(a / b)` (half to even) for positive integers.
fn py_round_div(a: i64, b: i64) -> i64 {
    if b == 0 {
        return 0;
    }
    let q = a.div_euclid(b);
    let r2 = (a.rem_euclid(b)) * 2;
    match r2.cmp(&b) {
        std::cmp::Ordering::Less => q,
        std::cmp::Ordering::Greater => q + 1,
        std::cmp::Ordering::Equal => {
            if q % 2 == 0 {
                q
            } else {
                q + 1
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEJAVU: &str = "/usr/share/fonts/TTF/DejaVuSans.ttf";

    fn fallback_fixture() -> Option<(TextEngine, TextStyle, PathBuf)> {
        let dir = Path::new("/home/user/ai/claude/setup/desktop/share/fonts");
        if !Path::new(DEJAVU).exists() || !dir.exists() {
            eprintln!("fallback test skipped: required font directory or DejaVu Sans is missing");
            return None;
        }
        let settings = FontSettings::default().resolve(1.0);
        let primary = std::fs::read_dir(dir)
            .expect("list primary fonts")
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| {
                p.extension().is_some_and(|e| e == "ttf")
                    && QtFace::new_indexed(p, 0, 24.0, settings, false).is_ok_and(|f| {
                        f.glyph_index('A').is_some()
                            && f.glyph_index('B').is_some()
                            && f.glyph_index('\u{2192}').is_none()
                    })
            })
            .expect("a primary TTF without U+2192");
        let xml = "<?xml version=\"1.0\"?><!DOCTYPE fontconfig SYSTEM \"fonts.dtd\"><fontconfig></fontconfig>";
        let fc =
            FcConfig::from_memory(xml, &[&primary, Path::new(DEJAVU)]).expect("private fontconfig");
        let engine = TextEngine::with_fontconfig(&[&primary], fc).expect("primary font");
        let family = engine.files.first().expect("primary face").family.clone();
        let style = TextStyle {
            family,
            size_px: 24.0,
            colour: [255, 255, 255, 255],
            tabular_figures: false,
            bold: false,
            italic: false,
            dpr: 1.0,
            opacity: 1.0,
        };
        Some((engine, style, primary))
    }

    #[test]
    fn a_char_the_font_lacks_is_shaped_from_the_fallback_font() {
        let Some((mut engine, style, primary)) = fallback_fixture() else {
            return;
        };
        let run = engine.shape("A\u{2192}B", &style);
        let settings = FontSettings::default().resolve(1.0);
        let own = QtFace::new_indexed(&primary, 0, 24.0, settings, false).unwrap();
        let dejavu = QtFace::new_indexed(Path::new(DEJAVU), 0, 24.0, settings, false).unwrap();
        assert_eq!(run.glyphs.len(), 3);
        assert_eq!(run.glyphs[0].face, run.font);
        assert_ne!(run.glyphs[1].face, run.font);
        assert_eq!(run.glyphs[2].face, run.font);
        assert_eq!(run.glyphs[0].id, own.glyph_index('A').unwrap());
        assert_eq!(run.glyphs[1].id, dejavu.glyph_index('\u{2192}').unwrap());
        assert_eq!(run.glyphs[2].id, own.glyph_index('B').unwrap());
        assert_eq!(
            (run.width * 64.0) as i64,
            run.glyphs[2].x
                + engine.faces[run.glyphs[2].face]
                    .1
                    .advance(run.glyphs[2].id, 0)
        );
    }

    #[test]
    fn plain_text_is_shaped_as_before() {
        let Some((mut engine, style, primary)) = fallback_fixture() else {
            return;
        };
        let run = engine.shape("Plain text 123", &style);
        let own = QtFace::new_indexed(
            &primary,
            0,
            24.0,
            FontSettings::default().resolve(1.0),
            false,
        )
        .unwrap();
        assert_eq!(run.glyphs.len(), "Plain text 123".chars().count());
        for (glyph, ch) in run.glyphs.iter().zip("Plain text 123".chars()) {
            assert_eq!(glyph.face, run.font);
            assert_eq!(glyph.id, own.glyph_index(ch).unwrap());
        }
    }

    #[test]
    fn the_fallback_glyph_is_drawn() {
        let Some((mut engine, style, _)) = fallback_fixture() else {
            return;
        };
        let run = engine.shape("A\u{2192}B", &style);
        assert_eq!(run.glyphs.len(), 3);
        let mut pixmap =
            Pixmap::new(run.width.ceil() as u32 + 20, run.height.ceil() as u32 + 20).unwrap();
        engine.draw(&mut pixmap, &run, &style, 5.0, 5.0, Raster::Freetype);
        let left = 5 + (run.glyphs[1].x >> 6) as usize;
        let right = 5 + (run.glyphs[2].x >> 6) as usize;
        assert!((0..pixmap.height() as usize).any(|y| {
            (left..right).any(|x| pixmap.data()[(y * pixmap.width() as usize + x) * 4 + 3] > 0)
        }));
        // a run made of fallback glyphs only: the clip is measured with their own boxes, so the ink is all there
        let arrows = engine.shape("\u{2192}\u{2192}\u{2192}", &style);
        let mut wide = Pixmap::new(arrows.width.ceil() as u32 + 20, arrows.height.ceil() as u32 + 20).unwrap();
        engine.draw(&mut wide, &arrows, &style, 5.0, 5.0, Raster::Freetype);
        let ink_in = |from: i64, to: i64| (0..wide.height() as usize).any(|y| {
            (from.max(0) as usize..to as usize).any(|x| wide.data()[(y * wide.width() as usize + x) * 4 + 3] > 0)
        });
        for pair in arrows.glyphs.windows(2) {
            assert!(ink_in(5 + (pair[0].x >> 6), 5 + (pair[1].x >> 6)), "an arrow of the run is missing");
        }
    }

    #[test]
    fn fixed_digits_shapes() {
        assert_eq!(
            fixed_digits("5", "#fff", 2, "", false),
            "<span foreground=\"#fff\"><span alpha=\"1\">0</span>5</span>"
        );
        assert_eq!(
            fixed_digits("123", "#fff", 2, "", false),
            "<span foreground=\"#fff\"><span alpha=\"1\"></span>123</span>"
        );
    }

    #[test]
    fn xrdb_parsing() {
        assert_eq!(
            dpi_from_xrdb("Xft.antialias:\t1\nXft.dpi:\t144\n"),
            Some(Ok(144.0))
        );
        assert_eq!(
            dpi_from_xrdb("Xft.dpi:\n"),
            Some(Err("list index out of range".into()))
        );
        assert_eq!(
            dpi_from_xrdb("Xft.dpi: abc\n"),
            Some(Err("could not convert string to float: 'abc'".into()))
        );
        assert_eq!(dpi_from_xrdb("nothing"), None);
        assert_eq!(
            dpi_from_xresources("*foreground: #fff\n  Xft.dpi: 130\n"),
            Some(Ok(130.0))
        );
    }

    #[test]
    fn py_round_is_half_even() {
        assert_eq!(py_round_div(1, 2), 0);
        assert_eq!(py_round_div(3, 2), 2);
        assert_eq!(py_round_div(5, 2), 2);
        assert_eq!(py_round_div(7, 3), 2);
    }

    const REPO_FONTS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../setup/desktop/share/fonts");

    fn style_of(family: &str, bold: bool) -> TextStyle {
        TextStyle {
            family: family.to_string(),
            size_px: 22.0,
            colour: [255, 255, 255, 255],
            tabular_figures: false,
            bold,
            italic: false,
            dpr: 1.0,
            opacity: 1.0,
        }
    }

    #[test]
    fn a_bold_style_takes_the_family_bold_file() {
        let (regular, bold) = (Path::new(REPO_FONTS).join("consola.ttf"), Path::new(REPO_FONTS).join("consolab.ttf"));
        if !regular.is_file() || !bold.is_file() {
            eprintln!("bold file test skipped: consola.ttf / consolab.ttf missing in {REPO_FONTS}");
            return;
        }
        let mut both = TextEngine::new(&[&regular, &bold]).expect("Consolas regular and bold");
        let family = both.files[0].family.clone();
        assert_eq!(both.files.iter().map(|f| (f.family.as_str(), f.bold)).collect::<Vec<_>>(), [(family.as_str(), false), (family.as_str(), true)]);
        let file = |e: &TextEngine, b: bool| e.file_for(&style_of(&family, b)).map(|i| e.files[i].path.clone());
        assert_eq!(file(&both, true), Some(bold.clone()), "bold style -> bold file");
        assert_eq!(file(&both, false), Some(regular.clone()), "regular style -> regular file");
        let run = both.shape("2026", &style_of(&family, true));
        assert_eq!(both.files[both.faces[run.font].0.0].path, bold, "the run is shaped with the bold face");
        // listed the other way round, the choice is the same
        let swapped = TextEngine::new(&[&bold, &regular]).expect("Consolas bold and regular");
        assert_eq!((file(&swapped, true), file(&swapped, false)), (Some(bold.clone()), Some(regular.clone())));
        // only the regular file: a bold style resolves to it, as before
        let only = TextEngine::new(&[&regular]).expect("Consolas regular");
        assert_eq!(file(&only, true), Some(regular));
    }

    /// A collection of many weights (Inter.ttc: Regular, Black, ..., Bold, each upright and italic, all of the family "Inter"):
    /// regular is the upright 400 face and bold the upright 700 one, not the first heavy face of the file (Black); a face
    /// loaded on demand by its file and index names its family.
    #[test]
    fn a_collection_gives_the_upright_regular_and_bold_faces() {
        let inter = Path::new("/usr/share/fonts/inter/Inter.ttc");
        if !inter.is_file() {
            eprintln!("collection test skipped: {} missing", inter.display());
            return;
        }
        let mut engine = TextEngine::new(&[]).expect("empty engine");
        assert_eq!(engine.load_face(inter, 14).expect("Inter loads").as_deref(), Some("Inter"));
        let pick = |e: &TextEngine, bold: bool| e.file_for(&style_of("Inter", bold)).map(|i| (e.files[i].weight, e.files[i].italic));
        assert_eq!(pick(&engine, false), Some((400, false)));
        assert_eq!(pick(&engine, true), Some((700, false)));
        let bold = engine.file_for(&style_of("Inter", true)).map(|i| (engine.files[i].path.clone(), engine.files[i].index));
        assert_eq!(engine.face_for(&style_of("Inter", true)), bold, "face_for names the face file_for draws");
        assert_eq!(engine.face_for(&style_of("No Such Family", false)), None);
        assert_eq!(engine.load_face(inter, 999).expect("loaded already"), None, "no such face");
    }

    #[test]
    fn a_family_without_a_bold_file_keeps_the_synthesis() {
        let diablo = Path::new(REPO_FONTS).join("Diablo.ttf");
        if !diablo.is_file() {
            eprintln!("synthesis test skipped: Diablo.ttf missing in {REPO_FONTS}");
            return;
        }
        let mut engine = TextEngine::new(&[&diablo]).expect("Diablo");
        let family = engine.files[0].family.clone();
        assert!(!engine.files[0].bold);
        assert_eq!(engine.file_for(&style_of(&family, true)), Some(0));
        let mut ink = |bold: bool| {
            let style = style_of(&family, bold);
            let run = engine.shape("12345", &style);
            let mut pm = Pixmap::new(200, 60).expect("pixmap");
            engine.draw(&mut pm, &run, &style, 4.0, 4.0, Raster::Freetype);
            pm.data().chunks(4).map(|p| u64::from(p[3])).sum::<u64>()
        };
        let (regular, bold) = (ink(false), ink(true));
        assert!(bold > regular, "FT_GlyphSlot_Embolden thickens the strokes: ink {bold} > {regular}");
    }

    /// An emoji missing from the run's font comes from the colour bitmap face (Noto Color Emoji: CBDT strikes only), scaled to
    /// the run's size and drawn in its own colours: a white pen does not tint it.
    #[test]
    fn an_emoji_is_drawn_in_its_own_colours() {
        let (diablo, noto) = (Path::new(REPO_FONTS).join("Diablo.ttf"), Path::new("/usr/share/fonts/noto/NotoColorEmoji.ttf"));
        if !diablo.is_file() || !noto.is_file() {
            eprintln!("emoji test skipped: Diablo.ttf or NotoColorEmoji.ttf missing");
            return;
        }
        let xml = "<?xml version=\"1.0\"?><!DOCTYPE fontconfig SYSTEM \"fonts.dtd\"><fontconfig></fontconfig>";
        let fc = FcConfig::from_memory(xml, &[&diablo, noto]).expect("private fontconfig");
        let mut engine = TextEngine::with_fontconfig(&[&diablo], fc).expect("Diablo");
        let style = style_of(&engine.files[0].family.clone(), false);
        let run = engine.shape("1\u{1F600}", &style);
        assert_eq!(run.glyphs.len(), 2);
        let emoji = run.glyphs[1];
        assert_ne!(emoji.face, run.font, "the emoji is not the primary font's .notdef");
        assert!(engine.files[engine.faces[emoji.face].0.0].path.ends_with("NotoColorEmoji.ttf"));
        let advance = run.width - emoji.x as f64 / 64.0;
        assert!((14.0..=34.0).contains(&advance), "the emoji's advance is scaled to 22 px: {advance}");
        let mut pm = Pixmap::new(run.width.ceil() as u32 + 20, run.height.ceil() as u32 + 20).expect("pixmap");
        engine.draw(&mut pm, &run, &style, 5.0, 5.0, Raster::Freetype);
        let (w, left) = (pm.width() as usize, 5 + (emoji.x >> 6) as usize);
        let (mut colour, mut rows) = (0, Vec::new());
        for (i, p) in pm.data().chunks(4).enumerate() {
            if i % w >= left && p[3] > 0 {
                rows.push(i / w);
                if p[0].abs_diff(p[2]) > 40 {
                    colour += 1;
                }
            }
        }
        assert!(colour > 20, "colour pixels, not a white mask: {colour}");
        let height = rows.iter().max().zip(rows.iter().min()).map_or(0, |(a, b)| a - b + 1);
        assert!((12..=30).contains(&height), "the emoji's ink is about the text height: {height}");
    }
}
