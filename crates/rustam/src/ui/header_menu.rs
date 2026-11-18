//! The menu of the window's header (the old hub's `MenuButton`, `window.rs:118-125`): "Generate missing summaries",
//! "Cancel summary generation", "Quit"; and the batch the first item starts (`window.rs:14-45`, `:272-303`).
//!
//! Who owns what:
//! - the menu: the window's one menu field `Ui.menu` (`menu.rs`) with the target `Target::Window`; its items are made
//!   here from the window's state at every rebuild (`header_items`), so they follow the right and the batch;
//! - the batch: `Ui.batch`, one field — the projects to do, the one waited for and whether "Cancel" was chosen. It is
//!   made by "Generate missing summaries" (none is made while one runs) and goes when the queue ends or is cancelled.
//!   The next project starts on the event of the result of the one before (`summary_done` → `batch_result`), with no
//!   timer. "Cancel" does not stop the generator that runs: as in the old hub, its result is written and the queue
//!   stops after it ("Summary generation cancelled");
//! - the generator and its "it runs" list: the overview's `Summaries` (`overview.rs`), the same one the page's button
//!   uses; a generator that still runs when the window leaves goes with the process's helpers (`stop_helpers`).
use std::path::{Path, PathBuf};
use rustam_tree::{Color, Justify, Key, Node, Point, logical_px};
use super::Ui;
use super::menu::{self, Act, Item, Menu, Target};
use super::widgets::{fixed, icon_button};
use crate::app::Cx;

/// The old hub's texts.
pub const GENERATE: &str = "Generate missing summaries";
pub const CANCEL: &str = "Cancel summary generation";
pub const COMPLETE: &str = "Summary generation complete";
pub const CANCELLED: &str = "Summary generation cancelled";
/// Why "Generate missing summaries" is off without the right to write the registry (the batch writes every summary there).
pub const NO_SUMMARIES: &str = "Generating summaries is available after the old hub is replaced";

pub fn button_key() -> Key { Key::from_text("header-menu") }

/// The batch: the projects in the order the store lists them, the position of the one waited for, "Cancel" chosen.
#[derive(Debug)]
pub struct Batch { paths: Vec<PathBuf>, at: usize, cancelled: bool }

/// The button: the old hub's `open-menu-symbolic`, tooltip "Menu"; the size of the usage ring beside it.
pub fn button() -> Node {
    let mut n = icon_button(button_key(), "☰");
    n.size.w = fixed(BUTTON); n.size.h = fixed(BUTTON);
    n.flex.justify = Justify::Center;
    n.style.radius = BUTTON / 2.0;
    n.behave.tooltip = Some("Menu".into());
    n
}
/// The usage ring's button (`usage.rs`).
const BUTTON: f32 = 28.0;

