//! Which style the window is drawn in, and the one place that puts it in force.
//!
//! Who owns what:
//! - the colours, pictures, shapes and fonts of a style: `rustam_style` (the table of roles and the reading of a style's
//!   folder). This file never writes a colour;
//! - which style is in force: the window, here (`Owner::wanted` is the id asked for, `rustam_style::current()` the look
//!   made of it). `rustam_style::set` is called in `Ui::put_style` and nowhere else of the window. Three paths lead into
//!   it: a load of `config.toml` that names another style (`config_taken`, at the first load too), the owner's choice
//!   (`set_style`, which `config.toml` keeps as `style`), and the watch over the style's folder (`style_heard`); the start
//!   reads the key once before the first frame (`start_style`) so a chosen style is never shown after the built-in one,
//!   and it is the same load of `config.toml` the first asynchronous one repeats;
//! - the styles folder: `<settings folder>/styles/<id>/style.toml` and `pictures/`; no update of the program writes there;
//! - the problems of the last load and the list of styles: here, for the settings page to show;
//! - what the window keeps made of colours or pictures (the rings of the focus, the terminal's palette, the sessions'
//!   colours, the usage ring, the tray's picture, the caches of pictures): each holder is made again by its owner in
//!   `style_changed`; a cache with a key has the style's generation in it.
//! - a picture of a style that does not draw is not used: the built-in one stays in its place and the problem is told.
use std::path::PathBuf;
use std::sync::Arc;
use rustam_style::{Listed, Picture, Problem, Style};
use super::Ui;
use super::style_watch::{Change, StyleWatch};
use crate::app::Cx;
use crate::i18n::trf;
use crate::term::{Look, palette::parse_font};
use crate::wl::Win;

/// The id of the built-in look in `config.toml`.
pub const DEFAULT: &str = "default";

/// The id as the window keeps it: empty is the built-in look.
pub(super) fn normal(id: &str) -> String {
    let id = id.trim();
    if id == DEFAULT { String::new() } else { id.to_owned() }
}
/// An id that names a folder under `styles/` and nothing else.
fn is_folder_name(id: &str) -> bool { !id.is_empty() && id != "." && id != ".." && !id.contains('/') && !id.contains('\0') }

/// Whether `bytes` are a usable file for `picture`: the same test for the problems shown after a load and for the use.
pub fn check(picture: Picture, bytes: &[u8]) -> Result<(), String> {
    match picture {
        Picture::Spinner | Picture::StatusWorking => crate::anim::usable(bytes),
        Picture::Tray => tiny_skia::Pixmap::decode_png(bytes).map(|_| ()).map_err(|e| format!("not a PNG picture: {e}")),
        _ => match super::theme_icons::draw(bytes, 16) {
            Some(drawn) if drawn.pixels().iter().any(|p| p.alpha() > 0) => Ok(()),
            Some(_) => Err("draws nothing".into()),
            None => Err("not a PNG or SVG picture".into()),
        },
    }
}
/// The bytes of the style in force for `picture`, when it gives one that is usable; `None`: the built-in picture stays.
pub fn picture(picture: Picture) -> Option<Arc<[u8]>> {
    rustam_style::current().picture(picture).filter(|bytes| check(picture, bytes).is_ok())
}

/// A cache whose entries were made in one generation of the style (`rustam_style::generation`): the first access in
/// another generation drops them all, so a picture made of the old colours is never shown and none is kept for a style that
/// is gone. The generation is the key's part that the owner of the style bumps; no one resets the cache by hand.
pub struct Kept<K, V> { generation: u64, map: std::collections::HashMap<K, V> }
impl<K, V> Default for Kept<K, V> { fn default() -> Self { Self { generation: rustam_style::generation(), map: Default::default() } } }
impl<K, V> Kept<K, V> {
    /// The entries of the generation in force now.
    pub fn fresh(&mut self) -> &mut std::collections::HashMap<K, V> {
        let now = rustam_style::generation();
        if self.generation != now { self.map.clear(); self.generation = now; }
        &mut self.map
    }
    #[cfg(test)]
    pub fn len_now(&self) -> usize { self.map.len() }
}

