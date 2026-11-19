//! The window's fonts: the interface font the desktop names and every other family a piece of text asks for (the reader's
//! monospace), found by name through fontconfig — the way the terminal finds its font — loaded into the one text engine
//! the first time a style names them, and kept. A character a font lacks is drawn from the font fontconfig falls back to
//! (the engine's fallback), so a sign missing in the interface font (❐ ☰ ⌂ ✎ ▾ ▸ in Inter) is never an empty box.
//!
//! The owner of the names is `Fonts`: a style says `UI` or a family name; `Fonts` gives the engine the family of the
//! file fontconfig chose for it. The interface font is read once at the start (`desktop_ui_family`): the window has no
//! event of changed desktop settings.
//!
//! The engine (the panel's, used as it is) is given its font files when it is made and picks a face by family name and
//! boldness: the first face of the family in loading order whose boldness is the style's. A new family therefore makes a
//! new engine with one file more (its glyph caches start empty; it happens once per family). A family whose files would make
//! the engine draw another face than fontconfig chose (a collection of many weights such as Inter.ttc: its first bold face is
//! Black, not Bold) is refused, and its pieces are drawn in the interface font, or the interface in `FALLBACK_UI`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::panel_render::text::{Raster, Run, TextEngine, TextStyle, fc};
use tiny_skia::Pixmap;

/// The family a style names for the interface font.
pub const UI: &str = "";
/// The interface font when the desktop names none, or names one fontconfig cannot find: the font the window had before.
pub const FALLBACK_UI: &str = "DejaVu Sans";
/// The interface font of the window unless `--ui-font` names another: DejaVu Sans, the owner's decision of 19.11
/// (TASK.md item 25: "the interface font is DejaVu Sans for now"; Inter is switched on by `--ui-font desktop`).
pub const DEFAULT_UI: &str = "DejaVu Sans";

/// Which interface font the window asks for (`--ui-font`).
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum UiFont {
    /// No key: `DEFAULT_UI`.
    #[default]
    Default,
    /// `--ui-font desktop`: the font the desktop names (`desktop_ui_family`; the owner's Inter).
    Desktop,
    /// `--ui-font NAME`: the family NAME.
    Named(String),
}

impl UiFont {
    /// The value of `--ui-font`: `desktop` or a family name (not empty: fontconfig would give its default font for it).
    pub fn parse(value: &str) -> Result<Self, String> {
        match value.trim() {
            "" => Err("--ui-font needs a family name or desktop".into()),
            "desktop" => Ok(Self::Desktop),
            name => Ok(Self::Named(name.to_string())),
        }
    }
    /// The family to ask fontconfig for; `None`: the desktop names none (the window then draws in `FALLBACK_UI`).
    pub fn family(&self, config_home: Option<&Path>) -> Option<String> {
        match self {
            Self::Default => Some(DEFAULT_UI.to_string()),
            Self::Desktop => config_home.and_then(desktop_ui_family),
            Self::Named(name) => Some(name.clone()),
        }
    }
}

pub struct Fonts {
    engine: TextEngine,
    /// The files the engine was made with, in its loading order.
    files: Vec<PathBuf>,
    /// The engine's name of the interface font.
    ui: String,
    /// What each family a style named became: the engine's family of the file fontconfig chose for it; `None`: no file, or
    /// one the engine would draw with another face (the piece is then drawn in the interface font).
    found: HashMap<String, Option<String>>,
}

/// A face of a font file: its index in the file, its first family name (the engine's name of it) and whether it is bold
/// (weight 700 or more, the engine's rule).
struct Face { index: i32, family: String, bold: bool }

/// The faces of `path`, in the order the engine loads them.
fn faces_of(path: &Path) -> Vec<Face> {
    let mut db = cosmic_text::fontdb::Database::new();
    if db.load_font_file(path).is_err() { return Vec::new(); }
    db.faces().filter_map(|f| Some(Face { index: f.index as i32, family: f.families.first()?.0.clone(), bold: f.weight.0 >= 700 })).collect()
}

