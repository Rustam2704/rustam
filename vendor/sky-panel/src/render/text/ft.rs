//! Qt's FreeType text path, translated (Qt 6.12.0 tag v6.12.0, read at `work/2026-11-04-panel-rust/src-qt/`), so that the panel's
//! text pixels come from the same library with the same load flags as `QFontEngineFT` + `QRasterPaintEngine` give the Qt Quick
//! (software) `Text` item of the original.
//!
//! Chain, with the Qt source of each step:
//! * hint style: `QFontconfigDatabase::defaultHintStyleFromMatch` (`unix/qfontconfigdatabase.cpp:705`): DPR scaling
//!   (`devicePixelRatio != 1`) -> `HintNone`; else `FC_HINT_STYLE` of the font match (none -> 1 `HintLight`, 2 `HintMedium`,
//!   3 `HintFull`), and `HintFull` when the match carries none;
//! * size: `QFreetypeFace::computeSize` (`freetype/qfontengine_ft.cpp:545`): `FT_Set_Char_Size(qRound(pixelSize * 64))` at the
//!   LOGICAL pixel size (the DPR scale is applied by FreeType's transform, never by the size);
//! * load flags `QFontEngineFT::loadFlags` (`:1139`): `FT_LOAD_DEFAULT | NO_BITMAP`, target LIGHT for `HintLight`, NORMAL else,
//!   `FT_LOAD_NO_HINTING` for `HintNone`; render mode LIGHT for `HintLight`, NORMAL else (`:1960`), grey (`Format_A8`: the
//!   machine's fontconfig has no `rgba`, so no subpixel layout);
//! * advances: design metrics (`recalcAdvances`, `linearHoriAdvance >> 10`: Qt Quick `Text` sets `useDesignMetrics`), rounded to whole
//!   pixels when the hint style has no subpixel positions (`QTextEngine::shapeTextWithHarfbuzzNG`);
//! * `QFontEngineFT::loadGlyph` (`:1832`): `FT_Set_Transform(matrix, subpixel delta)`, fake bold = `FT_GlyphSlot_Embolden`
//!   (`:1882`, set when weight >= 700 and the face is not bold, `:1018`), `FT_Render_Glyph`;
//! * `QFontEngine::subPixelPositionFor` (`qfontengine.cpp:905`): 4 horizontal positions when the hint style is none or light;
//! * `QRasterPaintEngine::drawCachedGlyphs` (`painting/qpaintengine_raster.cpp:2761`): glyph x = `floor(position.x) + left`,
//!   y = `round(position.y) - top`, positions are device positions `QFixed::fromReal(logical * dpr)` (truncating);
//! * blend `qt_alphamapblit_argb32` / `blend_pixel` (`painting/qdrawhelper.cpp:5415`, `qdrawhelper_p.h:645`): no gamma for A8.

use std::path::Path;

use freetype::{Face, Library, face::LoadFlag, ffi, glyph_slot::GlyphSlot, RenderMode};

use super::fc::{EngineSettings, GlyphFormat};

/// `QFontEngine::HintStyle`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HintStyle {
    None,
    Light,
    Medium,
    Full,
}

impl HintStyle {
    /// `defaultHintStyleFromMatch` for `PreferDefaultHinting`: `fc_hint_style` is `FC_HINT_STYLE` of the fontconfig match
    /// (0 none, 1 slight, 2 medium, 3 full) or `None` when the match has no such entry.
    pub fn for_output(dpr: f64, fc_hint_style: Option<i32>) -> HintStyle {
        if (dpr - 1.0).abs() > f64::EPSILON * 8.0 {
            return HintStyle::None; // isDprScaling()
        }
        match fc_hint_style {
            Some(0) => HintStyle::None,
            Some(1) => HintStyle::Light,
            Some(2) => HintStyle::Medium,
            Some(3) | None => HintStyle::Full,
            Some(_) => HintStyle::Full,
        }
    }

