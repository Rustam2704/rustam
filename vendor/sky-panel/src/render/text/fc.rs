//! Per-font rendering settings from fontconfig, as Qt 6.12.0 reads them (tag v6.12.0, read at `work/2026-11-04-panel-rust/src-qt/`):
//! `QFontconfigDatabase::setupFontEngine` (`text/unix/qfontconfigdatabase.cpp:1035-1195`), with `defaultHintStyleFromMatch` (`:705`) and
//! `subpixelTypeFromMatch` (`:746`).
//!
//! What Qt does, step by step (and what this module does):
//! 1. Pattern: `FC_FAMILY` = the family, `FC_FILE` + `FC_INDEX` of the face (when known), `FC_PIXEL_SIZE` (when non-zero), then
//!    `FcConfigSubstitute(nullptr, pattern, FcMatchPattern)` and `FcDefaultSubstitute`.
//! 2. With `FC_VARIABLE` (fontconfig >= 2.13.1, always here): when the face has a file, the system and application font sets are walked
//!    for the same file + index among the NON-variable fonts (a font whose `FC_PIXEL_SIZE` differs from the request is skipped) and the
//!    match is `FcFontRenderPrepare(nullptr, pattern, thatFont)` (`FcFontMatch` ignores `FC_INDEX`). Otherwise `FcFontMatch`.
//! 3. From the match: `FC_HINT_STYLE` (`defaultHintStyleFromMatch`), `FC_AUTOHINT` (`forceAutoHint`), `FC_LCD_FILTER` (`lcdFilterType`),
//!    `FC_ANTIALIAS` (unless forced), `FC_RGBA` (`subpixelTypeFromMatch`, only when anti-aliased). `FC_HINTING` is NOT read by Qt (grep of
//!    the whole tree: no use); it is recorded here for the record only.
//! 4. Anti-aliasing is forced on when the DPR is not 1 (`isDprScaling()`), so `FC_ANTIALIAS` only counts at DPR 1.
//! 5. Glyph format: anti-aliased -> A8 (no subpixel layout) or A32 (a layout from `FC_RGBA`); not anti-aliased -> Mono.
//!
//! The Xft resources (`nativeResourceForScreen("hintstyle" | "antialiasingEnabled" | "subpixeltype")`) exist only in the XCB plugin
//! (`grep` of `src/plugins/platforms`): on Wayland and offscreen they are 0, so `preferXftConf` never changes a value and the
//! fontconfig match decides (also under KDE, where `preferXftConf` is false anyway).
//!
//! The plain `extern "C"` block below is the binding (no crate: `yeslogic-fontconfig-sys` needs `dlib` dispatch macros for what are
//! nineteen calls). It links the system `libfontconfig`.

use std::ffi::{CStr, CString, c_char, c_double, c_int, c_uchar, c_void};
use std::os::unix::ffi::OsStrExt;
use std::path::{Path, PathBuf};

use super::ft::HintStyle;

type FcBool = c_int;
type FcChar8 = c_uchar;

#[repr(C)]
struct FcFontSet {
    nfont: c_int,
    sfont: c_int,
    fonts: *mut *mut c_void,
}

const FC_RESULT_MATCH: c_int = 0;
const FC_MATCH_PATTERN: c_int = 0;
const FC_SET_SYSTEM: c_int = 0;
const FC_SET_APPLICATION: c_int = 1;