/// The face the engine draws `family` in boldness `bold` with, given its files: the first face of the family of that
/// boldness, else the family's first face (`TextEngine::file_for`).
fn engine_choice(files: &[PathBuf], family: &str, bold: bool) -> Option<(PathBuf, i32)> {
    let all: Vec<(PathBuf, Face)> = files.iter().flat_map(|p| faces_of(p).into_iter().map(move |f| (p.clone(), f))).filter(|(_, f)| f.family == family).collect();
    let pick = all.iter().find(|(_, f)| f.bold == bold).or(all.first())?;
    Some((pick.0.clone(), pick.1.index))
}

impl Fonts {
    /// The engine with the interface font `ui_family` (a family name; `None`: `FALLBACK_UI`) loaded.
    pub fn new(ui_family: Option<&str>) -> Result<Self, String> {
        let engine = TextEngine::new(&[]).map_err(|e| format!("text engine: {e}"))?;
        let mut fonts = Self { engine, files: Vec::new(), ui: String::new(), found: HashMap::new() };
        let ui = ui_family.and_then(|family| fonts.find(family)).or_else(|| fonts.find(FALLBACK_UI)).ok_or("fontconfig found no interface font")?;
        fonts.ui = ui;
        Ok(fonts)
    }
    /// The engine's name of the interface font.
    #[cfg(test)]
    pub fn ui(&self) -> &str { &self.ui }
    /// The engine's family for `family`, the first time it is asked: the file fontconfig matches for the name, and the one
    /// it matches for the name in bold when that is of the same family, are added to the engine's files — when the engine
    /// would then draw exactly those two faces.
    fn find(&mut self, family: &str) -> Option<String> {
        if let Some(known) = self.found.get(family) { return known.clone(); }
        let found = self.load(family);
        self.found.insert(family.to_string(), found.clone());
        found
    }
    fn load(&mut self, family: &str) -> Option<String> {
        let config = fc::FcConfig::current();
        let regular = fc::match_pattern(&config, family)?;
        let name = faces_of(&regular.file).into_iter().find(|f| f.index == regular.index)?.family;
        let mut files = self.files.clone();
        if !files.contains(&regular.file) { files.push(regular.file.clone()); }
        // the bold face fontconfig gives the name, when it is of this family (else the engine thickens the regular one)
        let bold = fc::match_pattern(&config, &format!("{family}:bold"))
            .filter(|b| faces_of(&b.file).iter().any(|f| f.index == b.index && f.family == name && f.bold));
        if let Some(b) = &bold && !files.contains(&b.file) { files.push(b.file.clone()); }
        let wanted_bold = bold.map_or_else(|| engine_choice(&files, &name, false), |b| Some((b.file, b.index)));
        if engine_choice(&files, &name, false) != Some((regular.file, regular.index)) || engine_choice(&files, &name, true) != wanted_bold {
            eprintln!("rustam: the font \"{family}\" ({name}) is not used: the text engine would draw it with other faces than fontconfig chose");
            return None;
        }
        if files != self.files {
            let paths: Vec<&Path> = files.iter().map(PathBuf::as_path).collect();
            self.engine = TextEngine::new(&paths).ok()?;
            self.files = files;
        }
        Some(name)
    }
    /// `style` with its family put as the engine names it.
    fn resolve(&mut self, style: &mut TextStyle) {
        let family = if style.family == UI { None } else { self.find(&style.family) };
        style.family = family.unwrap_or_else(|| self.ui.clone());
    }
    /// One line of `value` in `style` (its `dpr` set by the caller).
    pub fn shape(&mut self, value: &str, style: &TextStyle) -> Run {
        let mut style = style.clone();
        self.resolve(&mut style);
        self.engine.shape(value, &style)
    }
    /// Draw a run shaped by `shape` with its top-left at the corner of `pixmap`.
    pub fn draw(&mut self, pixmap: &mut Pixmap, run: &Run, style: &TextStyle) {
        self.engine.draw(pixmap, run, style, 0.0, 0.0, Raster::Freetype);
    }
}

/// `$XDG_CONFIG_HOME`, else `~/.config`.
pub fn config_home() -> Option<PathBuf> {
    std::env::var_os("XDG_CONFIG_HOME").filter(|v| !v.is_empty()).map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".config")))
}