    /// `supportsHorizontalSubPixelPositions` (`qfontengine_ft_p.h:170`).
    fn subpixel_positions(self) -> bool {
        matches!(self, HintStyle::None | HintStyle::Light)
    }

}

/// One rendered glyph bitmap (`QFontEngineFT::Glyph`, format A8).
pub struct GlyphBitmap {
    pub left: i32,
    pub top: i32,
    pub width: usize,
    pub rows: usize,
    /// `width * rows` coverages, or for a colour glyph (`colour`) `width * rows` premultiplied BGRA pixels.
    pub data: Vec<u8>,
    /// The glyph is a colour picture (`FT_PIXEL_MODE_BGRA`: a CBDT / sbix strike or a COLR glyph), drawn in its own colours.
    pub colour: bool,
}

/// A face at a logical pixel size with Qt's engine settings.
pub struct QtFace {
    face: Face,
    _lib: Library,
    pub hint: HintStyle,
    /// `setupFontEngine` result for this font at this DPR (fontconfig: `fc.rs`).
    settings: EngineSettings,
    embolden: bool,
    /// An italic style drawn with an upright face: its glyphs are slanted by `FT_GlyphSlot_Oblique` (`with_oblique`).
    oblique: bool,
    /// The face has colour glyphs (`FT_HAS_COLOR`): they are loaded with `FT_LOAD_COLOR`.
    colour: bool,
    /// A bitmap-only face (no outlines, fixed strikes: Noto Color Emoji's CBDT): the requested size over the selected strike's,
    /// by which its pictures and metrics are scaled (Qt's `scalableBitmapScaleFactor`). `None` for an outline face.
    strike_scale: Option<f64>,
    /// `QFontEngine::ascent() / descent() / leading()` (26.6): the font's own table values, see [`line_metrics`] (`descender` is positive, like Qt's `m_descent`).
    ascender: i64,
    descender: i64,
    leading: i64,
}

/// `QFixed::fromReal`: the product truncated to 1/64.
fn fixed_from_real(x: f64) -> i64 {
    (x * 64.0) as i64
}

/// `QFixed::round`.
fn fixed_round(v: i64) -> i64 {
    ((v + 32) >> 6) << 6
}

/// The table `tag` of an sfnt file (`QFontEngine::getSfntTable`); `None` for a collection or a missing table.
fn sfnt_table(data: &[u8], tag: &[u8; 4]) -> Option<Vec<u8>> {
    let be32 = |at: usize| data.get(at..at + 4).map(|b| u32::from_be_bytes([b[0], b[1], b[2], b[3]]) as usize);
    let head = data.get(0..4)?;
    if head == b"ttcf" {
        return None;
    }
    let tables = data.get(4..6).map(|b| usize::from(u16::from_be_bytes([b[0], b[1]])))?;
    for i in 0..tables {
        let rec = 12 + 16 * i;
        if data.get(rec..rec + 4)? == tag {
            let (offset, length) = (be32(rec + 8)?, be32(rec + 12)?);
            return data.get(offset..offset.checked_add(length)?).map(<[u8]>::to_vec);
        }
    }
    None
}