#[link(name = "fontconfig")]
unsafe extern "C" {
    fn FcNameParse(name: *const FcChar8) -> *mut c_void;
    fn FcPatternCreate() -> *mut c_void;
    fn FcPatternDestroy(p: *mut c_void);
    fn FcPatternAddString(p: *mut c_void, object: *const c_char, s: *const FcChar8) -> FcBool;
    fn FcPatternAddInteger(p: *mut c_void, object: *const c_char, i: c_int) -> FcBool;
    fn FcPatternAddDouble(p: *mut c_void, object: *const c_char, d: c_double) -> FcBool;
    fn FcPatternAddCharSet(p: *mut c_void, object: *const c_char, c: *const c_void) -> FcBool;
    fn FcPatternGetCharSet(p: *const c_void, object: *const c_char, n: c_int, c: *mut *mut c_void) -> c_int;
    fn FcCharSetCreate() -> *mut c_void;
    fn FcCharSetAddChar(c: *mut c_void, ucs4: u32) -> FcBool;
    fn FcCharSetHasChar(c: *const c_void, ucs4: u32) -> FcBool;
    fn FcCharSetDestroy(c: *mut c_void);
    fn FcFontSort(config: *mut c_void, p: *mut c_void, trim: FcBool, csp: *mut *mut c_void, result: *mut c_int) -> *mut FcFontSet;
    fn FcFontSetDestroy(set: *mut FcFontSet);
    fn FcPatternGetInteger(p: *const c_void, object: *const c_char, n: c_int, i: *mut c_int) -> c_int;
    fn FcPatternGetBool(p: *const c_void, object: *const c_char, n: c_int, b: *mut FcBool) -> c_int;
    fn FcPatternGetDouble(p: *const c_void, object: *const c_char, n: c_int, d: *mut c_double) -> c_int;
    fn FcPatternGetString(p: *const c_void, object: *const c_char, n: c_int, s: *mut *mut FcChar8) -> c_int;
    fn FcConfigSubstitute(config: *mut c_void, p: *mut c_void, kind: c_int) -> FcBool;
    fn FcDefaultSubstitute(p: *mut c_void);
    fn FcFontMatch(config: *mut c_void, p: *mut c_void, result: *mut c_int) -> *mut c_void;
    fn FcFontRenderPrepare(config: *mut c_void, pat: *mut c_void, font: *mut c_void) -> *mut c_void;
    fn FcConfigGetFonts(config: *mut c_void, set: c_int) -> *mut FcFontSet;
    fn FcConfigCreate() -> *mut c_void;
    fn FcConfigDestroy(config: *mut c_void);
    fn FcConfigParseAndLoadFromMemory(config: *mut c_void, s: *const FcChar8, complain: FcBool) -> FcBool;
    fn FcConfigBuildFonts(config: *mut c_void) -> FcBool;
    fn FcConfigAppFontAddFile(config: *mut c_void, file: *const FcChar8) -> FcBool;
}

/// A fontconfig configuration: the process-wide current one (what Qt uses: `FcConfigGetCurrent()` via a null config) or a private
/// one built from a configuration text (tests).
pub struct FcConfig(*mut c_void);

// A private config is only used from the thread that owns the `TextEngine`; the current one is the library's own global.
unsafe impl Send for FcConfig {}

impl FcConfig {
    /// The current configuration (`FcConfig *` null: initialised on first use from `FONTCONFIG_FILE` or `/etc/fonts/fonts.conf`, which
    /// includes `$XDG_CONFIG_HOME/fontconfig/conf.d` and `~/.config/fontconfig/conf.d`).
    pub fn current() -> FcConfig {
        FcConfig(std::ptr::null_mut())
    }

    /// A private configuration from `xml` with the font files `fonts` as application fonts (hermetic tests).
    pub fn from_memory(xml: &str, fonts: &[&Path]) -> Option<FcConfig> {
        let text = CString::new(xml).ok()?;
        // SAFETY: plain construction calls; the config is destroyed in `Drop`.
        unsafe {
            let c = FcConfigCreate();
            if c.is_null() {
                return None;
            }
            let cfg = FcConfig(c);
            if FcConfigParseAndLoadFromMemory(c, text.as_ptr().cast(), 1) == 0 {
                return None;
            }
            for f in fonts {
                let p = CString::new(f.to_str()?).ok()?;
                if FcConfigAppFontAddFile(c, p.as_ptr().cast()) == 0 {
                    return None;
                }
            }
            if FcConfigBuildFonts(c) == 0 {
                return None;
            }
            Some(cfg)
        }
    }
}

impl Drop for FcConfig {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: created by `FcConfigCreate` in `from_memory` and never shared.
            unsafe { FcConfigDestroy(self.0) };
        }
    }
}

/// An `FcPattern`: owned (destroyed on drop) or borrowed from a font set (never destroyed).
struct Pattern(*mut c_void, bool);

impl Pattern {
    fn new() -> Pattern {
        // SAFETY: returns an owned pattern (null only on out-of-memory, which every later call tolerates).
        Pattern(unsafe { FcPatternCreate() }, true)
    }

    fn owned(p: *mut c_void) -> Pattern {
        Pattern(p, true)
    }

    fn borrowed(p: *mut c_void) -> Pattern {
        Pattern(p, false)
    }

    fn none() -> Pattern {
        Pattern(std::ptr::null_mut(), false)
    }