/// The interface font of the desktop, as the old hub (GTK) gets it: GTK's `gtk-font-name` (the GTK 4 settings, then GTK 3),
/// else KDE's `font` of `kdeglobals` (what the desktop's settings portal gives GTK). `None`: none of them names one.
pub fn desktop_ui_family(config_home: &Path) -> Option<String> {
    let read = |name: &str| std::fs::read_to_string(config_home.join(name)).ok();
    ["gtk-4.0/settings.ini", "gtk-3.0/settings.ini"].into_iter().find_map(|name| read(name).and_then(|text| gtk_font_family(&text)))
        .or_else(|| read("kdeglobals").and_then(|text| kde_font_family(&text)))
}

/// The value of `key` in `[section]` of an ini text.
fn ini_value<'a>(text: &'a str, section: &str, key: &str) -> Option<&'a str> {
    let mut inside = false;
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') { inside = line == format!("[{section}]"); continue; }
        if !inside { continue; }
        if let Some((k, v)) = line.split_once('=') && k.trim() == key { return Some(v.trim()); }
    }
    None
}

/// The family of `gtk-font-name`, a Pango font description ("Inter, 10", "Noto Sans Bold 11", "Inter, Noto Sans 10"): the
/// first family of the list, without the style words and the size.
pub fn gtk_font_family(settings_ini: &str) -> Option<String> {
    pango_family(ini_value(settings_ini, "Settings", "gtk-font-name")?)
}

/// The family of KDE's `font` in `[General]` (a `QFont::toString`: "Inter,10,-1,5,50,0,0,0,0,0").
pub fn kde_font_family(kdeglobals: &str) -> Option<String> {
    let family = ini_value(kdeglobals, "General", "font")?.split(',').next()?.trim();
    (!family.is_empty()).then(|| family.to_string())
}

