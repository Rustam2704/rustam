//! The import-error window: the one-time import of the old hub's data failed, so the window shows a modal alert with the
//! error and two buttons, "Retry" and "Quit", instead of the start ending in a line on stderr that nobody sees.
//!
//! Who owns what: the failed move and its retry belong to `migrate::Gate`; the window (`Ui`) only shows its text in an
//! alert built by `Dialog::alert` and forwards the two buttons. The alert cannot be dismissed: Esc, the "Quit" button and
//! the frame's close button leave; Enter presses "Retry". The window has an empty model, no state file, no live data
//! and no tray, so it reads and writes nothing of its own.
use super::Ui;
use super::dialog::{Button, Dialog, DialogAct, Reaction};
use crate::app::Cx;
use crate::migrate::Gate;
use rustam_tree::{Fills, Key, Kind, Node};

impl Ui {
    /// Make this window the import-error window: show the alert of `gate`.
    pub fn import_gate(&mut self, gate: Gate, cx: &mut Cx) {
        self.import = Some(gate);
        self.show_import_alert(cx);
    }
    /// The alert with the gate's present text. "Retry" is the last button, so Enter presses it; Esc closes the dialog,
    /// which `import_reacted` turns into Quit. While an import runs the last button says so ("Importing…"): it is still
    /// there, so Enter does not fall onto Quit, and pressing it starts nothing.
    fn show_import_alert(&mut self, cx: &mut Cx) {
        let Some(gate) = &self.import else { return };
        let retry = if gate.running() { "Importing…" } else { "Retry" };
        let buttons = vec![
            Button { label: "Quit".into(), act: DialogAct::Close, danger: false },
            Button { label: retry.into(), act: DialogAct::ImportRetry, danger: false },
        ];
        let dialog = Dialog::alert(gate.title(), gate.body(), buttons);
        self.open_dialog(dialog, cx);
    }
    /// The tree of the import-error window: the window's background and the alert, nothing of the hub (the window has
    /// no data, and the sample rows of an empty model must not show behind the alert).
    pub(super) fn compose_import_gate(&self) -> Node {
        use super::widgets::{BG, fill};
        let mut root = Node::new(Key::from_text("root"), Kind::Row);
        root.size.w = fill(); root.size.h = fill();
        root.style.fill = Some(Fills { normal: BG, hover: None, pressed: None, disabled: None, selected: None });
        let mut tree = super::menu::wrap(root, None, &self.state.tree.scroll, self.state.viewport, self.state.scale120);
        tree.children.extend(self.dialog.as_ref().map(|d| super::dialog::branch(d, self.state.viewport, self.state.scale120)));
        tree
    }
    /// What a key or a click did to the alert of the import-error window. True when it was taken here.
    pub(super) fn import_reacted(&mut self, reaction: &Reaction, cx: &mut Cx) -> bool {
        match reaction {
            Reaction::Close => { self.import_quit(cx); true }
            Reaction::Run(DialogAct::ImportRetry, _) => { self.import_retry(cx); true }
            _ => false,
        }
    }
    /// Start the move again on a worker (the alert shows that it runs); a press while one runs does nothing. The result
    /// comes back through the window's loop to `import_wake`.
    pub(super) fn import_retry(&mut self, cx: &mut Cx) {
        let Some(gate) = &mut self.import else { return };
        if gate.running() { return; }
        gate.retry();
        self.show_import_alert(cx);
    }
    /// The loop woke the window: the worker's result, when it is there. Done: the window leaves (the outcome is in the
    /// gate's cell); failed: the alert shows the new error.
    pub(super) fn import_finished(&mut self, cx: &mut Cx) {
        let Some(gate) = &mut self.import else { return };
        match gate.finish() {
            Some(true) => cx.quit(),
            Some(false) => self.show_import_alert(cx),
            None => {}
        }
    }
    /// The loop woke the import-error window. The worker's result first; then the launches that reached it meanwhile: a
    /// `--quit` among them is served here, the other commands are not (they wait in the instance's handover for the main
    /// window, see `main.rs`).
    pub(super) fn import_wake(&mut self, cx: &mut Cx) {
        self.import_finished(cx);
        let Some(inbox) = &self.inbox else { return };
        let requests = std::mem::take(&mut *inbox.borrow_mut());
        if requests.iter().any(|(request, _)| request.commands.contains(&rustam_instance::Command::Quit)) { self.import_quit(cx); }
    }
    /// Leave without the move; the window's end is "Quit".
    pub(super) fn import_quit(&mut self, cx: &mut Cx) {
        if self.import.is_some() { cx.quit(); }
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::fs;
    use std::path::{Path, PathBuf};
    use std::rc::Rc;
    use std::sync::Arc;
    use super::*;
    use crate::app::{Content, Size};
    use crate::migrate::{Dirs, End, Outcome, run};
    use crate::ui::model::Model;
    use crate::ui::test_dir::TestDir;
    use crate::ui::{ScriptAction, UiStats, parse_script};

    /// Gives the folder its mode back whatever the test did, so the folder can be removed.
    struct Mode(PathBuf);
    impl Drop for Mode {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
        }
    }
    fn set_mode(path: &Path, mode: u32) {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(path, fs::Permissions::from_mode(mode)).unwrap();
    }