    fn add_string(&mut self, object: &CStr, value: &str) {
        if let Ok(v) = CString::new(value) {
            // SAFETY: both strings are NUL terminated; fontconfig copies the value.
            unsafe { FcPatternAddString(self.0, object.as_ptr(), v.as_ptr().cast()) };
        }
    }

    fn add_int(&mut self, object: &CStr, value: i32) {
        // SAFETY: valid pattern and object name.
        unsafe { FcPatternAddInteger(self.0, object.as_ptr(), value) };
    }

    fn add_double(&mut self, object: &CStr, value: f64) {
        // SAFETY: valid pattern and object name.
        unsafe { FcPatternAddDouble(self.0, object.as_ptr(), value) };
    }

    fn int(&self, object: &CStr) -> Option<i32> {
        let mut v = 0;
        // SAFETY: valid pattern, out pointer to a local.
        (unsafe { FcPatternGetInteger(self.0, object.as_ptr(), 0, &mut v) } == FC_RESULT_MATCH).then_some(v)
    }

    fn bool(&self, object: &CStr) -> Option<bool> {
        let mut v = 0;
        // SAFETY: valid pattern, out pointer to a local.
        (unsafe { FcPatternGetBool(self.0, object.as_ptr(), 0, &mut v) } == FC_RESULT_MATCH).then_some(v != 0)
    }

    /// The first string value of `object`, copied out (the pointer belongs to the pattern).
    fn string(&self, object: &CStr) -> Option<Vec<u8>> {
        let mut s: *mut FcChar8 = std::ptr::null_mut();
        // SAFETY: valid pattern; `s` is set to a string owned by the pattern.
        let found = unsafe { FcPatternGetString(self.0, object.as_ptr(), 0, &mut s) } == FC_RESULT_MATCH && !s.is_null();
        // SAFETY: NUL terminated string owned by the pattern, copied before the pattern can go away.
        found.then(|| unsafe { CStr::from_ptr(s.cast()) }.to_bytes().to_vec())
    }
}

impl Drop for Pattern {
    fn drop(&mut self) {
        if self.1 && !self.0.is_null() {
            // SAFETY: owned pattern.
            unsafe { FcPatternDestroy(self.0) };
        }
    }
}

/// What `fc-match` prints for a pattern: the file, the face index, whether the face is a variable font.
pub struct Matched {
    pub file: PathBuf,
    pub index: i32,
    pub variable: bool,
}

/// The font fontconfig chooses for a pattern in `fc-match` syntax (`Inter`, `Noto Sans,DejaVu Sans:weight=80:slant=italic`):
/// `FcNameParse` -> `FcConfigSubstitute(config, pattern, FcMatchPattern)` -> `FcDefaultSubstitute` -> `FcFontMatch`, then `FC_FILE`,
/// `FC_INDEX`, `FC_VARIABLE` of the result. `None`: the pattern does not parse (or holds a NUL), nothing matched, or the match has no file.
pub fn match_pattern(config: &FcConfig, pattern: &str) -> Option<Matched> {
    let text = CString::new(pattern).ok()?;
    // SAFETY: NUL terminated name; returns an owned pattern (null when the name does not parse).
    let parsed = Pattern::owned(unsafe { FcNameParse(text.as_ptr().cast()) });
    if parsed.0.is_null() {
        return None;
    }
    let mut result = 0;
    // SAFETY: valid pattern; a null config is the current one; the returned pattern is owned by `found`.
    let found = unsafe {
        FcConfigSubstitute(config.0, parsed.0, FC_MATCH_PATTERN);
        FcDefaultSubstitute(parsed.0);
        Pattern::owned(FcFontMatch(config.0, parsed.0, &mut result))
    };
    if found.0.is_null() {
        return None;
    }
    let file = found.string(c"file").filter(|f| !f.is_empty())?;
    Some(Matched {
        file: PathBuf::from(std::ffi::OsStr::from_bytes(&file)),
        index: found.int(c"index").unwrap_or(0),
        variable: found.bool(c"variable").unwrap_or(false),
    })
}