/// Ascent, descent (positive) and leading in 26.6 logical px as Qt 6.12 reports them: `QFontEngineFT::initializeHeightMetrics` takes
/// FreeType's size metrics (`ft`), then `QFontEngine::initializeHeightMetrics` (`qfontengine.cpp:424`) replaces them, unless the font has
/// embedded bitmaps (EBLC / CBLC / bdat), with the `hhea` values and, when present (`OS/2` >= 78 bytes), the `OS/2` ones (typo values when
/// fsSelection USE_TYPO_METRICS (0x80) is set, else win values with no leading), each `value * pixelSize / unitsPerEm` truncated to
/// 1/64; an engine without subpixel positions (hint medium / full) rounds ascent and descent to whole pixels.
fn line_metrics(path: &Path, pixel_size: f64, units_per_em: i64, subpixel: bool, ft: (i64, i64, i64)) -> (i64, i64, i64) {
    let Ok(data) = std::fs::read(path) else { return (ft.0, ft.1, ft.2) };
    let has = |tag: &[u8; 4]| sfnt_table(&data, tag).is_some_and(|t| !t.is_empty());
    if has(b"EBLC") || has(b"CBLC") || has(b"bdat") || units_per_em <= 0 {
        return (ft.0, ft.1, ft.2);
    }
    let (mut ascent, mut descent, mut leading) = (ft.0, ft.1, ft.2);
    let scale = |v: i64| fixed_from_real(v as f64 * pixel_size / units_per_em as f64);
    let be16 = |t: &[u8], at: usize| t.get(at..at + 2).map(|b| i64::from(i16::from_be_bytes([b[0], b[1]])));
    let be16u = |t: &[u8], at: usize| t.get(at..at + 2).map(|b| i64::from(u16::from_be_bytes([b[0], b[1]])));
    if let Some(hhea) = sfnt_table(&data, b"hhea").filter(|t| t.len() >= 10)
        && let (Some(a), Some(d), Some(l)) = (be16(&hhea, 4), be16(&hhea, 6), be16(&hhea, 8))
        && !(a == 0 && d == 0)
    {
        (ascent, descent, leading) = (scale(a), -scale(d), scale(l));
    }
    if let Some(os2) = sfnt_table(&data, b"OS/2").filter(|t| t.len() >= 78) {
        let selection = be16u(&os2, 62).unwrap_or(0);
        if selection & 0x80 != 0 {
            if let (Some(a), Some(d), Some(l)) = (be16(&os2, 68), be16(&os2, 70), be16(&os2, 72))
                && !(a == 0 && d == 0)
            {
                (ascent, descent, leading) = (scale(a), -scale(d), scale(l));
            }
        } else if let (Some(a), Some(d)) = (be16u(&os2, 74), be16u(&os2, 76))
            && !(a == 0 && d == 0)
        {
            (ascent, descent, leading) = (scale(a), scale(d), 0);
        }
    }
    if !subpixel {
        let actual = ascent + descent + leading;
        ascent = fixed_round(ascent);
        descent = fixed_round(descent);
        leading = fixed_round(actual) - ascent - descent;
    }
    (ascent, descent, leading)
}

fn qround(x: f64) -> i64 {
    (x + 0.5).floor() as i64
}

impl QtFace {
    /// `bold`: the requested weight is >= 700 (`QFont::Bold`); the face is only emboldened when it is not bold itself.
    pub fn new(path: &Path, pixel_size: f64, settings: EngineSettings, bold: bool) -> Result<QtFace, freetype::Error> {
        Self::new_indexed(path, 0, pixel_size, settings, bold)
    }