fn pango_family(description: &str) -> Option<String> {
    let description = description.trim();
    // the size is the last word when it is a number (a size alone names no family)
    let rest = match description.rsplit_once(|c: char| c.is_whitespace() || c == ',') {
        Some((rest, size)) if size.parse::<f64>().is_ok() => rest,
        _ if description.parse::<f64>().is_ok() => "",
        _ => description,
    };
    let rest = rest.trim().trim_end_matches(',').trim();
    let family = match rest.split_once(',') {
        // a list: its first family, as written
        Some((first, _)) => first.trim().to_string(),
        // one family, maybe with style words after it ("Noto Sans Bold"): the terminal's reading of a description
        None if !rest.is_empty() => crate::term::palette::parse_font(&format!("{rest} 10")).0.split(':').next().unwrap_or_default().to_string(),
        None => String::new(),
    };
    (!family.is_empty()).then_some(family)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_desktop_names_the_interface_family() {
        assert_eq!(gtk_font_family("[Settings]\ngtk-application-prefer-dark-theme=true\ngtk-font-name=Inter,  10\n").as_deref(), Some("Inter"));
        assert_eq!(gtk_font_family("[Settings]\ngtk-font-name=Noto Sans Bold 11\n").as_deref(), Some("Noto Sans"));
        assert_eq!(gtk_font_family("[Settings]\ngtk-font-name=Inter, Noto Sans 10\n").as_deref(), Some("Inter"));
        assert_eq!(gtk_font_family("[Settings]\ngtk-font-name=Cantarell\n").as_deref(), Some("Cantarell"));
        assert_eq!(gtk_font_family("[Other]\ngtk-font-name=Inter, 10\n"), None, "only the [Settings] key");
        assert_eq!(gtk_font_family("[Settings]\ngtk-font-name= 10\n"), None);
        assert_eq!(kde_font_family("[Colors:View]\nfont=Wrong,9\n[General]\nColorScheme=X\nfont=Inter,10,-1,5,50,0,0,0,0,0\nfixed=Hack,10\n").as_deref(), Some("Inter"));
        assert_eq!(kde_font_family("[General]\nfixed=Hack,10\n"), None);
    }

    #[test]
    fn gtk_first_then_kde_else_none() {
        let dir = std::env::temp_dir().join(format!("rustam-fonts-{}", std::process::id()));
        std::fs::create_dir_all(dir.join("gtk-4.0")).unwrap();
        assert_eq!(desktop_ui_family(&dir), None, "nothing names a font: the window keeps the one it had");
        std::fs::write(dir.join("kdeglobals"), "[General]\nfont=Noto Sans,10,-1,5,50,0,0,0,0,0\n").unwrap();
        assert_eq!(desktop_ui_family(&dir).as_deref(), Some("Noto Sans"));
        std::fs::write(dir.join("gtk-4.0/settings.ini"), "[Settings]\ngtk-font-name=Inter,  10\n").unwrap();
        assert_eq!(desktop_ui_family(&dir).as_deref(), Some("Inter"));
        std::fs::remove_file(dir.join("gtk-4.0/settings.ini")).unwrap();
        std::fs::remove_file(dir.join("kdeglobals")).unwrap();
        std::fs::remove_dir(dir.join("gtk-4.0")).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    fn fonts_present() -> bool {
        ["/usr/share/fonts/TTF/DejaVuSans.ttf", "/usr/share/fonts/TTF/DejaVuSansMono.ttf"].iter().all(|f| Path::new(f).is_file())
    }

    /// Separate regular and bold files (DejaVu Sans Mono, as Consolas): both are loaded and the engine draws each with its
    /// own face. A collection whose first bold face is not the one fontconfig gives for bold (Inter.ttc: Black before Bold)
    /// is refused: the interface stays in `FALLBACK_UI` rather than drawing bold text in Black.
    #[test]
    fn a_family_is_used_only_when_the_engine_draws_the_faces_fontconfig_chose() {
        if !fonts_present() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let mut fonts = Fonts::new(None).unwrap();
        assert_eq!(fonts.find("DejaVu Sans Mono").as_deref(), Some("DejaVu Sans Mono"));
        assert!(fonts.files.iter().any(|f| f.ends_with("DejaVuSansMono-Bold.ttf")), "the bold file is loaded: {:?}", fonts.files);
        let inter = Path::new("/usr/share/fonts/inter/Inter.ttc");
        if !inter.is_file() { return; }
        let black = engine_choice(&[inter.to_path_buf()], "Inter", true);
        let bold = fc::match_pattern(&fc::FcConfig::current(), "Inter:bold").map(|m| (m.file, m.index));
        eprintln!("Inter: the engine's bold face {black:?}, fontconfig's {bold:?}");
        let used = Fonts::new(Some("Inter")).unwrap();
        assert_eq!(used.ui(), if black == bold { "Inter" } else { FALLBACK_UI });
    }

    #[test]
    fn no_desktop_font_is_the_font_the_window_had() {
        if !fonts_present() { eprintln!("skipped: DejaVu fonts missing"); return; }
        assert_eq!(Fonts::new(None).unwrap().ui(), "DejaVu Sans");
    }

    fn style_of(family: &str, bold: bool) -> TextStyle {
        TextStyle { family: family.into(), size_px: 13.0, colour: [216, 216, 216, 255], tabular_figures: false, bold, dpr: 1.0, opacity: 1.0 }
    }

    /// A family fontconfig does not know is drawn in what fontconfig matches for it, never in nothing.
    #[test]
    fn an_unknown_family_still_draws() {
        if !fonts_present() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let mut fonts = Fonts::new(Some("DejaVu Sans")).unwrap();
        assert!(fonts.shape("abc", &style_of("No Such Family 123", false)).width > 0.0);
    }

    /// A sign the interface font lacks is drawn from the font fontconfig falls back to: the signs of the tab bar and the
    /// section headers have ink in any interface font (the owner's Inter has none of them).
    #[test]
    fn signs_missing_in_the_interface_font_come_from_a_fallback() {
        if !fonts_present() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let ui = if fc::match_pattern(&fc::FcConfig::current(), "Inter").is_some_and(|m| m.file.to_string_lossy().contains("nter")) { "Inter" } else { "DejaVu Sans" };
        let mut fonts = Fonts::new(Some(ui)).unwrap();
        for sign in ["❐", "☰", "⌂", "✎", "▾", "▸"] {
            let style = style_of(UI, false);
            let run = fonts.shape(sign, &style);
            let mut pixmap = Pixmap::new(run.width.ceil() as u32 + 4, run.height.ceil() as u32 + 4).unwrap();
            fonts.draw(&mut pixmap, &run, &style);
            assert!(run.width > 0.0 && pixmap.data().chunks(4).any(|p| p[3] > 0), "{sign} in {ui}");
        }
    }
}
