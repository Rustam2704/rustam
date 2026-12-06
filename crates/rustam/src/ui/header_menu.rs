//! The items of the old hub's header menu (its `MenuButton`, `window.rs:118-125`): "Generate missing summaries",
//! "Cancel summary generation", "Quit"; and the batch the first item starts (`window.rs:14-45`, `:272-303`). The first
//! two are one line here (the owner 6.12: one of them was always dimmed): it starts the batch, and cancels it while it runs.
//!
//! Who owns what:
//! - the items: shown in the account menu at the bottom left, after a separator (the owner's decision 19.11: the
//!   header has no menu button, so "Sessions" has its whole width; `account.rs`). They are made here from the window's
//!   state at every rebuild (`header_items`), so they follow the right and the batch; their acts run with the target
//!   `Target::Window` (`menu.rs`, `run_act`);
//! - the batch: `Ui.batch`, one field — the projects to do, the one waited for and whether "Cancel" was chosen. It is
//!   made by "Generate missing summaries" (none is made while one runs) and goes when the queue ends or is cancelled.
//!   The next project starts on the event of the result of the one before (`summary_done` → `batch_result`), with no
//!   timer. "Cancel" does not stop the generator that runs: as in the old hub, its result is written and the queue
//!   stops after it ("Summary generation cancelled");
//! - the generator and its "it runs" list: the overview's `Summaries` (`overview.rs`), the same one the page's button
//!   uses; a generator that still runs when the window leaves goes with the process's helpers (`stop_helpers`).
use std::path::{Path, PathBuf};
use super::Ui;
use super::menu::{Act, Item};
use crate::app::Cx;
use crate::i18n::{tr, tr_key, tr_known};

/// The old hub's texts.
pub const GENERATE: &str = tr_key("Generate missing summaries");
pub const CANCEL: &str = tr_key("Cancel summary generation");
pub const COMPLETE: &str = tr_key("Summary generation complete");
pub const CANCELLED: &str = tr_key("Summary generation cancelled");
/// Why "Generate missing summaries" is off without the right to write the registry (the batch writes every summary there).
pub const NO_SUMMARIES: &str = tr_key("Generating summaries is off: this window may not change the project list");

/// The batch: the projects in the order the store lists them, the position of the one waited for, "Cancel" chosen.
#[derive(Debug)]
pub struct Batch { paths: Vec<PathBuf>, at: usize, cancelled: bool }
#[cfg(test)]
impl Batch {
    /// A batch that waits for its first project, for the tests of who asks whether one runs.
    pub(super) fn waiting() -> Self { Self { paths: vec![PathBuf::from("/p")], at: 0, cancelled: false } }
}