/// The fonts fontconfig would fall back to for `ch` in a text of `family`, best first (`FcFontSort`, as Qt's fallback list is
/// built), only those whose character set really has `ch`: `(file, index of the face in the file)`.
pub fn fallback_for(config: &FcConfig, family: &str, ch: char) -> Vec<(PathBuf, i32)> {
    let mut pattern = Pattern::new();
    if pattern.0.is_null() {
        return Vec::new();
    }
    pattern.add_string(c"family", family);
    // SAFETY: the charset is owned here; the pattern keeps its own reference to the value it is given.
    let charset = unsafe { FcCharSetCreate() };
    if charset.is_null() {
        return Vec::new();
    }
    // SAFETY: valid charset and pattern; the charset is released once, after the pattern took it.
    let added = unsafe { FcCharSetAddChar(charset, ch as u32) != 0 && FcPatternAddCharSet(pattern.0, c"charset".as_ptr(), charset) != 0 };
    unsafe { FcCharSetDestroy(charset) };
    if !added {
        return Vec::new();
    }
    let mut result = 0;
    // SAFETY: valid config and pattern; the sorted set is owned here until `FcFontSetDestroy` below.
    let sorted = unsafe {
        FcConfigSubstitute(config.0, pattern.0, FC_MATCH_PATTERN);
        FcDefaultSubstitute(pattern.0);
        FcFontSort(config.0, pattern.0, 1, std::ptr::null_mut(), &mut result)
    };
    if sorted.is_null() {
        return Vec::new();
    }
    let mut out = Vec::new();
    // SAFETY: every entry belongs to the sorted set and is valid until the set is destroyed; a charset read from a pattern
    // belongs to that pattern.
    unsafe {
        for i in 0..usize::try_from((*sorted).nfont).unwrap_or(0) {
            let font = Pattern::borrowed(*(*sorted).fonts.add(i));
            let mut chars = std::ptr::null_mut();
            if FcPatternGetCharSet(font.0, c"charset".as_ptr(), 0, &mut chars) != FC_RESULT_MATCH || chars.is_null() || FcCharSetHasChar(chars, ch as u32) == 0 {
                continue;
            }
            if let Some(file) = font.string(c"file").filter(|f| !f.is_empty()) {
                out.push((PathBuf::from(std::ffi::OsStr::from_bytes(&file)), font.int(c"index").unwrap_or(0)));
            }
        }
        FcFontSetDestroy(sorted);
    }
    out
}

/// The first family name of every font of the configuration (system and application sets), as `fc-list : family` lists them;
/// not sorted, with repeats.
pub fn families(config: &FcConfig) -> Vec<String> {
    let mut out = Vec::new();
    for set in [FC_SET_SYSTEM, FC_SET_APPLICATION] {
        // SAFETY: the set belongs to the config and outlives this loop; null means no such set.
        let fonts = unsafe { FcConfigGetFonts(config.0, set) };
        if fonts.is_null() {
            continue;
        }
        // SAFETY: `fonts` is a valid FcFontSet with `nfont` entries.
        let (n, list) = unsafe { ((*fonts).nfont, (*fonts).fonts) };
        for i in 0..usize::try_from(n).unwrap_or(0) {
            // SAFETY: i < nfont; the pattern belongs to the set.
            let font = Pattern::borrowed(unsafe { *list.add(i) });
            if let Some(name) = font.string(c"family") {
                out.push(String::from_utf8_lossy(&name).into_owned());
            }
        }
    }
    out
}

/// `FC_HINT_*` of `FC_HINT_STYLE`.
const FC_HINT_NONE: i32 = 0;
const FC_HINT_SLIGHT: i32 = 1;
const FC_HINT_MEDIUM: i32 = 2;
const FC_HINT_FULL: i32 = 3;

/// `QFontEngine::SubpixelAntialiasingType`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Subpixel {
    None,
    Rgb,
    Bgr,
    Vrgb,
    Vbgr,
}

/// `QFontEngine::GlyphFormat` of the engine after `setupFontEngine`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GlyphFormat {
    /// 1 bit per pixel (`antialias` false).
    Mono,
    /// 8 bit coverage (the grey anti-aliased format).
    A8,
    /// three coverages per pixel (a subpixel layout from `FC_RGBA`): FreeType `LCD` render, `qt_alphargbblit`. Not implemented by the
    /// panel's blitter: such glyphs are drawn as `A8` (the owner's fontconfig has no `rgba`; see `50-done-1-6-fix2.md`).
    A32,
}