#[derive(Default)]
pub struct Owner {
    /// The id the settings ask for ("" is the built-in look); it may name a folder that is not there (yet).
    wanted: String,
    /// A style was put in force at least once (a reload of a file that does not read keeps the look in force).
    applied: bool,
    /// The problems of the last load of the style in force.
    problems: Vec<Problem>,
    /// What the toast of the last load with problems said; the same problems again are not said again.
    said: Option<String>,
    /// The toast of a load that has problems waits here for the next pass that can show it.
    say: Option<String>,
    /// The styles of the folder, as of the last event.
    listed: Vec<Listed>,
    watch: Option<StyleWatch<'static, Win>>,
    /// The terminal's look as `config.toml` gives it (`font`), under the style's `[font] terminal`.
    config_look: Look,
    /// The paths the settings page asked to open, for the tests.
    #[cfg(test)]
    pub opened: Vec<PathBuf>,
}
impl Owner {
    pub fn wanted(&self) -> &str { &self.wanted }
    pub fn problems(&self) -> &[Problem] { &self.problems }
    pub fn listed(&self) -> &[Listed] { &self.listed }
    pub fn set_config_look(&mut self, look: Look) { self.config_look = look; }
    /// What the watch's inotify holds is taken in now, as the loop does when it wakes (the tests have no loop to run).
    #[cfg(test)]
    pub fn pump(&self) { if let Some(watch) = &self.watch { watch.pump(); } }
    /// "Open folder" and "More colours" of the settings page: the system opens `path` (the tests only note it).
    pub fn open_path(&mut self, path: &std::path::Path) {
        #[cfg(test)]
        self.opened.push(path.to_path_buf());
        #[cfg(not(test))]
        super::report::xdg_open(&path.to_string_lossy());
    }
}

/// The one call of `rustam_style::set` in the window's code.
fn put(style: Style) { rustam_style::set(style); }
/// The built-in look for the window's thread before anything of the window is made (`main`): a window that has not read
/// its settings yet, and the modes that never read them (`--sample`, `--attach`, `--demo`), draw in it.
pub fn standalone() { put(Style::builtin()); }
/// A window that keeps no settings of its own (`--attach`: one session's terminal in a window) takes the style
/// `config.toml` names, read once at its start: its terminal is drawn in the same colours as the main window's. It does
/// not follow a later change (it has no watch); a file that does not read is the built-in look.
pub fn standalone_named(config_dir: &std::path::Path) {
    let config = rustam_data::store::projects::load_config(&config_dir.join("config.toml"), None);
    let id = if config.load_error.is_none() { normal(&config.style) } else { String::new() };
    let dir = config_dir.join("styles").join(&id);
    put(if is_folder_name(&id) && dir.is_dir() { Style::load(&dir).0 } else { Style::builtin() });
}

/// A problem in words, in the window's language.
pub fn problem_words(problem: &Problem) -> String {
    match problem {
        Problem::Value { section, key, value, reason } => trf("[{0}] {1}: {2} {3}", &[section, key, value, reason]),
        Problem::UnknownKey { section, key } if section.is_empty() => trf("{0}: no such key", &[key]),
        Problem::UnknownKey { section, key } => trf("[{0}] {1}: no such key", &[section, key]),
        Problem::UnknownSection { section } => trf("[{0}]: no such section", &[section]),
        Problem::File { file_name, reason } => trf("{0}: {1}", &[file_name, reason]),
    }
}

impl Ui {
    fn styles_dir(&self) -> PathBuf { self.places.paths.config.join("styles") }