impl Ui {
    /// The items as the window stands now. The line of the summaries is "Generate missing summaries" (off without the
    /// right: it says why) and, while a batch runs, "Cancel summary generation" in its place.
    pub(super) fn header_items(&self) -> Vec<Item> {
        let writable = self.registry_writable();
        let summaries = if self.batch.is_some() {
            Item { label: CANCEL, act: Some(Act::CancelSummaries), danger: false, why: None, shown: None, sub: None, tick: None }
        } else {
            Item { label: GENERATE, act: writable.then_some(Act::GenerateSummaries), danger: false, why: (!writable).then_some(NO_SUMMARIES), shown: None, sub: None, tick: None }
        };
        vec![
            summaries,
            Item { label: tr_key("Quit"), act: Some(Act::Quit), danger: false, why: None, shown: None, sub: None, tick: None },
        ]
    }
    /// "Generate missing summaries": the projects with no summary of their own, one after another. Nothing when a batch
    /// runs or without the right. True when a batch started.
    pub(super) fn generate_summaries(&mut self, cx: &mut Cx) -> bool {
        if self.batch.is_some() { return false; }
        if let Some(why) = self.why_registry_off().map(|why| tr_known(why).into_owned()) { self.toast_error(why, cx); return false; }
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
                self.toast(tr(if cancelled { CANCELLED } else { COMPLETE }), cx);
                return;
            }
            let (path, n, i) = (b.paths[b.at].clone(), b.paths.len(), b.at + 1);
            self.toast_progress(format!("{i}/{n} … {}", path.display()), cx);
            match self.start_summary(&path, super::overview::Asked::Batch) {
                // Started, or it runs already (the page's button): its result comes as an event.
                Ok(_) if self.overview.summaries.is_running(&path) => return,
                Ok(_) => {}
                Err(why) => self.toast_error(why, cx),
            }
            if let Some(b) = self.batch.as_mut() { b.at += 1; }
        }
    }
    /// The project the batch waited for was the owner's own "Regenerate" and is written by the page: the batch goes on to
    /// the next one.
    pub(super) fn batch_passes(&mut self, cx: &mut Cx) {
        if let Some(b) = self.batch.as_mut() { b.at += 1; }
        self.batch_next(cx);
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
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use super::*;
    use super::super::foreign::tests::{Rig, click, rig};
    use rustam_tree::Key;
    use super::super::account::{self, item_key};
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
        r.ui.overview.summaries.start = Box::new(move |_, _, dir, _| { s.borrow_mut().push(dir.to_path_buf()); Ok(()) });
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
    /// The items after the separator of the open account menu: the label and whether the item works. Each is laid out,
    /// a working one takes clicks, a dimmed one without a reason takes none.
    fn labels(r: &Rig) -> Vec<(&'static str, bool)> {
        assert!(r.ui.account.open, "the account menu is open");
        r.ui.header_items().iter().enumerate().map(|(k, i)| {
            let laid = r.ui.laid.get(item_key(r.ui.account_rows().len() + k)).expect("the item is laid out");
            assert_eq!(laid.behave.click, i.act.is_some() || i.why.is_some(), "{}", i.label);
            (i.label, i.act.is_some())
        }).collect()
    }

    #[test]
    fn the_account_menu_has_the_two_items_after_a_separator_and_the_first_is_generate_until_a_batch_runs() {
        let (mut r, _, _) = window("k2-menu", None);
        assert!(r.ui.laid.get(Key::from_text("header-menu")).is_none(), "no menu button in the header");
        click(&mut r, account::bar_key());
        assert_eq!(labels(&r), [(GENERATE, true), ("Quit", true)], "no dimmed Cancel beside it");
        assert_eq!(account::item_index(item_key(0), r.ui.account_rows().len() + 2), Some(0), "Settings… stays first");
        let menu = r.ui.laid.get(account::menu_key()).unwrap().rect;
        let (sep, quit) = (r.ui.laid.get(account::menu_key().child_text("separator")).unwrap().rect, r.ui.laid.get(item_key(2)).unwrap().rect);
        assert!(sep.y >= r.ui.laid.get(item_key(0)).unwrap().rect.bottom() && sep.bottom() <= r.ui.laid.get(item_key(1)).unwrap().rect.y, "the separator between");
        assert!(menu.y >= 0 && quit.bottom() <= menu.bottom() && menu.bottom() <= r.ui.state.viewport.h, "every item inside the menu and the window: {menu:?} {quit:?}");
        click(&mut r, item_key(2));
        assert!(!r.ui.account.open && r.cx.take_quit(), "Quit quits");
    }
    #[test]
    fn the_batch_goes_one_by_one_on_the_results_and_one_error_does_not_stop_it() {
        let (mut r, log, started) = window("k2-batch", Some("/b"));
        run(&mut r, "account-menu;account-item 1");
        assert!(!r.ui.account.open, "the chosen item closes the menu");
        assert_eq!(*started.borrow(), [PathBuf::from("/a")], "one at a time");
        assert_eq!(toasts(&mut r), ["1/3 … /a"]);
        run(&mut r, "account-menu");
        assert_eq!(labels(&r), [(CANCEL, true), ("Quit", true)], "a second batch is not offered: the line cancels this one");
        assert!(!r.ui.generate_summaries(&mut r.cx), "nor started");
        assert_eq!(started.borrow().len(), 1);
        run(&mut r, "usage-close");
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
    /// The owner pressed "Regenerate" for `/a`, then the batch came to `/a`: one generator, its result is written by the
    /// page's rule (the owner's text is kept), and the batch goes on with `/b`.
    #[test]
    fn a_summary_the_owner_asked_for_is_written_by_the_pages_rule_though_the_batch_waits_for_it() {
        let (mut r, log, started) = window("k2-own", None);
        assert_eq!(r.ui.start_summary(Path::new("/a"), super::super::overview::Asked::Owner), Ok(true));
        run(&mut r, "account-menu;account-item 1");
        assert_eq!(*started.borrow(), [PathBuf::from("/a")], "the batch waits for the generator that runs");
        assert!(r.ui.batch_waits_for(Path::new("/a")));
        r.ui.summary_done(Path::new("/a"), Ok("A text".into()), &mut r.cx);
        assert_eq!(*log.borrow(), ["apply /a A text"], "the page's rule, not the batch's");
        assert_eq!(*started.borrow(), [PathBuf::from("/a"), PathBuf::from("/b")], "the batch goes on");
        r.ui.summary_done(Path::new("/b"), Ok("B text".into()), &mut r.cx);
        assert_eq!(*log.borrow(), ["apply /a A text", "claude /b B text"]);
    }
    #[test]
    fn cancel_stops_the_queue_after_the_project_that_runs_and_says_cancelled() {
        let (mut r, log, started) = window("k2-cancel", None);
        run(&mut r, "account-menu;account-item 1");
        toasts(&mut r);
        run(&mut r, "account-menu;account-item 1");
        assert!(r.ui.batch.is_some(), "the running generator is not stopped");
        r.ui.summary_done(Path::new("/a"), Ok("A".into()), &mut r.cx);
        assert_eq!(*log.borrow(), ["claude /a A"], "its result is still written");
        assert_eq!(*started.borrow(), [PathBuf::from("/a")], "nothing more starts");
        assert_eq!(toasts(&mut r), [CANCELLED]);
        assert!(r.ui.batch.is_none());
        run(&mut r, "account-menu");
        assert_eq!(labels(&r), [(GENERATE, true), ("Quit", true)], "the line starts a batch again");
    }
    #[test]
    fn without_the_right_the_item_is_dimmed_with_the_reason_and_nothing_runs() {
        let (mut r, _, started) = window("k2-off", None);
        r.ui.registry = Gate::default();
        run(&mut r, "account-menu");
        let item = r.ui.header_items()[0].clone();
        assert_eq!((item.act, item.why), (None, Some(NO_SUMMARIES)));
        assert_eq!(r.ui.laid.get(item_key(1)).unwrap().behave.tooltip.as_deref(), Some(NO_SUMMARIES), "the reason is its tooltip");
        run(&mut r, "account-item 1");
        assert_eq!(toasts(&mut r), [NO_SUMMARIES]);
        assert!(r.ui.account.open, "the menu stays, as the old menu's");
        assert!(r.ui.batch.is_none() && started.borrow().is_empty());
        // An empty list ends at once, as the old hub's.
        let (mut e, _, _) = window("k2-empty", None);
        e.ui.registry = Gate::granted(Box::new(|| Ok(Box::new(Rec { log: Log::default(), missing: Vec::new(), fail: None }) as Box<dyn Sink>)));
        run(&mut e, "account-menu;account-item 1");
        assert_eq!(toasts(&mut e), [COMPLETE]);
    }
}