    fn dirs(root: &Path) -> Dirs {
        Dirs {
            old_config: root.join("config/claude-hub"),
            new_config: root.join("config/rustam"),
            old_cache: root.join("cache/claude-hub"),
            new_cache: root.join("cache/rustam"),
            window: root.join("state/rustam/window.json"),
            home: None,
            old_trash: root.join("data/claude-hub/trash"),
            new_trash: root.join("data/rustam/trash"),
        }
    }
    /// The old hub's one file and a `config` folder nobody may write into. `None`: this process may write there anyway
    /// (root), the failure cannot be made.
    fn failing(name: &str) -> Option<(TestDir, Dirs, Mode)> {
        let root = TestDir::new("imperr", name);
        let d = dirs(&root);
        fs::create_dir_all(&d.old_config).unwrap();
        fs::write(d.old_config.join("projects.json"), "{\"projects\":{\"/p/a\":{\"title\":\"A\"}}}").unwrap();
        // Present, so that reading the settings does not write a default one into the old hub's folder.
        fs::write(d.old_config.join("config.toml"), "").unwrap();
        let config = root.join("config");
        let restore = Mode(config.clone());
        set_mode(&config, 0o555);
        if fs::write(config.join("probe"), "").is_ok() {
            println!("skipped: this process can write into a read-only folder (root)");
            return None;
        }
        Some((root, d, restore))
    }
    type Loop = calloop::EventLoop<'static, ()>;
    /// The window over a failed import, with an event loop of its own that the gate's worker answers into.
    fn window(d: Dirs) -> (Ui, Cx, End, Loop) {
        let err = run(&d).unwrap_err();
        window_over(d, err)
    }
    fn window_over(d: Dirs, err: std::io::Error) -> (Ui, Cx, End, Loop) {
        let end: End = Rc::new(RefCell::new(None));
        let event_loop = Loop::try_new().unwrap();
        let mut ui = Ui::new(Model::default(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let mut gate = Gate::new(d, &err, end.clone());
        gate.attach(&event_loop.handle()).unwrap();
        ui.import_gate(gate, &mut cx);
        (ui, cx, end, event_loop)
    }
    /// The loop runs until the worker's result is in and the window has taken it (a bound only to find a stuck test).
    fn settle(ui: &mut Ui, cx: &mut Cx, event_loop: &mut Loop) {
        let stuck = std::time::Instant::now() + std::time::Duration::from_secs(60);
        while ui.import.as_ref().is_some_and(Gate::running) {
            assert!(std::time::Instant::now() < stuck, "the import never came back");
            event_loop.dispatch(Some(std::time::Duration::from_secs(1)), &mut ()).unwrap();
            ui.import_finished(cx);
        }
    }
    fn shown(ui: &Ui) -> (String, String) {
        let Some(Dialog::Alert { title, body, .. }) = &ui.dialog else { panic!("no alert: {:?}", ui.dialog) };
        (title.clone(), body.clone())
    }
    fn tree(root: &Path) -> Vec<PathBuf> {
        let mut out = Vec::new();
        let mut todo = vec![root.to_path_buf()];
        while let Some(d) = todo.pop() {
            for e in fs::read_dir(&d).unwrap() { let p = e.unwrap().path(); out.push(p.clone()); if p.is_dir() { todo.push(p); } }
        }
        out.sort();
        out
    }

    #[test]
    fn a_failed_import_shows_the_error_and_the_folder_and_makes_nothing() {
        let Some((root, d, _mode)) = failing("show") else { return };
        let before = tree(&root);
        let (ui, _cx, end, _loop) = window(d);
        let (title, body) = shown(&ui);
        assert_eq!(title, "Could not import the data of Demon Watcher");
        assert!(body.contains("ermission denied"), "{body}");
        assert!(body.contains(&format!("permissions of {}, then press Retry.", root.join("config").display())), "{body}");
        assert!(body.contains("Nothing was changed."), "{body}");
        assert!(matches!(&ui.dialog, Some(Dialog::Alert { buttons, focus: 1, .. }) if buttons[1].label == "Retry" && buttons[0].label == "Quit"), "Enter presses Retry");
        assert!(end.borrow().is_none());
        // `migrate::run` itself makes the empty `cache/rustam` before the step that fails (found, not changed here).
        let now: Vec<PathBuf> = tree(&root).into_iter().filter(|p| !p.starts_with(root.join("cache"))).collect();
        assert_eq!(now, before, "nothing was created in the config or the state folders");
        assert!(!root.join("config/rustam").exists() && !root.join("state").exists());
    }

    /// The start as `main` does it: the alert is opened with a `Cx` that has no font engine, the engine comes with the
    /// window's own `Cx` and the window gets its size afterwards. Labels, body and title must have their real size.
    #[test]
    fn the_alert_is_laid_out_with_real_text_sizes_and_nothing_of_the_hub_behind_it() {
        use crate::ui::dialog::{button_key, dialog_key};
        if !Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let Some((_root, d, _mode)) = failing("laid") else { return };
        let err = run(&d).unwrap_err();
        let end: End = Rc::new(RefCell::new(None));
        let mut ui = Ui::new(Model::default(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        ui.import_gate(Gate::new(d, &err, end), &mut Cx::default());
        let mut cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, std::time::Instant::now());
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let card = ui.laid.get(dialog_key()).expect("the alert").rect;
        let inside = |r: rustam_tree::RectPx| r.x >= card.x && r.y >= card.y && r.x + r.w <= card.x + card.w && r.y + r.h <= card.y + card.h;
        for (what, key, min_h) in [("title", dialog_key().child_text("title"), 16), ("body", dialog_key().child_text("body"), 3 * 13),
            ("Quit", button_key(0).child_text("label"), 10), ("Retry", button_key(1).child_text("label"), 10)] {
            let r = ui.laid.get(key).unwrap_or_else(|| panic!("no {what}")).rect;
            assert!(r.w > 0 && r.h >= min_h && inside(r), "{what}: {r:?} in {card:?}");
        }
        let (quit, retry) = (ui.laid.get(button_key(0).child_text("label")).unwrap().rect, ui.laid.get(button_key(1).child_text("label")).unwrap().rect);
        assert!(quit.w > 20 && retry.w > 20, "the labels have the width of their words: {quit:?} {retry:?}");
        for hub in ["project-top", "work-panel"] {
            assert!(ui.laid.get(Key::from_text(hub)).is_none(), "{hub} is of the hub");
        }
        assert!(ui.laid.get(Key::from_text("root")).is_some(), "the background stays");
    }
    #[test]
    fn an_import_over_an_old_folder_without_config_toml_leaves_that_folder_as_it_was() {
        let root = TestDir::new("imperr", "noconfig");
        let d = dirs(&root);
        fs::create_dir_all(&d.old_config).unwrap();
        fs::write(d.old_config.join("projects.json"), "{\"projects\":{\"/p/a\":{\"title\":\"A\"}}}").unwrap();
        let before = tree(&d.old_config);
        assert!(matches!(run(&d), Ok(Outcome::Imported { .. })));
        assert_eq!(tree(&d.old_config), before, "the old hub's folder was only read");
    }
    #[test]
    fn retry_keeps_the_alert_while_it_fails_and_leaves_when_it_works() {
        let Some((root, d, mode)) = failing("retry") else { return };
        let (mut ui, mut cx, end, mut event_loop) = window(d);
        // Still failing: the alert stays and the window does not leave.
        ui.run_script(ScriptAction::ImportRetry, &mut cx);
        settle(&mut ui, &mut cx, &mut event_loop);
        assert!(ui.dialog.is_some() && !cx.take_quit() && end.borrow().is_none());
        assert!(shown(&ui).1.contains("ermission denied"));
        // A different failure: the body shows the new error text, not the first one.
        set_mode(&root.join("config"), 0o755);
        let projects = root.join("config/claude-hub/projects.json");
        fs::remove_file(&projects).unwrap();
        fs::create_dir(&projects).unwrap();
        ui.run_script(ScriptAction::ImportRetry, &mut cx);
        settle(&mut ui, &mut cx, &mut event_loop);
        assert!(!cx.take_quit() && end.borrow().is_none());
        let body = shown(&ui).1;
        assert!(body.contains("Is a directory") && !body.contains("ermission denied"), "{body}");
        // Repaired: the move is done and the window leaves.
        fs::remove_dir(&projects).unwrap();
        fs::write(&projects, "{\"projects\":{\"/p/a\":{\"title\":\"A\"}}}").unwrap();
        ui.run_script(ScriptAction::ImportRetry, &mut cx);
        settle(&mut ui, &mut cx, &mut event_loop);
        assert!(cx.take_quit() && matches!(&*end.borrow(), Some(Outcome::Imported { .. })));
        drop(mode);
    }

    /// The move waits for another process's lock for as long as that process holds it. Run on the window's thread, the
    /// window would not draw, answer a key or leave meanwhile (and this test would never end).
    #[test]
    fn a_retry_that_waits_for_the_lock_leaves_the_window_answering() {
        let (done, finished) = std::sync::mpsc::channel();
        let test = std::thread::spawn(move || {
            let root = TestDir::new("imperr", "locked");
            let d = dirs(&root);
            fs::create_dir_all(&d.old_config).unwrap();
            fs::write(d.old_config.join("projects.json"), "{\"projects\":{\"/p/a\":{\"title\":\"A\"}}}").unwrap();
            fs::write(d.old_config.join("config.toml"), "").unwrap();
            let (mut ui, mut cx, end, mut event_loop) = window_over(d.clone(), std::io::Error::other("the first try failed"));
            // Another process is importing: it holds the lock that the move waits for.
            let other = rustam_data::import::lock(&d.new_config).unwrap();
            ui.run_script(ScriptAction::ImportRetry, &mut cx);
            assert!(ui.import.as_ref().is_some_and(Gate::running), "the move runs, on a worker");
            assert!(shown(&ui).1.contains("Importing"), "{:?}", shown(&ui));
            assert!(matches!(&ui.dialog, Some(Dialog::Alert { buttons, focus: 1, .. }) if buttons.len() == 2 && buttons[0].label == "Quit" && buttons[1].label == "Importing…"), "the buttons say it runs");
            // A second Retry (Enter is on that button) does nothing: no second move, no leaving.
            ui.run_script(ScriptAction::DialogKey(0xff0d), &mut cx);
            event_loop.dispatch(Some(std::time::Duration::ZERO), &mut ()).unwrap();
            ui.import_finished(&mut cx);
            assert!(ui.import.as_ref().is_some_and(Gate::running) && !cx.take_quit() && end.borrow().is_none());
            // Quit while it runs leaves at once.
            ui.run_script(ScriptAction::ImportQuit, &mut cx);
            assert!(cx.take_quit() && end.borrow().is_none());
            // The other process is done: the worker's result comes through the loop and the window takes it.
            drop(other);
            settle(&mut ui, &mut cx, &mut event_loop);
            assert!(cx.take_quit() && matches!(&*end.borrow(), Some(Outcome::Imported { projects: 1, .. })));
            done.send(()).unwrap();
        });
        match finished.recv_timeout(std::time::Duration::from_secs(120)) {
            Ok(()) | Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => test.join().unwrap(),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout) => panic!("the window blocked on the import"),
        }
    }

    /// Launches that reach the window while it shows the error: their commands wait in the instance's handover for the
    /// main window (see `main.rs`), and this window must not serve them against its empty model; a `--quit` is served.
    #[test]
    fn the_window_over_a_failed_import_serves_only_a_quit_of_the_launches_that_reach_it() {
        use rustam_instance::{Command, Request};
        let root = TestDir::new("imperr", "launches");
        let (mut ui, mut cx, _end, _loop) = window_over(dirs(&root), std::io::Error::other("failed"));
        let inbox: crate::ui::Inbox = Default::default();
        ui.set_inbox(inbox.clone());
        inbox.borrow_mut().push((Request { commands: vec![Command::Select("/a".into()), Command::OpenNew("/b".into())], activation_token: None }, Default::default()));
        ui.wake(&mut cx);
        assert!(!cx.take_quit() && ui.commands.is_empty(), "the commands are not served here: {:?}", ui.commands);
        inbox.borrow_mut().push((Request { commands: vec![Command::Quit], activation_token: None }, Default::default()));
        ui.wake(&mut cx);
        assert!(cx.take_quit(), "--quit leaves");
    }

    #[test]
    fn retry_after_the_permissions_are_back_imports_and_leaves() {
        let Some((root, d, _mode)) = failing("fixed") else { return };
        let (mut ui, mut cx, end, mut event_loop) = window(d);
        set_mode(&root.join("config"), 0o755);
        ui.run_script(ScriptAction::DialogKey(0xff0d), &mut cx);
        settle(&mut ui, &mut cx, &mut event_loop);
        assert!(cx.take_quit(), "Enter is Retry");
        assert!(matches!(&*end.borrow(), Some(Outcome::Imported { projects: 1, .. })), "{:?}", end.borrow());
        assert!(root.join("config/rustam").exists());
    }

    #[test]
    fn quit_esc_and_the_button_leave_without_the_move() {
        let Some((root, d, _mode)) = failing("quit") else { return };
        let (mut ui, mut cx, end, _loop) = window(d);
        ui.run_script(ScriptAction::ImportQuit, &mut cx);
        assert!(cx.take_quit());
        ui.run_script(ScriptAction::DialogKey(0xff1b), &mut cx);
        assert!(cx.take_quit() && ui.dialog.is_some(), "Esc is Quit and does not close the alert");
        ui.dialog_button(0, &mut cx);
        assert!(cx.take_quit(), "the Quit button");
        assert!(end.borrow().is_none());
        set_mode(&root.join("config"), 0o755);
        assert!(!root.join("config/rustam").exists());
    }

    #[test]
    fn the_steps_parse_and_do_nothing_in_a_window_without_the_gate() {
        let steps = parse_script("import-retry;import-quit").unwrap();
        assert!(matches!(steps.as_slice(), [ScriptAction::ImportRetry, ScriptAction::ImportQuit]));
        let mut ui = Ui::new(Model::default(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
        let mut cx = Cx::default();
        ui.run_script(ScriptAction::ImportRetry, &mut cx);
        ui.run_script(ScriptAction::ImportQuit, &mut cx);
        assert!(!cx.take_quit() && ui.dialog.is_none());
    }
}