    /// The ONE place of the window that puts a style in force (`rustam_style::set`). `id` is the style asked for. `keep`:
    /// the look in force is kept when the style cannot be read now (a file that is half written must not turn the
    /// window to the built-in look); the problems are still updated. Returns whether a look was put in force.
    fn put_style(&mut self, id: &str, keep: bool) -> bool {
        let id = normal(id);
        let dir = self.styles_dir().join(&id);
        let (style, mut problems) = if id.is_empty() { (Style::builtin(), Vec::new()) }
            else if !is_folder_name(&id) || !dir.is_dir() {
                (Style::builtin(), vec![Problem::File { file_name: id.clone(), reason: "no such style".into() }])
            } else { Style::load(&dir) };
        if !id.is_empty() && dir.is_dir() {
            for picture in Picture::ALL {
                let Some(bytes) = style.picture(picture) else { continue };
                if let Err(reason) = check(picture, &bytes) {
                    let file_name = picture.extensions().iter().map(|e| format!("pictures/{}.{e}", picture.stem())).find(|f| dir.join(f).is_file()).unwrap_or_else(|| picture.stem().to_owned());
                    problems.push(Problem::File { file_name, reason });
                }
            }
        }
        let unreadable = problems.iter().any(|p| matches!(p, Problem::File { file_name, .. } if file_name == "style.toml"));
        // a style that has no folder is named by the id asked for, not by the built-in look that stands in for it
        let missing = !id.is_empty() && (!is_folder_name(&id) || !dir.is_dir());
        let name = if missing { id.clone() } else { style.name().to_owned() };
        self.style_owner.wanted = id.clone();
        if let Some(watch) = &self.style_owner.watch { watch.set_wanted(&id); }
        self.style_owner.problems = problems;
        self.style_said(&name);
        if keep && unreadable && self.style_owner.applied { return false; }
        self.style_owner.applied = true;
        put(style);
        true
    }
    /// The toast of a load with problems: the style's name and the first problem in words, once for the same problems.
    /// A load whose problems are all "no such key" or "no such section" (a role an update removed) says nothing: the
    /// problems stay in the list for the settings page.
    fn style_said(&mut self, name: &str) {
        let owner = &mut self.style_owner;
        let only_unknown = owner.problems.iter().all(|p| matches!(p, Problem::UnknownKey { .. } | Problem::UnknownSection { .. }));
        let Some(first) = owner.problems.first().filter(|_| !only_unknown) else { owner.said = None; return };
        let text = trf("Style {0}: {1}", &[&name, &problem_words(first)]);
        if owner.said.as_deref() != Some(&text) { owner.said = Some(text.clone()); owner.say = Some(text); }
    }
    /// The settings that name `id` took the load of `config.toml`: another style than the one in force is put in force.
    /// Called from `config_taken`; a file that does not parse names none.
    pub(super) fn style_named(&mut self, id: &str) {
        if self.style_owner.applied && normal(id) == self.style_owner.wanted { return; }
        self.put_style(id, false);
    }
    /// The owner chose the style `id` (the settings page, the script's `style`): it is put in force, `config.toml` keeps it
    /// as `style`, and the whole window is drawn again in it.
    pub(super) fn set_style(&mut self, id: &str, cx: &mut Cx) {
        let id = normal(id);
        if self.style_owner.applied && id == self.style_owner.wanted { return; }
        self.put_style(&id, false);
        if self.data.is_some() && self.registry.why_off().is_none() {
            let path = self.places.paths.config.join("config.toml");
            let shown = if id.is_empty() { DEFAULT } else { id.as_str() };
            if let Err(why) = rustam_data::store::projects::save_style(&path, shown) { self.toast_error(trf("Could not save the style: {0}", &[&why]), cx); }
        }
        // the folder may have come into being with the file just written
        if let Some(watch) = &self.style_owner.watch { watch.ensure(); }
        self.style_listed();
        self.style_changed(cx);
        self.style_say(cx);
    }
    pub(super) fn style_listed(&mut self) { self.style_owner.listed = rustam_style::list(&self.styles_dir()); }
    /// The toast of the last load with problems, once.
    pub(super) fn style_say(&mut self, cx: &mut Cx) {
        if let Some(text) = self.style_owner.say.take() { self.config_problem(text, cx); }
    }
    /// The start: the style `config.toml` names is in force before the first frame. The file is small and read once, here;
    /// a file that does not parse names none, as in `config_taken`.
    pub fn start_style(&mut self, cx: &mut Cx) {
        let path = self.places.paths.config.join("config.toml");
        let config = rustam_data::store::projects::load_config(&path, None);
        self.style_listed();
        if config.load_error.is_none() { self.style_named(&config.style); }
        else if !self.style_owner.applied { self.put_style("", false); }
        self.apply_look();
        self.style_holders();
        self.style_say(cx);
    }
    /// The family of the window's text the style in force names, for the start of the window (the engine takes its font
    /// when it is made; see `fonts::Fonts::new`).
    pub fn style_window_font(&self) -> Option<String> { rustam_style::current().font_window().map(str::to_owned) }
    /// The terminal's look: the settings' (`font` of `config.toml`) with the style's `[font] terminal` over it. Open
    /// terminals keep the look they were made with, as for a change of `font` in `config.toml`; a terminal made later takes it.
    pub(super) fn apply_look(&mut self) {
        let mut look = self.style_owner.config_look.clone();
        if let Some(spec) = rustam_style::current().font_terminal() {
            let (family, pt) = parse_font(spec);
            look.family = family;
            look.pt = pt;
        }
        self.settings.look = look;
    }
    /// The watch over the styles folder joins the loop (`attach`).
    pub(super) fn style_attach(&mut self, handle: &calloop::LoopHandle<'static, Win>) {
        match StyleWatch::new(handle, &self.places.paths.config, &self.style_owner.wanted) {
            Ok(watch) => self.style_owner.watch = Some(watch),
            Err(error) => eprintln!("rustam: style watch: {error}"),
        }
    }
    /// What the watch heard: the list of styles is read again, and the style in force is read again (it keeps its look
    /// when its file does not read now). The window is drawn again when a look was put in force.
    pub(super) fn style_heard(&mut self, cx: &mut Cx) {
        let Some(watch) = &self.style_owner.watch else { return };
        let changes = watch.take();
        if changes.is_empty() { return; }
        if changes.contains(&Change::List) {
            self.style_listed();
            // an open settings page shows the row of styles: it is drawn again with the new list
            if matches!(self.dialog, Some(super::dialog::Dialog::Settings(_))) { self.rebuild(cx); }
        }
        if changes.contains(&Change::Reload) {
            let wanted = self.style_owner.wanted.clone();
            if self.put_style(&wanted, true) { self.apply_look(); self.style_changed(cx); }
        }
        self.style_say(cx);
    }
    /// Whatever the window kept made of colours or pictures is made again by its owner, then the window is drawn again whole.
    pub(super) fn style_changed(&mut self, cx: &mut Cx) {
        self.apply_look();
        self.style_holders();
        if let Some(open) = self.pane.as_mut() { open.pane.style_changed(cx); }
        self.restyle_tray();
        // every pixel may be another colour now: the tree's diff only marks what moved
        let size = self.state.viewport;
        cx.mark(crate::app::Rect { x0: 0, y0: 0, x1: size.w, y1: size.h });
        self.rebuild(cx);
    }
    /// The holders that keep what they made of colours: the rings of the keyboard focus (strokes of roles), the usage
    /// ring (arcs and a picture), the pictures the terminal nodes left on the shelf (their cells carry the old colours).
    /// Made by the start, too: the window is built before the style is known.
    fn style_holders(&mut self) {
        self.state.tree.focus_ring = Some(super::widgets::focus_ring());
        self.state.tree.focus_ring_on_accent = Some(super::widgets::focus_ring_on_accent());
        self.usage.style_changed();
        self.shelf.style_changed();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::app::{Content, Size};
    use crate::ui::model::Model;
    use crate::ui::test_dir::TestDir;
    use crate::ui::UiStats;
    use rustam_data::load::Places;
    use rustam_data::store::projects::Config;
    use rustam_style::{Color, Role};
    use rustam_tree::Node;

    const ROSE: &str = "name = \"Rose\"\n[base]\nbackground = \"#FFF5F8\"\nsurface = \"#FBE4EC\"\naccent = \"#D6336C\"\n[terminal]\nbackground = \"#FFF5F8\"\n[shape]\nroundness = 1.6\n";
    const SQUARE: &str = r##"<svg xmlns="http://www.w3.org/2000/svg" width="16" height="16"><rect width="16" height="16" fill="#336699"/></svg>"##;

    fn rig(name: &str) -> (Ui, Cx, TestDir) {
        let dir = TestDir::new("style-owner", name);
        let mut ui = Ui::new(Model::sample(), std::sync::Arc::new(UiStats::default()), std::sync::Arc::default(), Vec::new());
        ui.set_places(std::sync::Arc::new(Places::under(dir.path())));
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        (ui, cx, dir)
    }
    fn write_style(ui: &Ui, id: &str, toml: &str) -> PathBuf {
        let dir = ui.styles_dir().join(id);
        std::fs::create_dir_all(dir.join("pictures")).unwrap();
        std::fs::write(dir.join("style.toml"), toml).unwrap();
        dir
    }
    fn rose_accent() -> Color { Color::parse("#D6336C").unwrap() }
    fn has_fill(node: &Node, color: Color) -> bool {
        node.style.fill.as_ref().is_some_and(|f| f.normal == color) || node.children.iter().any(|c| has_fill(c, color))
    }
    fn with_data(ui: &mut Ui) {
        let paths = ui.places.paths.clone();
        ui.data = Some(super::super::data::Data::for_paths(paths, false, std::sync::Arc::new(UiStats::default())));
        // a window that may write: the gate is open (its registry is never opened here)
        ui.registry = super::super::registry::Gate::granted(Box::new(|| Err("no registry in this test".into())));
    }

    #[test]
    fn the_style_a_config_names_is_in_force_after_its_load() {
        let (mut ui, _cx, _dir) = rig("config");
        write_style(&ui, "rose", ROSE);
        assert_ne!(Role::Accent.color(), rose_accent());
        ui.config_taken(&Config { style: "rose".into(), ..Config::default() });
        assert_eq!(Role::Accent.color(), rose_accent());
        assert_eq!((ui.style_owner.wanted(), ui.style_owner.problems().len()), ("rose", 0));
        // the same name again loads nothing: the generation stays
        let generation = rustam_style::generation();
        ui.config_taken(&Config { style: "rose".into(), ..Config::default() });
        assert_eq!(rustam_style::generation(), generation);
        // `default` and an empty name are the built-in look
        ui.config_taken(&Config { style: "default".into(), ..Config::default() });
        assert_eq!(Role::Accent.color(), Role::Accent.default());
        // a file that does not parse names no style: the one in force stays, as the language does
        ui.config_taken(&Config { style: "rose".into(), ..Config::default() });
        ui.config_taken(&Config { style: String::new(), load_error: Some("config.toml is not used".into()), ..Config::default() });
        assert_eq!(Role::Accent.color(), rose_accent());
    }

    #[test]
    fn a_name_without_a_folder_is_the_built_in_look_with_a_problem_and_config_is_not_rewritten() {
        let (mut ui, _cx, dir) = rig("missing");
        with_data(&mut ui);
        let config = ui.places.paths.config.join("config.toml");
        std::fs::create_dir_all(&ui.places.paths.config).unwrap();
        std::fs::write(&config, "style = \"gone\"\n").unwrap();
        ui.config_taken(&Config { style: "gone".into(), ..Config::default() });
        assert_eq!(Role::Accent.color(), Role::Accent.default());
        assert_eq!(ui.style_owner.problems(), [Problem::File { file_name: "gone".into(), reason: "no such style".into() }]);
        assert_eq!(std::fs::read_to_string(&config).unwrap(), "style = \"gone\"\n");
        assert!(ui.style_owner.say.as_deref().is_some_and(|text| text.contains("gone")), "one toast with the style and the problem");
        // a name that climbs out of the folder is no style either
        ui.config_taken(&Config { style: "../x".into(), ..Config::default() });
        assert_eq!(ui.style_owner.problems().len(), 1);
        drop(dir);
    }

    #[test]
    fn the_toast_of_a_missing_style_names_the_id_and_unknown_keys_alone_say_nothing() {
        let (mut ui, _cx, _dir) = rig("toast");
        ui.config_taken(&Config { style: "gone".into(), ..Config::default() });
        let said = ui.style_owner.say.take().expect("a missing style is told");
        assert!(said.contains("gone") && !said.contains("Default"), "{said}");
        // a role an update removed, and a section it removed: in the list for the settings page, no toast
        write_style(&ui, "old", "[colors]\nremoved_role = \"#123456\"\n[ghost]\nx = 1\n");
        ui.config_taken(&Config { style: "old".into(), ..Config::default() });
        assert_eq!(ui.style_owner.problems().len(), 2);
        assert!(ui.style_owner.say.is_none());
        // a real problem next to them is still told
        write_style(&ui, "bad", "[colors]\nhover = \"#12\"\nremoved_role = \"#123456\"\n");
        ui.config_taken(&Config { style: "bad".into(), ..Config::default() });
        assert!(ui.style_owner.say.is_some());
    }

    #[test]
    fn the_choice_is_written_to_config_and_the_built_tree_takes_the_colours() {
        let (mut ui, mut cx, _dir) = rig("choose");
        with_data(&mut ui);
        write_style(&ui, "rose", ROSE);
        let rose_ground = { let (style, _) = Style::from_text("t", ROSE); style.color(Role::Panel) };
        assert!(!has_fill(&ui.root, rose_ground), "the built tree is in the built-in look first");
        ui.set_style("rose", &mut cx);
        let config = std::fs::read_to_string(ui.places.paths.config.join("config.toml")).unwrap();
        assert!(config.contains("style = \"rose\""), "{config}");
        assert_eq!(rustam_data::store::projects::load_config(&ui.places.paths.config.join("config.toml"), None).style, "rose");
        assert!(has_fill(&ui.root, rose_ground), "the tree was built again in the new colours");
        assert_eq!(ui.state.tree.focus_ring.as_ref().map(|r| r.color), Some(Role::FocusRing.color()));
        assert_eq!(Role::FocusRing.color(), Style::from_text("t", ROSE).0.color(Role::FocusRing));
        ui.set_style("default", &mut cx);
        assert!(std::fs::read_to_string(ui.places.paths.config.join("config.toml")).unwrap().contains("style = \"default\""));
        assert!(!has_fill(&ui.root, rose_ground));
    }

    #[test]
    fn a_half_written_file_keeps_the_look_in_force_and_only_the_problems_change() {
        let (mut ui, _cx, _dir) = rig("half");
        let dir = write_style(&ui, "rose", ROSE);
        ui.style_named("rose");
        assert_eq!(Role::Accent.color(), rose_accent());
        std::fs::write(dir.join("style.toml"), "name = \"Ro").unwrap();
        assert!(!ui.put_style("rose", true), "nothing is put in force");
        assert_eq!(Role::Accent.color(), rose_accent(), "the look stays");
        assert!(ui.style_owner.problems().iter().any(|p| matches!(p, Problem::File { file_name, .. } if file_name == "style.toml")));
        // a file that is whole again is read
        std::fs::write(dir.join("style.toml"), "[base]\naccent = \"#112233\"\n").unwrap();
        assert!(ui.put_style("rose", true));
        assert_eq!(Role::Accent.color(), Color::parse("#112233").unwrap());
        assert!(ui.style_owner.problems().is_empty());
        // at the start there is no look to keep: the built-in one and the problem
        let (mut ui, _cx, _dir) = rig("half-start");
        let dir = write_style(&ui, "rose", "name = \"Ro");
        ui.style_named("rose");
        assert_eq!(Role::Accent.color(), Role::Accent.default());
        assert_eq!(ui.style_owner.problems().len(), 1);
        drop(dir);
    }

    #[test]
    fn the_event_of_the_watch_reloads_the_style_in_force_and_lists_the_styles() {
        let (mut ui, mut cx, _dir) = rig("watch");
        let dir = write_style(&ui, "rose", ROSE);
        ui.style_named("rose");
        let event_loop = calloop::EventLoop::<Win>::try_new().unwrap();
        ui.style_attach(&event_loop.handle());
        ui.style_listed();
        assert_eq!(ui.style_owner.listed().iter().map(|l| l.id.as_str()).collect::<Vec<_>>(), ["rose"]);
        // an editor writes a new file and renames it over the style's
        std::fs::write(dir.join("new.tmp"), "[base]\naccent = \"#112233\"\n").unwrap();
        std::fs::rename(dir.join("new.tmp"), dir.join("style.toml")).unwrap();
        ui.style_owner.watch.as_ref().unwrap().pump();
        ui.style_heard(&mut cx);
        assert_eq!(Role::Accent.color(), Color::parse("#112233").unwrap());
        // a new style in the folder is in the list at once; the one in force stays
        write_style(&ui, "blue", "name = \"Blue\"\n");
        ui.style_owner.watch.as_ref().unwrap().pump();
        ui.style_heard(&mut cx);
        assert_eq!(ui.style_owner.listed().len(), 2);
        assert_eq!(Role::Accent.color(), Color::parse("#112233").unwrap());
        assert_eq!(ui.style_owner.wanted(), "rose");
    }

    #[test]
    fn a_picture_of_a_style_replaces_the_built_in_one_and_a_broken_one_does_not() {
        let (mut ui, _cx, _dir) = rig("pictures");
        let dir = write_style(&ui, "pic", ROSE);
        std::fs::write(dir.join("pictures/folder.svg"), SQUARE).unwrap();
        std::fs::write(dir.join("pictures/spinner.tgs"), "not an animation").unwrap();
        std::fs::write(dir.join("pictures/tray.png"), "not a picture").unwrap();
        let mut built_in = super::super::theme_icons::Cache::default();
        let before = built_in.picture(super::super::theme_icons::FOLDER, 16, 120, [255; 3]).unwrap().data().to_vec();
        ui.style_named("pic");
        assert!(picture(Picture::Folder).is_some());
        assert!(picture(Picture::Spinner).is_none(), "an animation that does not play is not used");
        assert!(picture(Picture::Tray).is_none());
        let files: Vec<String> = ui.style_owner.problems().iter().filter_map(|p| match p { Problem::File { file_name, .. } => Some(file_name.clone()), _ => None }).collect();
        assert_eq!(files, ["pictures/tray.png", "pictures/spinner.tgs"]);
        let after = built_in.picture(super::super::theme_icons::FOLDER, 16, 120, [255; 3]).unwrap().data().to_vec();
        assert_ne!(before, after, "the cache made the folder again from the style's file");
        // the style's own folder is a solid square: every pixel is painted
        assert!(built_in.picture(super::super::theme_icons::FOLDER, 16, 120, [255; 3]).unwrap().pixels().iter().all(|p| p.alpha() == 255));
    }

    #[test]
    fn the_terminals_font_is_the_styles_over_the_config_and_the_config_is_back_without_it() {
        let (mut ui, _cx, _dir) = rig("font");
        write_style(&ui, "mono", "[font]\nterminal = \"Iosevka Term 13\"\n");
        ui.config_taken(&Config { font: "Hack 10".into(), scrollback_lines: 77, ..Config::default() });
        assert_eq!((ui.settings.look.family.as_str(), ui.settings.look.pt, ui.settings.look.scrollback), ("Hack", 10.0, 77));
        ui.config_taken(&Config { font: "Hack 10".into(), scrollback_lines: 77, style: "mono".into(), ..Config::default() });
        assert_eq!((ui.settings.look.family.as_str(), ui.settings.look.pt, ui.settings.look.scrollback), ("Iosevka Term", 13.0, 77));
        assert_eq!(ui.style_window_font(), None);
        ui.config_taken(&Config { font: "Hack 10".into(), scrollback_lines: 77, style: "default".into(), ..Config::default() });
        assert_eq!((ui.settings.look.family.as_str(), ui.settings.look.pt), ("Hack", 10.0));
    }

    #[test]
    fn the_script_step_chooses_a_style_as_the_settings_do() {
        let (mut ui, mut cx, _dir) = rig("script");
        write_style(&ui, "rose", ROSE);
        let actions = crate::ui::parse_script("style rose").unwrap();
        assert!(matches!(actions.as_slice(), [crate::ui::ScriptAction::Style(id)] if id == "rose"));
        let (marks, area) = { let before = cx.marked(); ui.set_style("rose", &mut cx); let after = cx.marked(); (after.0 - before.0, after.1 - before.1) };
        assert!(marks > 0 && area >= 1405 * 942, "the whole window is marked: {marks} {area}");
        assert_eq!(Role::Accent.color(), rose_accent());
    }
}