    /// As [`QtFace::new`] for the face `index` of the file: a collection (`.ttc`) holds several, a plain TTF/OTF has face 0.
    pub fn new_indexed(path: &Path, index: i32, pixel_size: f64, settings: EngineSettings, bold: bool) -> Result<QtFace, freetype::Error> {
        let lib = Library::init()?;
        let face = lib.new_face(path, index as isize)?;
        let xsize = qround(pixel_size * 64.0) as isize;
        let strike_scale = if !face.is_scalable() && face.has_fixed_sizes() {
            // a bitmap-only face has no size but its strikes: the smallest strike at least as big as the request, else the
            // biggest, scaled down (or up) to the request
            let raw = face.raw();
            let count = usize::try_from(raw.num_fixed_sizes).unwrap_or(0);
            let sizes: &[ffi::FT_Bitmap_Size] = if raw.available_sizes.is_null() || count == 0 {
                &[]
            } else {
                // SAFETY: not null (checked), and FreeType keeps `num_fixed_sizes` entries at `available_sizes` for the life of the face.
                unsafe { std::slice::from_raw_parts(raw.available_sizes, count) }
            };
            let want = xsize as ffi::FT_Pos;
            let bigger = sizes.iter().enumerate().filter(|(_, s)| s.y_ppem >= want).min_by_key(|(_, s)| s.y_ppem);
            let (strike, size) = bigger.or_else(|| sizes.iter().enumerate().max_by_key(|(_, s)| s.y_ppem)).ok_or(freetype::Error::InvalidPixelSize)?;
            face.select_size(strike as i32)?;
            Some(pixel_size * 64.0 / size.y_ppem.max(1) as f64)
        } else {
            face.set_char_size(xsize, xsize, 0, 0)?;
            None
        };
        let is_bold_face = face.style_flags().contains(freetype::face::StyleFlag::BOLD);
        // `calculateActualWeight` reads OS/2 usWeightClass: the faces here are regular (400)
        let embolden = bold && !is_bold_face && !face.is_fixed_width() && pixel_size < 64.0 && strike_scale.is_none();
        let m = face.size_metrics().ok_or(freetype::Error::InvalidSizeHandle)?;
        let k = strike_scale.unwrap_or(1.0);
        let ft = ((m.ascender as f64 * k) as i64, (-m.descender as f64 * k) as i64, ((m.height - m.ascender + m.descender) as f64 * k) as i64);
        let subpixel = settings.hint.subpixel_positions();
        let (ascender, descender, leading) = line_metrics(path, pixel_size, i64::from(face.em_size()), subpixel, ft);
        let colour = face.has_color();
        Ok(QtFace { face, _lib: lib, hint: settings.hint, settings, embolden, oblique: false, colour, strike_scale, ascender, descender, leading })
    }

    /// The face with its glyphs slanted (`on`) as Qt slants an italic style for a face that has no italic: FreeType's shear
    /// of the outline, which leaves the advances as they are. A bitmap-only face is not slanted.
    pub fn with_oblique(mut self, on: bool) -> Self {
        self.oblique = on && self.strike_scale.is_none();
        self
    }

    /// A bitmap-only face whose strike is scaled to the run's size (its advances carry no GPOS kern).
    pub fn is_scaled_bitmap(&self) -> bool {
        self.strike_scale.is_some()
    }

    /// Glyph index of a code point (`QFontEngineFT::glyphIndex`).
    pub fn glyph_index(&self, ch: char) -> Option<u32> {
        self.face.get_char_index(ch as usize)
    }

    /// Ascent / descent / leading in logical px as `QFontEngine::ascent() / descent() / leading()` of Qt 6.12 (see [`line_metrics`]).
    pub fn ascent(&self) -> f64 {
        self.ascender as f64 / 64.0
    }

    pub fn descent(&self) -> f64 {
        self.descender as f64 / 64.0
    }

    pub fn leading(&self) -> f64 {
        self.leading as f64 / 64.0
    }

    /// `QFontEngineFT::loadFlags` (`qfontengine_ft.cpp:1139`): `FT_LOAD_DEFAULT | default_load_flags` (`FT_LOAD_IGNORE_GLOBAL_ADVANCE_WIDTH`),
    /// target MONO for the mono format, LIGHT for `HintLight`, NORMAL else (`FT_LOAD_NO_BITMAP` for outline faces), `NO_HINTING` for
    /// `HintNone`, `FORCE_AUTOHINT` from `FC_AUTOHINT`.
    fn load_flags(&self, hint: HintStyle) -> LoadFlag {
        // (the crate spells the constant IGNORE_GLOBAL_ADVANCE_WITH)
        let mut flags = LoadFlag::IGNORE_GLOBAL_ADVANCE_WITH;
        // a bitmap-only face has nothing but its bitmaps; a colour face's glyphs load as colour pictures
        if self.strike_scale.is_none() {
            flags |= LoadFlag::NO_BITMAP;
        }
        if self.colour {
            flags |= LoadFlag::COLOR;
        }
        if hint == HintStyle::None {
            flags |= LoadFlag::NO_HINTING;
        } else if self.settings.format == GlyphFormat::Mono {
            flags |= LoadFlag::TARGET_MONO;
        } else if hint == HintStyle::Light {
            flags |= LoadFlag::TARGET_LIGHT;
        } else {
            flags |= LoadFlag::TARGET_NORMAL;
        }
        if self.settings.force_autohint {
            flags |= LoadFlag::FORCE_AUTOHINT;
        }
        flags
    }