/// What fontconfig said about one font (DPR independent; see [`FontSettings::resolve`] for the engine values at a DPR).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FontSettings {
    /// A match exists (`FcFontMatch` returned a pattern). Without one Qt keeps its engine defaults (`HintFull`, grey, filter default).
    pub matched: bool,
    /// `FC_HINT_STYLE` of the match (0 none, 1 slight, 2 medium, 3 full).
    pub hint_style: Option<i32>,
    /// `FC_HINTING`: recorded only, Qt does not read it.
    pub hinting: Option<bool>,
    /// `FC_ANTIALIAS` of the match.
    pub antialias: Option<bool>,
    /// `FC_RGBA` of the match (0 unknown, 1 rgb, 2 bgr, 3 vrgb, 4 vbgr, 5 none).
    pub rgba: Option<i32>,
    /// `FC_AUTOHINT` (`forceAutoHint`).
    pub autohint: bool,
    /// `FC_LCD_FILTER` (`lcdFilterType`; engine default `FT_LCD_FILTER_DEFAULT` = 1).
    pub lcd_filter: Option<i32>,
}

/// The settings of the engine at one DPR (`setupFontEngine` result).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EngineSettings {
    pub hint: HintStyle,
    pub antialias: bool,
    pub subpixel: Subpixel,
    pub format: GlyphFormat,
    pub force_autohint: bool,
    /// `FT_LcdFilter` value handed to `FT_Library_SetLcdFilter` around `FT_Render_Glyph`.
    pub lcd_filter: i32,
}

/// `FT_LCD_FILTER_DEFAULT`.
const FT_LCD_FILTER_DEFAULT: i32 = 1;

impl FontSettings {
    /// Ask fontconfig for `family` at the LOGICAL `pixel_size` (`fontDef.pixelSize`; 0 = no `FC_PIXEL_SIZE`), the face being the file
    /// `file` with index `index` when given (`QFontEngine::faceId()`).
    pub fn query(config: &FcConfig, family: &str, pixel_size: f64, file: Option<(&Path, i32)>) -> FontSettings {
        let mut pattern = Pattern::new();
        pattern.add_string(c"family", family);
        let file_str = file.and_then(|(p, _)| p.to_str()).filter(|s| !s.is_empty());
        if let (Some(f), Some((_, index))) = (file_str, file) {
            pattern.add_string(c"file", f);
            pattern.add_int(c"index", index);
        }
        if pixel_size.abs() > f64::EPSILON {
            pattern.add_double(c"pixelsize", pixel_size);
        }
        // SAFETY: valid pattern; a null config is the current one.
        unsafe {
            FcConfigSubstitute(config.0, pattern.0, FC_MATCH_PATTERN);
            FcDefaultSubstitute(pattern.0);
        }
        let mut found = Pattern::none();
        if let (Some(f), Some((_, index))) = (file_str, file) {
            found = Self::walk_sets(config, &pattern, f, index, pixel_size);
        }
        if found.0.is_null() {
            let mut result = 0;
            // SAFETY: valid pattern; the returned pattern is owned by `found`.
            found = Pattern::owned(unsafe { FcFontMatch(config.0, pattern.0, &mut result) });
        }
        if found.0.is_null() {
            return FontSettings::default();
        }
        FontSettings {
            matched: true,
            hint_style: found.int(c"hintstyle"),
            hinting: found.bool(c"hinting"),
            antialias: found.bool(c"antialias"),
            rgba: found.int(c"rgba"),
            autohint: found.bool(c"autohint").unwrap_or(false),
            lcd_filter: found.int(c"lcdfilter"),
        }
    }