impl Ui {
    /// The items as the window stands now. "Generate missing summaries" is off without the right (it says why) and
    /// while a batch runs (the old hub's action did nothing then); "Cancel" works only while one runs.
    pub(super) fn header_items(&self) -> Vec<Item> {
        let writable = self.registry_writable();
        let running = self.batch.is_some();
        vec![
            Item { label: GENERATE, act: (writable && !running).then_some(Act::GenerateSummaries), danger: false, why: (!writable).then_some(NO_SUMMARIES), shown: None },
            Item { label: CANCEL, act: running.then_some(Act::CancelSummaries), danger: false, why: None, shown: None },
            Item { label: "Quit", act: Some(Act::Quit), danger: false, why: None, shown: None },
        ]
    }
    /// A click on the menu button: the menu opens under it, its right edge at the button's (a menu already open goes).
    /// True when it opened.
    pub(super) fn open_header_menu(&mut self) -> bool {
        let Some(b) = self.laid.get(button_key()).map(|i| i.rect) else { return false };
        let width = logical_px(menu::WIDTH, self.state.scale120);
        let at = Point { x: (b.x + b.w - width).max(0), y: b.y + b.h };
        self.state.tree.set_overlay_dim(menu::menu_key(), Color { r: 0, g: 0, b: 0, a: 0 });
        self.menu = Some(Menu { anchor: at, target: Target::Window, items: self.header_items(), actions: false, sends: false });
        true
    }
    /// "Generate missing summaries": the projects with no summary of their own, one after another. Nothing when a batch
    /// runs or without the right. True when a batch started.
    pub(super) fn generate_summaries(&mut self, cx: &mut Cx) -> bool {
        if self.batch.is_some() { return false; }
        if let Some(why) = self.registry.why_off().map(str::to_owned) { self.toast_error(why, cx); return false; }
        let paths = match self.registry.sink().and_then(|sink| sink.missing_summaries().map_err(|e| e.to_string())) {
            Ok(paths) => paths,
            Err(why) => { self.toast_error(why, cx); return false; }
        };
        self.batch = Some(Batch { paths, at: 0, cancelled: false });
        self.batch_next(cx);
        self.rebuild(cx);
        true
    }
    /// "Cancel summary generation": the queue stops after the project that runs now.
    pub(super) fn cancel_summaries(&mut self) {
        if let Some(batch) = self.batch.as_mut() { batch.cancelled = true; }
    }
    /// The project the batch waits for is `dir` (after "Cancel" too: its result is still the batch's).
    pub(super) fn batch_waits_for(&self, dir: &Path) -> bool {
        self.batch.as_ref().and_then(|b| b.paths.get(b.at)).is_some_and(|p| p == dir)
    }
    /// The step of the old hub's `generate_next_summary`: the end ("complete" / "cancelled"), or "{i}/{n} … {path}" and
    /// the generator of that project. A project whose generator does not start is told and passed.
    fn batch_next(&mut self, cx: &mut Cx) {
        loop {
            let Some(b) = self.batch.as_ref() else { return };
            if b.cancelled || b.at >= b.paths.len() {
                let cancelled = b.cancelled;
                self.batch = None;
                self.toast(if cancelled { CANCELLED } else { COMPLETE }, cx);
                return;
            }
            let (path, n, i) = (b.paths[b.at].clone(), b.paths.len(), b.at + 1);
            self.toast(format!("{i}/{n} … {}", path.display()), cx);
            match self.start_summary(&path) {
                // Started, or it runs already (the page's button): its result comes as an event.
                Ok(_) if self.overview.summaries.is_running(&path) => return,
                Ok(_) => {}
                Err(why) => self.toast_error(why, cx),
            }
            if let Some(b) = self.batch.as_mut() { b.at += 1; }
        }
    }
    /// The result of the project the batch waited for: written as the old hub's batch writes it (`set_claude_summary`),
    /// an error is told; then the next project.
    pub(super) fn batch_result(&mut self, dir: &Path, result: Result<String, String>, cx: &mut Cx) {
        let written = result.and_then(|text| self.registry.sink().and_then(|sink| sink.set_claude_summary(dir, text).map_err(|e| e.to_string())));
        if let Err(why) = written { self.toast_error(why, cx); }
        if let Some(b) = self.batch.as_mut() { b.at += 1; }
        self.batch_next(cx);
        self.rebuild(cx);
    }
    /// The script's `header-menu`: the click on the button.
    pub(super) fn script_header_menu(&mut self, cx: &mut Cx) -> (usize, u64) {
        if self.open_header_menu() { self.rebuild(cx) } else { (0, 0) }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use super::*;
    use super::super::foreign::tests::{Rig, click, rig};
    use super::super::menu::item_key;
    use super::super::registry::{Gate, Sink};
    use super::super::parse_script;

    type Log = Rc<RefCell<Vec<String>>>;
    /// The registry replaced: the projects with no summary are `missing`; the writes are recorded; `fail` refuses one.
    struct Rec { log: Log, missing: Vec<PathBuf>, fail: Option<PathBuf> }
    impl Sink for Rec {
        fn set_pinned(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_archived(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
        fn set_title(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn set_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
        fn move_pinned(&mut self, _: &Path, _: usize) -> io::Result<()> { Ok(()) }
        fn set_session_name(&mut self, _: &str, _: String) -> io::Result<()> { Ok(()) }
        fn delete_session(&mut self, _: &str, _: bool, _: &[rustam_data::store::BgSession]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn project_delete_blocker(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> Option<String> { None }
        fn delete_project(&mut self, _: &Path, _: &[rustam_data::store::BgSession]) -> io::Result<usize> { Ok(0) }
        fn move_session(&mut self, _: &str, _: &Path, _: &[String]) -> io::Result<PathBuf> { Ok(PathBuf::new()) }
        fn apply_generated_summary(&mut self, p: &Path, _: &str, g: &str) -> io::Result<bool> { self.log.borrow_mut().push(format!("apply {} {g}", p.display())); Ok(false) }
        fn set_claude_summary(&mut self, p: &Path, v: String) -> io::Result<()> {
            if self.fail.as_deref() == Some(p) { return Err(io::Error::other("disk full")); }
            self.log.borrow_mut().push(format!("claude {} {v}", p.display()));
            Ok(())
        }
        fn missing_summaries(&mut self) -> io::Result<Vec<PathBuf>> { Ok(self.missing.clone()) }
        fn registration_blocker(&mut self, _: &Path) -> Option<String> { None }
        fn register_project(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
        fn set_icon(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
        fn touch_opened(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
    }
    /// The window with the right to write, three projects without a summary (`/a`, `/b`, `/c`) and the generator
    /// replaced by a record of the folders it was started for (no `claude` runs).
    fn window(name: &str, fail: Option<&str>) -> (Rig, Log, Rc<RefCell<Vec<PathBuf>>>) {
        let mut r = rig(name);
        let log = Log::default();
        let missing: Vec<PathBuf> = ["/a", "/b", "/c"].into_iter().map(PathBuf::from).collect();
        let (sink_log, fail) = (log.clone(), fail.map(PathBuf::from));
        r.ui.registry = Gate::granted(Box::new(move || Ok(Box::new(Rec { log: sink_log.clone(), missing: missing.clone(), fail: fail.clone() }) as Box<dyn Sink>)));
        let started = Rc::new(RefCell::new(Vec::new()));
        let s = started.clone();
        r.ui.overview.summaries.start = Box::new(move |_, dir, _| { s.borrow_mut().push(dir.to_path_buf()); Ok(()) });
        r.ui.rebuild(&mut r.cx);
        (r, log, started)
    }
    fn run(r: &mut Rig, line: &str) { for a in parse_script(line).unwrap() { r.ui.run_script(a, &mut r.cx); } }
    /// Every toast shown since the last call, in order.
    fn toasts(r: &mut Rig) -> Vec<String> {
        let mut out = Vec::new();
        loop {
            if let Some((t, _)) = r.ui.toasts.current() { out.push(t.to_owned()); }
            if r.ui.toasts.waiting() == 0 { break; }
            r.ui.toasts.dismiss(std::time::Instant::now());
        }
        r.ui.toasts.dismiss(std::time::Instant::now());
        out
    }
    fn labels(r: &Rig) -> Vec<(&'static str, bool)> { r.ui.menu.as_ref().unwrap().items.iter().map(|i| (i.label, i.act.is_some())).collect() }

    #[test]
    fn the_button_opens_the_three_items_and_cancel_works_only_during_a_batch() {
        let (mut r, _, _) = window("k2-menu", None);
        assert!(r.ui.laid.get(button_key()).is_some(), "the button is in the header");
        click(&mut r, button_key());
        assert_eq!(labels(&r), [(GENERATE, true), (CANCEL, false), ("Quit", true)]);
        let (menu, b) = (r.ui.laid.get(menu::menu_key()).unwrap().rect, r.ui.laid.get(button_key()).unwrap().rect);
        assert!(menu.y >= b.y + b.h - 1 && (menu.x + menu.w - (b.x + b.w)).abs() <= 1, "under the button, right edges together: {menu:?} {b:?}");
        click(&mut r, item_key(2));
        assert!(r.cx.take_quit(), "Quit quits");
    }
    #[test]
    fn the_batch_goes_one_by_one_on_the_results_and_one_error_does_not_stop_it() {
        let (mut r, log, started) = window("k2-batch", Some("/b"));
        run(&mut r, "header-menu;menu-item 0");
        assert_eq!(*started.borrow(), [PathBuf::from("/a")], "one at a time");
        assert_eq!(toasts(&mut r), ["1/3 … /a"]);
        run(&mut r, "header-menu");
        assert_eq!(labels(&r), [(GENERATE, false), (CANCEL, true), ("Quit", true)], "a second batch is not offered");
        run(&mut r, "menu-item 0");
        assert!(!r.ui.generate_summaries(&mut r.cx), "nor started");
        assert_eq!(started.borrow().len(), 1);
        run(&mut r, "menu-close");
        r.ui.summary_done(Path::new("/a"), Ok("A text".into()), &mut r.cx);
        assert_eq!(*started.borrow(), [PathBuf::from("/a"), PathBuf::from("/b")], "the next on the result");
        r.ui.summary_done(Path::new("/b"), Ok("B text".into()), &mut r.cx);
        r.ui.summary_done(Path::new("/c"), Err("claude: timed out".into()), &mut r.cx);
        assert_eq!(*log.borrow(), ["claude /a A text"], "written by the batch's rule; /b refused, /c failed");
        assert_eq!(toasts(&mut r), ["2/3 … /b", "disk full", "3/3 … /c", "claude: timed out", COMPLETE]);
        assert!(r.ui.batch.is_none());
        // A result that comes after the batch is the page's again.
        assert!(!r.ui.batch_waits_for(Path::new("/c")));
    }
    #[test]
    fn cancel_stops_the_queue_after_the_project_that_runs_and_says_cancelled() {
        let (mut r, log, started) = window("k2-cancel", None);
        run(&mut r, "header-menu;menu-item 0");
        toasts(&mut r);
        run(&mut r, "header-menu;menu-item 1");
        assert!(r.ui.batch.is_some(), "the running generator is not stopped");
        r.ui.summary_done(Path::new("/a"), Ok("A".into()), &mut r.cx);
        assert_eq!(*log.borrow(), ["claude /a A"], "its result is still written");
        assert_eq!(*started.borrow(), [PathBuf::from("/a")], "nothing more starts");
        assert_eq!(toasts(&mut r), [CANCELLED]);
        assert!(r.ui.batch.is_none());
        run(&mut r, "header-menu");
        assert_eq!(labels(&r), [(GENERATE, true), (CANCEL, false), ("Quit", true)]);
    }
    #[test]
    fn without_the_right_the_item_is_dimmed_with_the_reason_and_nothing_runs() {
        let (mut r, _, started) = window("k2-off", None);
        r.ui.registry = Gate::default();
        run(&mut r, "header-menu");
        let item = r.ui.menu.as_ref().unwrap().items[0].clone();
        assert_eq!((item.act, item.why), (None, Some(NO_SUMMARIES)));
        run(&mut r, "menu-item 0");
        assert_eq!(toasts(&mut r), [NO_SUMMARIES]);
        assert!(r.ui.batch.is_none() && started.borrow().is_empty());
        // An empty list ends at once, as the old hub's.
        let (mut e, _, _) = window("k2-empty", None);
        e.ui.registry = Gate::granted(Box::new(|| Ok(Box::new(Rec { log: Log::default(), missing: Vec::new(), fail: None }) as Box<dyn Sink>)));
        run(&mut e, "header-menu;menu-item 0");
        assert_eq!(toasts(&mut e), [COMPLETE]);
    }
}