    /// Advance of a glyph in 26.6 logical px as `QTextEngine::shapeTextWithHarfbuzzNG` ends up with it: Qt Quick's `Text` shapes with
    /// `useDesignMetrics` (renderType != NativeRendering, `qquicktext.cpp:514`), so `recalcAdvances` returns the design advance
    /// `linearHoriAdvance >> 10`; the engines without horizontal subpixel positions (medium/full hinting) then round it to a whole
    /// pixel (`qtextengine.cpp:1782`).
    pub fn advance(&self, glyph: u32, kern: i64) -> i64 {
        self.face.set_transform(&mut ffi::FT_Matrix { xx: 0x10000, xy: 0, yx: 0, yy: 0x10000 }, &mut ffi::FT_Vector { x: 0, y: 0 });
        if self.face.load_glyph(glyph, self.load_flags(self.hint)).is_err() {
            return 0;
        }
        // HarfBuzz's `x_advance` = the font function's advance (the design advance) + the GPOS `kern` of the pair; the rounding comes after
        // a strike's bitmap has no design advance: its own advance scaled from the strike to the request
        let design = match self.strike_scale {
            Some(k) => (self.face.glyph().advance().x as f64 * k) as i64,
            None => self.face.glyph().linear_hori_advance() >> 10,
        };
        let advance = design + kern;
        if self.hint.subpixel_positions() { advance } else { (advance + 32) & !63 }
    }

    /// The glyph's advance in font units (`hmtx`), unscaled.
    pub fn units_advance(&self, glyph: u32) -> i64 {
        if self.face.load_glyph(glyph, LoadFlag::NO_SCALE | LoadFlag::NO_RECURSE).is_err() {
            return 0;
        }
        self.face.glyph().metrics().horiAdvance
    }

    pub fn units_per_em(&self) -> i64 {
        i64::from(self.face.em_size()).max(1)
    }

    /// `units` font units scaled the way HarfBuzz scales them for Qt's font (`hb_font_set_scale(pixelSize * 64)`, `em_mult`:
    /// `(v * x_mult + 32768) >> 16`, `x_mult = (scale << 16) / upem`), 26.6 logical px.
    pub fn scale_units(&self, units: i64, pixel_size: f64) -> i64 {
        let x_mult = ((qround(pixel_size) * 64) << 16) / self.units_per_em();
        (units * x_mult + 32768) >> 16
    }