    /// The `FC_VARIABLE` branch of `setupFontEngine` (`qfontconfigdatabase.cpp:1085-1125`).
    fn walk_sets(config: &FcConfig, pattern: &Pattern, file: &str, index: i32, pixel_size: f64) -> Pattern {
        for set in [FC_SET_SYSTEM, FC_SET_APPLICATION] {
            // SAFETY: the set belongs to the config and outlives this loop; null means no such set.
            let fonts = unsafe { FcConfigGetFonts(config.0, set) };
            if fonts.is_null() {
                continue;
            }
            // SAFETY: `fonts` is a valid FcFontSet with `nfont` entries.
            let (n, list) = unsafe { ((*fonts).nfont, (*fonts).fonts) };
            for i in 0..usize::try_from(n).unwrap_or(0) {
                // SAFETY: i < nfont; the pattern belongs to the set.
                let font = Pattern::borrowed(unsafe { *list.add(i) });
                // Skip the variable font itself (only named instances and normal fonts count here) and a font whose pixel size differs.
                if font.bool(c"variable") == Some(true) {
                    continue;
                }
                if pixel_size.abs() > f64::EPSILON {
                    let mut d = 0.0;
                    // SAFETY: valid pattern.
                    if unsafe { FcPatternGetDouble(font.0, c"pixelsize".as_ptr(), 0, &mut d) } == FC_RESULT_MATCH && pixel_size != d {
                        continue;
                    }
                }
                let mut s: *mut FcChar8 = std::ptr::null_mut();
                // SAFETY: valid pattern; `s` is set to a string owned by the pattern.
                let has_file = unsafe { FcPatternGetString(font.0, c"file".as_ptr(), 0, &mut s) } == FC_RESULT_MATCH && !s.is_null();
                // SAFETY: NUL terminated string owned by the pattern.
                let same_file = has_file && unsafe { CStr::from_ptr(s.cast()) }.to_bytes() == file.as_bytes();
                if same_file && font.int(c"index") == Some(index) {
                    // SAFETY: both patterns valid; the result is a new owned pattern.
                    return Pattern::owned(unsafe { FcFontRenderPrepare(config.0, pattern.0, font.0) });
                }
            }
        }
        Pattern::none()
    }

    /// The engine values at `dpr` (`setupFontEngine` after the match): hint style by `defaultHintStyleFromMatch` (a DPR != 1 gives
    /// `HintNone`), anti-aliasing forced on at DPR != 1, subpixel layout from `FC_RGBA`.
    pub fn resolve(&self, dpr: f64) -> EngineSettings {
        let scaling = (dpr - 1.0).abs() > f64::EPSILON * 8.0;
        // no match: the engine keeps its initial `HintFull`, `antialias = true`, filter default, no subpixel layout (the `else` branch)
        let hint = if self.matched { HintStyle::for_output(dpr, self.hint_style) } else { HintStyle::Full };
        let antialias = if scaling { true } else { self.antialias.filter(|_| self.matched).unwrap_or(true) };
        let subpixel = if antialias && self.matched {
            match self.rgba {
                Some(1) => Subpixel::Rgb,
                Some(2) => Subpixel::Bgr,
                Some(3) => Subpixel::Vrgb,
                Some(4) => Subpixel::Vbgr,
                _ => Subpixel::None, // unknown, none or no entry (no Xft resource to fall back to)
            }
        } else {
            Subpixel::None
        };
        let format = if !antialias {
            GlyphFormat::Mono
        } else if subpixel == Subpixel::None {
            GlyphFormat::A8
        } else {
            GlyphFormat::A32
        };
        EngineSettings {
            hint,
            antialias,
            subpixel,
            format,
            force_autohint: self.autohint,
            lcd_filter: self.lcd_filter.unwrap_or(FT_LCD_FILTER_DEFAULT),
        }
    }
}