    /// `QFontEngineFT::alphaMapBoundingBox` at the identity transform (what `QSGSoftwareGlyphNode::calculateBoundingRect` asks for): the
    /// glyph box in whole px from the unscaled metrics, `(left, top, width, height)` with `top` positive upward (`loadGlyph`,
    /// `fetchMetricsOnly`: FLOOR/CEIL of the bearings, `qfontengine_ft.cpp:1898`).
    pub fn metrics_box(&self, glyph: u32) -> (i64, i64, i64, i64) {
        self.face.set_transform(&mut ffi::FT_Matrix { xx: 0x10000, xy: 0, yx: 0, yy: 0x10000 }, &mut ffi::FT_Vector { x: 0, y: 0 });
        if self.face.load_glyph(glyph, self.load_flags(self.hint)).is_err() {
            return (0, 0, 0, 0);
        }
        if self.embolden {
            unsafe { ffi::FT_GlyphSlot_Embolden(self.face.raw().glyph) }; // loadGlyph embolden also for the metrics-only path
        }
        if self.oblique {
            unsafe { ffi::FT_GlyphSlot_Oblique(self.face.raw().glyph) };
        }
        let m = self.face.glyph().metrics();
        let k = self.strike_scale.unwrap_or(1.0);
        let scaled = |v: ffi::FT_Pos| (v as f64 * k) as i64;
        let (mut bx, by, mut w, h) = (scaled(m.horiBearingX), scaled(m.horiBearingY), scaled(m.width), scaled(m.height));
        if self.oblique {
            // The shear moves a point by 0x0366A / 0x10000 of its height over the baseline: the box takes in the top of the glyph
            // leaning right and its part below the baseline leaning left (FT_GlyphSlot_Oblique leaves the metrics as they were).
            let shear = |y: i64| y * 0x0366A / 0x10000;
            let (left, right) = (bx + shear(by - h).min(0), bx + w + shear(by).max(0));
            (bx, w) = (left, right - left);
        }
        let floor = |v: i64| v & !63;
        let ceil = |v: i64| (v + 63) & !63;
        let (left, right, bottom, top) = (floor(bx), ceil(bx + w), floor(by - h), ceil(by));
        (left >> 6, top >> 6, (right - left) >> 6, (top - bottom) >> 6)
    }

    /// Rasterise `glyph` as `loadGlyph` does for the cache of a painter with the pure scale `dpr` (identity at 1.0), at the
    /// subpixel offset `subpixel_x` (26.6: 0, 16, 32 or 48).
    pub fn bitmap(&self, glyph: u32, dpr: f64, subpixel_x: i64) -> Option<GlyphBitmap> {
        // loadGlyphFor: a scale transform (not a pure rotation) disables hinting for this load
        let scaled = (dpr - 1.0).abs() > f64::EPSILON * 8.0;
        let hint = if scaled { HintStyle::None } else { self.hint };
        // QTransformToFTMatrix: FT_Fixed(m * 65536) truncates
        let mut matrix = ffi::FT_Matrix { xx: (dpr * 65536.0) as ffi::FT_Fixed, xy: 0, yx: 0, yy: (dpr * 65536.0) as ffi::FT_Fixed };
        // `loadGlyphFor`: no subpixel delta for the mono format
        let mono = self.settings.format == GlyphFormat::Mono;
        let mut delta = ffi::FT_Vector { x: if mono { 0 } else { subpixel_x as ffi::FT_Pos }, y: 0 };
        self.face.set_transform(&mut matrix, &mut delta);
        self.face.load_glyph(glyph, self.load_flags(hint)).ok()?;
        if self.embolden {
            // FT_GlyphSlot_Embolden on the slot of the face just loaded
            unsafe { ffi::FT_GlyphSlot_Embolden(self.face.raw().glyph) };
        }
        if self.oblique {
            unsafe { ffi::FT_GlyphSlot_Oblique(self.face.raw().glyph) };
        }
        let slot: &GlyphSlot = self.face.glyph();
        // `renderMode` of `loadGlyph` (`:1955`): LIGHT for `HintLight` (the engine's hint style, not the per-load one), MONO for the mono
        // format; the A32 format would use LCD / LCD_V and is drawn as A8 (see `GlyphFormat::A32`).
        let mode = if mono {
            RenderMode::Mono
        } else if self.settings.hint == HintStyle::Light {
            RenderMode::Light
        } else {
            RenderMode::Normal
        };
        // `FT_Library_SetLcdFilter(lib, lcdFilterType)` around the render, then NONE (a no-op for grey and mono; FreeType built without
        // subpixel rendering answers Unimplemented_Feature, which Qt ignores too)
        // SAFETY: the library handle is alive for as long as `self._lib`.
        unsafe { ffi::FT_Library_SetLcdFilter(self._lib.raw(), self.settings.lcd_filter as ffi::FT_LcdFilter) };
        let rendered = slot.render_glyph(mode);
        // SAFETY: as above.
        unsafe { ffi::FT_Library_SetLcdFilter(self._lib.raw(), ffi::FT_LCD_FILTER_NONE) };
        rendered.ok()?;
        let bmp = slot.bitmap();
        if bmp.pixel_mode().ok() == Some(freetype::bitmap::PixelMode::Bgra) {
            // a strike is drawn at its own size (FreeType's transform moves outlines only): scale it to the device size
            return colour_bitmap(slot, self.strike_scale.map_or(1.0, |k| k * dpr));
        }
        let (width, rows, pitch) = (bmp.width() as usize, bmp.rows() as usize, bmp.pitch().unsigned_abs() as usize);
        if width == 0 || rows == 0 {
            return None;
        }
        let buf = bmp.buffer();
        let mut data = Vec::with_capacity(width * rows);
        for r in 0..rows {
            if mono {
                // 1 bit per pixel, most significant bit first: a set bit is full coverage (`qt_bitmapblit` paints the pen colour)
                data.extend((0..width).map(|c| if buf[r * pitch + c / 8] & (0x80 >> (c % 8)) != 0 { 255 } else { 0 }));
            } else {
                data.extend_from_slice(&buf[r * pitch..r * pitch + width]);
            }
        }
        Some(GlyphBitmap { left: slot.bitmap_left(), top: slot.bitmap_top(), width, rows, data, colour: false })
    }