impl HintStyle {
    /// `FC_HINT_STYLE` value -> hint style (`defaultHintStyleFromMatch` switch).
    pub fn from_fc(value: i32) -> HintStyle {
        match value {
            FC_HINT_NONE => HintStyle::None,
            FC_HINT_SLIGHT => HintStyle::Light,
            FC_HINT_MEDIUM => HintStyle::Medium,
            FC_HINT_FULL => HintStyle::Full,
            _ => HintStyle::Full,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DIABLO: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../setup/desktop/share/fonts/Diablo.ttf");

    #[test]
    fn fallback_candidates_contain_the_char() {
        let dejavu = Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf");
        if !Path::new(DIABLO).exists() || !dejavu.exists() {
            eprintln!("fallback test skipped: Diablo or DejaVu Sans is missing");
            return;
        }
        let xml = "<?xml version=\"1.0\"?><!DOCTYPE fontconfig SYSTEM \"fonts.dtd\"><fontconfig></fontconfig>";
        let config = FcConfig::from_memory(xml, &[Path::new(DIABLO), dejavu]).expect("private fontconfig");
        let candidates = fallback_for(&config, "Diablo", '\u{2192}');
        assert_eq!(candidates.first(), Some(&(std::fs::canonicalize(dejavu).expect("the fallback font exists"), 0)));
    }

    fn config(rules: &str) -> FcConfig {
        let xml = format!("<?xml version=\"1.0\"?><!DOCTYPE fontconfig SYSTEM \"fonts.dtd\"><fontconfig>{rules}</fontconfig>");
        FcConfig::from_memory(&xml, &[Path::new(DIABLO)]).expect("private fontconfig")
    }

    fn query(cfg: &FcConfig) -> FontSettings {
        FontSettings::query(cfg, "Diablo", 24.0, Some((Path::new(DIABLO), 0)))
    }

    #[test]
    fn every_setting_is_read_from_the_match() {
        let cfg = config(
            "<match target=\"font\"><edit name=\"hintstyle\" mode=\"assign\"><const>hintmedium</const></edit>\
             <edit name=\"hinting\" mode=\"assign\"><bool>false</bool></edit>\
             <edit name=\"antialias\" mode=\"assign\"><bool>false</bool></edit>\
             <edit name=\"autohint\" mode=\"assign\"><bool>true</bool></edit>\
             <edit name=\"rgba\" mode=\"assign\"><const>bgr</const></edit>\
             <edit name=\"lcdfilter\" mode=\"assign\"><const>lcdlight</const></edit></match>",
        );
        let s = query(&cfg);
        assert!(s.matched);
        assert_eq!(s.hint_style, Some(FC_HINT_MEDIUM));
        assert_eq!(s.hinting, Some(false));
        assert_eq!(s.antialias, Some(false));
        assert_eq!(s.rgba, Some(2));
        assert!(s.autohint);
        assert_eq!(s.lcd_filter, Some(2));
    }

    #[test]
    fn engine_values_follow_set_up_font_engine() {
        let cfg = config(
            "<match target=\"font\"><edit name=\"hintstyle\" mode=\"assign\"><const>hintslight</const></edit>\
             <edit name=\"antialias\" mode=\"assign\"><bool>false</bool></edit>\
             <edit name=\"autohint\" mode=\"assign\"><bool>true</bool></edit></match>",
        );
        let s = query(&cfg);
        // DPR 1: the fontconfig values count; no anti-aliasing = the mono format
        let a = s.resolve(1.0);
        assert_eq!((a.hint, a.antialias, a.format, a.force_autohint), (HintStyle::Light, false, GlyphFormat::Mono, true));
        // DPR != 1: hint none, anti-aliasing forced on (`forcedAntialiasSetting = isDprScaling()`), grey format
        let b = s.resolve(1.4);
        assert_eq!((b.hint, b.antialias, b.format), (HintStyle::None, true, GlyphFormat::A8));

        let cfg = config(
            "<match target=\"font\"><edit name=\"hintstyle\" mode=\"assign\"><const>hintfull</const></edit>\
             <edit name=\"rgba\" mode=\"assign\"><const>vrgb</const></edit></match>",
        );
        let c = query(&cfg).resolve(1.0);
        assert_eq!((c.hint, c.subpixel, c.format), (HintStyle::Full, Subpixel::Vrgb, GlyphFormat::A32));
    }

    #[test]
    fn a_pattern_in_fc_match_syntax_names_the_font_file() {
        let cfg = config("");
        let m = match_pattern(&cfg, "Diablo").expect("the private font is matched");
        // fontconfig names the file by its canonical path
        assert_eq!(m.file, std::fs::canonicalize(DIABLO).expect("the test font exists"));
        assert_eq!(m.index, 0);
        assert!(!m.variable);
        // the same with the options of the panel's own patterns
        assert_eq!(match_pattern(&cfg, "Diablo:weight=80:slant=roman").map(|m| m.file), std::fs::canonicalize(DIABLO).ok());
    }

    #[test]
    fn a_pattern_with_a_nul_is_no_pattern() {
        assert!(match_pattern(&config(""), "Dia\u{0}blo").is_none());
    }

    #[test]
    fn the_families_list_holds_the_family_of_the_private_font() {
        assert!(families(&config("")).iter().any(|f| f == "Diablo"));
    }

    #[test]
    fn no_match_keeps_the_engine_defaults() {
        let none = FontSettings::default().resolve(1.0);
        assert_eq!((none.hint, none.antialias, none.format, none.lcd_filter), (HintStyle::Full, true, GlyphFormat::A8, 1));
        // without a match Qt never calls setDefaultHintStyle: Full even when the DPR is scaled
        assert_eq!(FontSettings::default().resolve(1.4).hint, HintStyle::Full);
    }
}