    /// `QFontEngine::subPixelPositionFor` for the x of a device position (26.6 in, 26.6 out in {0, 16, 32, 48}).
    pub fn subpixel_for(&self, fixed_x: i64) -> i64 {
        if !self.hint.subpixel_positions() {
            return 0;
        }
        subpixel_quarter(fixed_x)
    }
}

/// The slot's premultiplied BGRA picture scaled by `factor`: each device pixel is the area average of the source pixels under it
/// (premultiplied values, so edges do not darken); `left` / `top` scaled with it.
fn colour_bitmap(slot: &GlyphSlot, factor: f64) -> Option<GlyphBitmap> {
    let bmp = slot.bitmap();
    let (w, h, pitch) = (bmp.width() as usize, bmp.rows() as usize, bmp.pitch().unsigned_abs() as usize);
    if w == 0 || h == 0 || factor.is_nan() || factor <= 0.0 {
        return None;
    }
    let buf = bmp.buffer();
    let (dw, dh) = (((w as f64 * factor).round() as usize).max(1), ((h as f64 * factor).round() as usize).max(1));
    let (fx, fy) = (w as f64 / dw as f64, h as f64 / dh as f64);
    let mut data = Vec::with_capacity(dw * dh * 4);
    for y in 0..dh {
        let (y0, y1) = (y as f64 * fy, (y + 1) as f64 * fy);
        for x in 0..dw {
            let (x0, x1) = (x as f64 * fx, (x + 1) as f64 * fx);
            let (mut acc, mut area) = ([0.0f64; 4], 0.0);
            for sy in (y0.floor() as usize)..(y1.ceil() as usize).min(h) {
                let wy = y1.min(sy as f64 + 1.0) - y0.max(sy as f64);
                for sx in (x0.floor() as usize)..(x1.ceil() as usize).min(w) {
                    let wxy = (x1.min(sx as f64 + 1.0) - x0.max(sx as f64)) * wy;
                    if wxy <= 0.0 {
                        continue;
                    }
                    let at = sy * pitch + sx * 4;
                    for (a, c) in acc.iter_mut().zip(&buf[at..at + 4]) {
                        *a += f64::from(*c) * wxy;
                    }
                    area += wxy;
                }
            }
            data.extend(acc.map(|v| if area > 0.0 { (v / area).round().min(255.0) as u8 } else { 0 }));
        }
    }
    let scale = |v: i32| (f64::from(v) * factor).round() as i32;
    Some(GlyphBitmap { left: scale(slot.bitmap_left()), top: scale(slot.bitmap_top()), width: dw, rows: dh, data, colour: true })
}

/// The arithmetic of `QFontEngine::subPixelPositionFor` (count 4): a nonzero QFixed `v` becomes `v - floor(v) + 1` (one 26.6 unit),
/// then `floor(v * 4) / 4`.
pub fn subpixel_quarter(fixed_x: i64) -> i64 {
    if fixed_x == 0 {
        return 0;
    }
    let frac = fixed_x - (fixed_x & !63) + 1;
    ((frac * 4) & !63) / 4
}

/// `blend_pixel(dst, src, coverage)` on premultiplied ARGB bytes `[b, g, r, a]` (qdrawhelper_p.h:645).
pub fn blend_pixel(dst: &mut [u8; 4], src_pm: [u8; 4], coverage: u32) {
    if coverage == 0 {
        return;
    }
    // BYTE_MUL(x, a) per byte: t = x*a + 0x80; (t + (t >> 8)) >> 8
    let byte_mul = |x: u32, a: u32| -> u32 {
        let t = x * a + 0x80;
        (t + (t >> 8)) >> 8
    };
    let s: [u32; 4] = if coverage == 255 { src_pm.map(u32::from) } else { src_pm.map(|c| byte_mul(u32::from(c), coverage)) };
    let inv = 255 - s[3];
    for i in 0..4 {
        dst[i] = (s[i] + byte_mul(u32::from(dst[i]), inv)).min(255) as u8;
    }
}

/// `QRasterPaintEngine` pen colour with painter opacity: `qPremultiplyWithExtraAlpha(color, intOpacity)`, `intOpacity =
/// (int)(opacity * 256)` (`qpaintengine_raster.cpp:766`); the result as premultiplied 8-bit `[r, g, b, a]`.
pub fn pen_premultiplied(rgba: [u8; 4], opacity: f64) -> [u8; 4] {
    let alpha256 = (opacity * 256.0) as u32;
    // 16-bit channels as QRgba64: c8 * 257, extra alpha: a16 * alpha256 >> 8
    let a16 = (u32::from(rgba[3]) * 257 * alpha256) >> 8;
    let pm = |c: u8| -> u8 {
        let c16 = u32::from(c) * 257;
        // qPremultiply(QRgba64): (c * a + 32767) / 65535 (div_65535)
        let v = (c16 * a16 + 32767) / 65535;
        ((v + 128) / 257).min(255) as u8
    };
    let a = ((a16 + 128) / 257).min(255) as u8;
    [pm(rgba[0]), pm(rgba[1]), pm(rgba[2]), a]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hint_style_follows_the_dpr_rule() {
        assert_eq!(HintStyle::for_output(1.0, Some(2)), HintStyle::Medium);
        assert_eq!(HintStyle::for_output(1.4, Some(1)), HintStyle::None);
        assert_eq!(HintStyle::for_output(1.0, Some(1)), HintStyle::Light);
        assert_eq!(HintStyle::for_output(1.0, None), HintStyle::Full);
        assert_eq!(HintStyle::for_output(1.0, Some(0)), HintStyle::None);
    }

    #[test]
    fn subpixel_position_quarters() {
        // QFixed 0.30 -> 0.25, 5.0 -> 0 (one unit above the integer is below the first quarter)
        assert_eq!(subpixel_quarter(19), 16);
        assert_eq!(subpixel_quarter(5 * 64), 0);
        assert_eq!(subpixel_quarter(0), 0);
        assert_eq!(subpixel_quarter(5 * 64 + 40), 32);
        assert_eq!(subpixel_quarter(-30), 0.max(subpixel_quarter(-30)));
    }

    #[test]
    fn blend_over_transparent_scales_by_coverage() {
        let mut dst = [0u8; 4];
        blend_pixel(&mut dst, [100, 120, 140, 255], 128);
        assert_eq!(dst, [50, 60, 70, 128]);
        let mut dst = [10, 10, 10, 255];
        blend_pixel(&mut dst, [200, 200, 200, 255], 255);
        assert_eq!(dst, [200, 200, 200, 255]);
    }
}
