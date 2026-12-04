use std::cell::RefCell;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use rustam_client::sessions::SessionEvent;
use rustam_data::store::BgSession;
use rustam_data::write::{self, Registry};
use rustam_proto::frame::Message;
use rustam_proto::{Agents, Alive, Process, ProgramState};
use super::super::bar;
use super::super::dialog::Dialog;
use super::super::foreign::tests::{Rig, rig};
use super::super::menu::{Act, Target};
use super::super::model::{ProjectRow, SessionRow, Status};
use super::super::registry::{Gate, Sink};
use super::super::{ScriptAction, parse_script};
use super::*;

type Calls = Rc<RefCell<Vec<String>>>;
/// The registry as a record of the calls made to it; `blocker`: what it says of a project.
struct Rec { calls: Calls, blocker: Option<String> }
impl Sink for Rec {
    fn set_pinned(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
    fn set_archived(&mut self, _: &Path, _: bool) -> io::Result<()> { Ok(()) }
    fn set_title(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
    fn set_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
    fn move_pinned(&mut self, _: &Path, _: usize) -> io::Result<()> { Ok(()) }
    fn set_session_name(&mut self, _: &str, _: String) -> io::Result<()> { Ok(()) }
    fn delete_session(&mut self, id: &str, closed: bool, bg: &[BgSession]) -> io::Result<PathBuf> {
        self.calls.borrow_mut().push(format!("delete {id} {closed}{}", bg.iter().map(|b| format!(" bg:{}", b.id)).collect::<String>()));
        Ok(PathBuf::from(format!("/trash/{id}")))
    }
    fn project_delete_blocker(&mut self, p: &Path, _: &[BgSession]) -> Option<String> { self.calls.borrow_mut().push(format!("blocker {}", p.display())); self.blocker.clone() }
    fn delete_project(&mut self, p: &Path, _: &[BgSession]) -> io::Result<usize> { self.calls.borrow_mut().push(format!("delete-project {}", p.display())); Ok(1) }
    fn move_session(&mut self, _: &str, p: &Path, _: &[String]) -> io::Result<PathBuf> { Ok(p.to_path_buf()) }
    fn apply_generated_summary(&mut self, _: &Path, _: &str, _: &str) -> io::Result<bool> { Ok(false) }
    fn set_claude_summary(&mut self, _: &Path, _: String) -> io::Result<()> { Ok(()) }
    fn missing_summaries(&mut self) -> io::Result<Vec<PathBuf>> { Ok(Vec::new()) }
    fn registration_blocker(&mut self, _: &Path) -> Option<String> { None }
    fn register_project(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
    fn set_icon(&mut self, _: &Path, _: Option<String>) -> io::Result<()> { Ok(()) }
    fn touch_opened(&mut self, _: &Path) -> io::Result<()> { Ok(()) }
}
type Sent = Rc<RefCell<Vec<(String, Message)>>>;
/// The window of `foreign.rs` (open session 1 "s1" running conversation c1, saved conversation 3 = c3), its registry
/// recorded with the right to delete, its messages to sessions recorded.
fn granted(name: &str, blocker: Option<&str>) -> (Rig, Calls, Sent) {
    let mut r = rig(name);
    let calls: Calls = Rc::default();
    let (log, blocker) = (calls.clone(), blocker.map(str::to_owned));
    r.ui.registry = Gate::granted(Box::new(move || Ok(Box::new(Rec { calls: log.clone(), blocker: blocker.clone() }) as Box<dyn Sink>))).with_delete();
    let sent: Sent = Rc::default();
    let out = sent.clone();
    r.ui.link.hooks.send = Some(Box::new(move |id, m| { out.borrow_mut().push((id.to_owned(), m)); Ok(()) }));
    (r, calls, sent)
}
fn toast(r: &Rig) -> Option<String> { r.ui.toasts.current().map(|(t, _)| t.to_owned()) }
/// The messages shown so far go (the next one is then the current one).
fn clear(r: &mut Rig) { while r.ui.toasts.is_shown() { r.ui.toasts.dismiss(std::time::Instant::now()); } }
fn alert(r: &Rig) -> (String, String) { match r.ui.dialog.as_ref() { Some(Dialog::Alert { title, body, .. }) => (title.clone(), body.clone()), other => panic!("no question: {other:?}") } }
fn messages(sent: &Sent) -> Vec<String> { sent.borrow().iter().map(|(id, m)| format!("{id} {}", match m { Message::WhoIsAlive => "who".into(), Message::End(e) => format!("end {:?}", e.mode), Message::Remove => "remove".into(), other => format!("{other:?}") })).collect() }
fn alive(n: u32) -> Alive { Alive { time: "12:00".into(), processes: (0..n).map(|i| Process { pid: 10 + i, comm: "p".into(), detached: false, ..Default::default() }).collect(), agents: Agents::default() } }
fn job(id: &str, conversation: &str, cwd: &Path) -> BgSession {
    BgSession { id: id.into(), state: String::new(), status: String::new(), cwd: cwd.to_path_buf(), name: None, session_id: Some(conversation.into()), waiting_for: None, pid: Some(std::process::id()), started_at: chrono::Utc::now() }
}
fn run(r: &mut Rig, line: &str) { for a in parse_script(line).unwrap() { r.ui.run_script(a, &mut r.cx); } }

#[test]
fn deleting_an_open_session_closes_it_and_trashes_its_conversation_only_at_its_end() {
    let (mut r, calls, sent) = granted("m5-open", None);
    r.ui.run_act(Act::Delete, Target::Session(1), &mut r.cx);
    let (title, body) = alert(&r);
    assert_eq!(title, "Delete session \u{201c}s1\u{201d}?");
    assert!(body.starts_with("It is closed (the running claude stops), moved to ") && body.ends_with(" and disappears from /resume."), "{body}");
    assert!(r.ui.dialog_button(1, &mut r.cx));
    // The path of "Close": the question who is alive, no second question; nothing is deleted yet.
    assert_eq!(messages(&sent), ["s1 who"]);
    assert!(calls.borrow().is_empty());
    assert_eq!(r.ui.deleting.waits_for("s1"), Some("c1"));
    r.ui.session_event(SessionEvent::Alive("s1".into(), alive(1)), &mut r.cx);
    assert_eq!(messages(&sent), ["s1 who", "s1 end Close"]);
    // The end of another session is not this one's.
    r.ui.session_event(SessionEvent::Removed("other".into(), None), &mut r.cx);
    assert!(calls.borrow().is_empty() && r.ui.deleting.waits_for("s1").is_some());
    r.ui.session_event(SessionEvent::Removed("s1".into(), None), &mut r.cx);
    assert_eq!(*calls.borrow(), ["delete c1 true"]);
    assert_eq!(toast(&r).as_deref(), Some("Moved to /trash/c1"));
    assert_eq!(r.ui.deleting.waits_for("s1"), None);
    // A second end changes nothing.
    r.ui.session_event(SessionEvent::Removed("s1".into(), None), &mut r.cx);
    assert_eq!(calls.borrow().len(), 1);
}
#[test]
fn a_refused_close_deletes_nothing_and_nothing_waits() {
    // The choice's "Cancel".
    let (mut r, calls, sent) = granted("m5-cancel", None);
    r.ui.run_act(Act::Delete, Target::Session(1), &mut r.cx);
    r.ui.dialog_button(1, &mut r.cx);
    r.ui.session_event(SessionEvent::Alive("s1".into(), alive(2)), &mut r.cx);
    assert_eq!(messages(&sent), ["s1 who"], "other processes: the choice is shown, nothing is sent");
    assert!(r.ui.bar_do_on("s1", bar::Act::Cancel, &mut r.cx));
    assert_eq!(r.ui.deleting.waits_for("s1"), None);
    r.ui.session_event(SessionEvent::Removed("s1".into(), None), &mut r.cx);
    assert!(calls.borrow().is_empty(), "a later end of the session deletes nothing");
    // A close that cannot be asked: the message of the original, nothing waits.
    let (mut r, calls, _) = granted("m5-not-now", None);
    r.ui.link.hooks.send = Some(Box::new(|_, _| Err("gone".into())));
    r.ui.run_act(Act::Delete, Target::Session(1), &mut r.cx);
    r.ui.dialog_button(1, &mut r.cx);
    assert_eq!(toast(&r).as_deref(), Some(NOT_NOW));
    assert_eq!(r.ui.toasts.waiting(), 0, "deletion has one clear failure toast");
    assert_eq!(r.ui.deleting.waits_for("s1"), None);
    assert!(calls.borrow().is_empty());
}
#[test]
fn a_failed_close_after_the_alive_answer_has_one_deletion_toast() {
    let (mut r, calls, _) = granted("m5-end-fails", None);
    r.ui.link.hooks.send = Some(Box::new(|_, message| if matches!(message, Message::WhoIsAlive) { Ok(()) } else { Err("gone".into()) }));
    r.ui.run_act(Act::Delete, Target::Session(1), &mut r.cx);
    r.ui.dialog_button(1, &mut r.cx);
    assert_eq!(r.ui.deleting.waits_for("s1"), Some("c1"));
    r.ui.session_event(SessionEvent::Alive("s1".into(), alive(1)), &mut r.cx);
    assert_eq!(toast(&r).as_deref(), Some(NOT_NOW));
    assert_eq!(r.ui.toasts.waiting(), 0);
    assert_eq!(r.ui.deleting.waits_for("s1"), None);
    assert!(calls.borrow().is_empty());
}
#[test]
fn a_conversation_a_background_agent_holds_is_refused_and_the_list_goes_to_the_registry() {
    let (mut r, calls, sent) = granted("m5-bg", None);
    let dir = r.dir.clone();
    r.ui.deleting.bg = vec![job("job-1", "c1", &dir)];
    r.ui.run_act(Act::Delete, Target::Session(1), &mut r.cx);
    assert!(alert(&r).1.starts_with("It is closed"));
    r.ui.dialog_button(1, &mut r.cx);
    assert_eq!(toast(&r).as_deref(), Some(BACKGROUND));
    assert!(sent.borrow().is_empty() && calls.borrow().is_empty() && r.ui.deleting.waits_for("s1").is_none(), "not even closed");
    clear(&mut r);
    // The saved conversation 3: its question, and the window's list of jobs goes with the call.
    r.ui.run_act(Act::Delete, Target::Session(3), &mut r.cx);
    assert_eq!(alert(&r).0, "Delete session \u{201c}s3\u{201d}?");
    assert!(alert(&r).1.starts_with("It is moved to "));
    r.ui.dialog_button(1, &mut r.cx);
    assert_eq!(*calls.borrow(), ["delete c3 false bg:job-1"]);
    assert_eq!(toast(&r).as_deref(), Some("Moved to /trash/c3"));
}
#[test]
fn a_session_whose_program_ended_goes_at_once_with_its_tab() {
    let (mut r, calls, sent) = granted("m5-ended", None);
    r.ui.model.sessions[0].own.as_mut().unwrap().state = Some(ProgramState::Exited { code: Some(0), signal: None });
    r.ui.run_act(Act::Delete, Target::Session(1), &mut r.cx);
    assert!(alert(&r).1.starts_with("It is moved to "), "not live: the text of a closed one");
    r.ui.dialog_button(1, &mut r.cx);
    assert_eq!(*calls.borrow(), ["delete c1 true"]);
    assert_eq!(messages(&sent), ["s1 remove"], "the session that keeps the last screen is told to go");
}
#[test]
fn without_the_right_the_items_and_the_button_say_why_and_the_registry_is_not_called() {
    let mut r = rig("m5-off");
    r.ui.registry = Gate::off("sample data");
    run(&mut r, "menu project 0");
    let item = r.ui.menu.as_ref().unwrap().items[8].clone();
    assert!(item.label == "Delete…" && item.act.is_none() && item.why.is_some());
    run(&mut r, "menu-close;menu session 0");
    let item = r.ui.menu.as_ref().unwrap().items[5].clone();
    assert!(item.label == "Delete…" && item.act.is_none() && item.why.is_some(), "the open session's");
    run(&mut r, "menu-close");
    r.ui.state.selected_session = None;
    r.ui.rebuild(&mut r.cx);
    let button = r.ui.laid.get(crate::ui::overview::delete_key()).unwrap();
    assert!(!button.behave.disabled && button.behave.tooltip.as_deref() == Some("sample data"));
    run(&mut r, "overview-delete");
    assert!(r.ui.dialog.is_none() && toast(&r).as_deref() == Some("sample data"));
    // The script may open the questions to be seen; their answers are refused with the reason.
    clear(&mut r);
    run(&mut r, "delete-open project");
    assert_eq!(alert(&r).0, "Delete project p?");
    r.ui.dialog_button(1, &mut r.cx);
    assert!(r.ui.dialog.is_none());
    assert_eq!(r.ui.toasts.current(), Some(("sample data", true)));
    run(&mut r, "delete-open session 0");
    assert_eq!(alert(&r).0, "Delete session \u{201c}s1\u{201d}?");
    r.ui.dialog_button(1, &mut r.cx);
    assert!(r.ui.deleting.waits_for("s1").is_none());
}
#[test]
fn deleting_a_project_asks_with_the_originals_words_and_shows_the_home_project_after() {
    // Open tabs first: the original's message, no question.
    let (mut r, calls, _) = granted("m5-project", None);
    r.ui.run_act(Act::Delete, Target::Project(0), &mut r.cx);
    assert!(r.ui.dialog.is_none());
    assert_eq!(toast(&r).as_deref(), Some(CLOSE_FIRST));
    clear(&mut r);
    // No tabs; a home project beside it.
    let home = PathBuf::from(std::env::var_os("HOME").unwrap());
    let mut model = r.ui.model.clone();
    model.sessions.retain(|s| s.terminal.is_none() && s.foreign_pid.is_none());
    model.projects.push(ProjectRow { id: 1, name: "home".into(), path: "~".into(), dir: home, subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None });
    r.ui.apply_model(model, &mut r.cx);
    r.ui.state.selected_project = 0;
    r.ui.state.selected_session = None;
    r.ui.rebuild(&mut r.cx);
    run(&mut r, "overview-delete");
    let (title, body) = alert(&r);
    assert_eq!(title, "Delete project p?");
    assert_eq!(body, format!("The folder {} is moved to the Trash and its Claude session history to {}.", r.dir.display(), rustam_data::store::sessions_fs::trash_root(r.ui.places()).display()));
    let Some(Dialog::Alert { buttons, focus, .. }) = r.ui.dialog.clone() else { unreachable!() };
    assert!(buttons[1].danger && buttons[1].label == "Delete" && focus == 0, "Cancel is the default");
    r.ui.dialog_button(1, &mut r.cx);
    assert_eq!(*calls.borrow(), [format!("blocker {}", r.dir.display()), format!("delete-project {}", r.dir.display())]);
    assert_eq!(toast(&r).as_deref(), Some("Project deleted (1 session moved to the hub trash)"));
    assert_eq!(r.ui.state.selected_project, 1, "the home folder's project is shown");
}
#[test]
fn a_blocked_project_says_why_and_has_no_question() {
    let (mut r, calls, _) = granted("m5-blocked", Some("Temporary folders are not deleted as projects"));
    r.ui.model.sessions.retain(|s| s.terminal.is_none());
    r.ui.run_act(Act::Delete, Target::Project(0), &mut r.cx);
    assert!(r.ui.dialog.is_none());
    assert_eq!(toast(&r).as_deref(), Some("Temporary folders are not deleted as projects"));
    assert!(!calls.borrow().iter().any(|c| c.starts_with("delete-project")));
}
#[test]
fn stop_background_job_runs_claude_stop_with_the_job_and_says_a_failure() {
    let (mut r, _, _) = granted("m5-stop", None);
    let ran: Rc<RefCell<Vec<Vec<String>>>> = Rc::default();
    let log = ran.clone();
    r.ui.deleting.stops.run = Box::new(move |command| {
        log.borrow_mut().push(std::iter::once(command.get_program()).chain(command.get_args()).map(|a| a.to_string_lossy().into_owned()).collect());
        Box::new(|| Err("no such job".into()))
    });
    run(&mut r, "menu background 0");
    assert_eq!(r.ui.menu.as_ref().unwrap().items[1].act, Some(Act::StopJob));
    run(&mut r, "menu-item 1");
    assert_eq!(*ran.borrow(), [vec!["claude".to_string(), "stop".into(), "bg-9".into()]]);
    assert_eq!(toast(&r).as_deref(), Some("Could not stop bg-9: no such job"));
    assert_eq!(r.ui.model.background.len(), 1);
    r.ui.deleting.stops.run = Box::new(|_| Box::new(|| Ok(())));
    r.ui.run_act(Act::StopJob, Target::Background(9), &mut r.cx);
    assert!(r.ui.model.background.is_empty(), "a stopped job leaves the list at once");
    assert!(parse_script("delete-open table").is_err() && parse_script("delete-open session x").is_err());
    assert!(matches!(parse_script("overview-delete").unwrap().as_slice(), [ScriptAction::Delete(Step::Overview)]));
    assert!(matches!(parse_script("delete-open session 2").unwrap().as_slice(), [ScriptAction::Delete(Step::OpenSession(2))]));
}

// ---- the old hub's store through the real registry, on copies of every folder ----
const COPY: &str = "RUSTAM_TEST_DELETE_COPY";
/// Runs the test `name` again in a child process whose home, settings, cache, data, Trash and Claude folders are copies
/// under one folder. The folder is beside the test binary, not under the temporary folder: the store refuses to delete a
/// project in a temporary folder.
fn in_copy(name: &str) {
    let exe = std::env::current_exe().unwrap();
    // Cleared first (a process number comes again where every run starts from the same few: a container) and removed with
    // the test, so no run sees the Trash an earlier one filled.
    let root = super::super::test_dir::TestDir::new_in(exe.parent().unwrap(), "m5", name);
    let home = root.join("home");
    for dir in ["cfg/rustam", "cache", "data", "claude/projects", "work"] { fs::create_dir_all(home.join(dir)).unwrap(); }
    fs::write(home.join("cfg/rustam/config.toml"), "roots = []\n").unwrap();
    let out = Command::new(exe)
        .args([format!("ui::delete::tests::{name}").as_str(), "--exact", "--ignored", "--nocapture", "--test-threads=1"])
        .env(COPY, &home).env("HOME", &home).env("XDG_CONFIG_HOME", home.join("cfg")).env("XDG_CACHE_HOME", home.join("cache"))
        .env("XDG_DATA_HOME", home.join("data")).env("RUSTAM_CLAUDE_DIR", home.join("claude"))
        .output().unwrap();
    let (stdout, stderr) = (String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success() && stdout.contains("1 passed"), "{name} in the copy:\n{stdout}\n{stderr}");
}
#[test]
fn a_project_deleted_in_a_copy_goes_to_the_trash_with_its_conversations() { in_copy("project_in_the_copy"); }
#[test]
#[ignore = "run by a_project_deleted_in_a_copy_goes_to_the_trash_with_its_conversations in a child process with copied folders"]
fn project_in_the_copy() {
    let Some(home) = std::env::var_os(COPY).map(PathBuf::from) else { return };
    let places = crate::ui::Ui::copy_places(&home);
    let paths = places.paths.clone();
    assert!(paths.config.starts_with(&home) && paths.cache.starts_with(&home) && paths.claude.starts_with(&home), "only the copy is written");
    let work = home.join("work").canonicalize().unwrap();
    let (b, c) = (work.join("b"), work.join("c"));
    for p in [&b, &c] { fs::create_dir_all(p).unwrap(); }
    fs::write(b.join("notes.txt"), "kept in the Trash").unwrap();
    let mut seed = Registry::open(&places, &write::access(&paths, false)).expect("the copy may be written");
    for p in [&b, &c] { seed.register_project(p).unwrap(); }
    drop(seed);
    // The conversation `conv-d` of project b, last written two minutes ago.
    let folder = paths.claude.join("projects").join(rustam_data::store::sessions_fs::encode(&b));
    fs::create_dir_all(&folder).unwrap();
    let file = folder.join("conv-d.jsonl");
    fs::write(&file, format!("{{\"cwd\":\"{}\",\"type\":\"user\",\"timestamp\":\"2026-11-18T00:00:00Z\",\"message\":{{\"content\":\"hello\"}}}}\n", b.display())).unwrap();
    fs::File::options().write(true).open(&file).unwrap().set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(120)).unwrap();
    let mut r = rig("m5-copy");
    let row = |id: u64, name: &str, dir: &Path| ProjectRow { id, name: name.into(), path: name.into(), dir: dir.to_path_buf(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
    let mut model = r.ui.model.clone();
    model.projects = vec![row(1, "b", &b), row(2, "c", &c)];
    model.sessions = vec![SessionRow { id: 7, project_id: 1, name: "d".into(), subtitle: String::new(), live: false, status: Status::Idle, time: String::new(), terminal: None, card: None, own: None, claude: Some("conv-d".into()), transcript: Some(file.clone()), foreign_pid: None }];
    model.background.clear();
    r.ui.apply_model(model, &mut r.cx);
    let places = std::sync::Arc::new(places);
    r.ui.set_places(places.clone());
    r.ui.registry = Gate::real(places, false);
    assert_eq!(r.ui.registry.why_delete_off(), None, "copies of every folder: deleting is allowed");
    r.ui.state.selected_project = 1;
    r.ui.state.selected_session = None;
    r.ui.rebuild(&mut r.cx);
    // A background agent the window knows of: the store's own rules refuse, with its texts; nothing moves.
    let bg = [job("job-1", "conv-d", &b)];
    let sink = r.ui.registry.sink().unwrap();
    assert_eq!(sink.project_delete_blocker(&b, &bg).as_deref(), Some("A background agent runs in this project. Close its sessions first"));
    assert!(sink.delete_session("conv-d", false, &bg).is_err(), "the conversation a job holds stays");
    assert!(sink.delete_project(&b, &bg).is_err());
    assert!(file.is_file() && b.is_dir());
    // The menu's "Delete…", the question, Delete.
    r.ui.run_act(Act::Delete, Target::Project(1), &mut r.cx);
    assert_eq!(alert(&r).0, "Delete project b?", "message: {:?}", r.ui.toasts.current());
    r.ui.dialog_button(1, &mut r.cx);
    assert_eq!(toast(&r).as_deref(), Some("Project deleted (1 session moved to the hub trash)"));
    assert!(!b.exists() && home.join("data/Trash/files/b/notes.txt").is_file(), "the folder is in the (copied) system Trash");
    assert!(!file.exists(), "the transcript went");
    assert_eq!(fs::read_dir(home.join("data/rustam/trash")).map(|d| d.count()).unwrap_or(0), 1, "to the hub's trash");
    let registry = rustam_data::store::registry::load(&paths.config.join("projects.json"));
    assert!(!registry.projects.contains_key(&b) && registry.deleted_projects.contains(&b), "the record goes, the path is remembered as deleted");
    assert_eq!(r.ui.state.selected_project, 2, "another project is shown");
}
#[test]
fn a_long_name_in_a_title_ends_in_an_ellipsis_and_the_title_text_ellipsizes() {
    assert_eq!(shorten_name("short"), "short");
    let long = "Continue from session \"rustam-s-bjftvt5rjeqh\" and go on with the work";
    let cut = shorten_name(long);
    assert_eq!(cut.chars().count(), 22);
    assert!(cut.ends_with('…') && long.starts_with(&cut[..cut.len() - '…'.len_utf8()]));
    let dialog = Dialog::alert(format!("Delete session \u{201c}{cut}\u{201d}?"), "body", Vec::new());
    let node = super::super::dialog::branch(&dialog, rustam_tree::SizePx { w: 1405, h: 942 }, 120);
    fn title(n: &rustam_tree::Node) -> Option<&rustam_tree::Node> { if n.key == super::super::dialog::dialog_key().child_text("title") { Some(n) } else { n.children.iter().find_map(title) } }
    let Some(rustam_tree::Node { kind: rustam_tree::Kind::Leaf(rustam_tree::Leaf::Text(spec)), .. }) = title(&node) else { panic!("no title") };
    assert!(spec.ellipsis, "a title longer than the card is cut with an ellipsis, not by the edge");
}

/// «Delete N…» of the ticked rows (`multisel.rs`): one question, then each row goes as its own «Delete» does it — a running
/// tab is closed first and deleted at its end, a saved conversation at once, a row the menu would not delete is refused —
/// and one message says it all. A row that is not ticked is not touched, and the set goes.
#[test]
fn deleting_the_ticked_rows_runs_each_ones_own_deletion_and_says_it_once() {
    use super::super::selection::Pick;
    let (mut r, calls, sent) = granted("ms-delete", None);
    // a fourth row: a saved conversation whose file is not known, which the menu does not offer to delete
    let mut model = r.ui.model.clone();
    let mut four = model.sessions[2].clone();
    (four.id, four.name, four.claude, four.transcript) = (4, "s4".into(), Some("c4".into()), None);
    model.sessions.push(four);
    r.ui.apply_model(model, &mut r.cx);
    for id in [1, 3, 4] { r.ui.marks_pick(id, Pick::Toggle); }
    r.ui.run_act(Act::DeleteMarked, Target::Marked, &mut r.cx);
    let (title, body) = alert(&r);
    assert_eq!(title, "Delete 3 sessions?");
    assert!(body.starts_with("• s1\n• s3\n• s4\n\nEach is moved to "), "{body}");
    assert!(calls.borrow().is_empty() && sent.borrow().is_empty() && r.ui.state.marks.len() == 3, "nothing before the answer");
    assert!(r.ui.dialog_button(1, &mut r.cx));
    assert_eq!(messages(&sent), ["s1 who"], "the running tab is asked, as by its «Close»; the row 2 is not touched");
    assert_eq!(*calls.borrow(), ["delete c3 false"], "the saved conversation goes at once, as its single deletion");
    assert_eq!(toast(&r).as_deref(), Some("Deleted 1. 1 will be deleted once closed. 1 not deleted: s4: its conversation file is not known"));
    assert!(r.ui.state.marks.is_empty(), "the set goes with the act");
    assert_eq!(r.ui.deleting.waits_for("s1"), Some("c1"));
    // its end comes: it is trashed, with no second message of its own
    clear(&mut r);
    r.ui.session_event(SessionEvent::Alive("s1".into(), alive(1)), &mut r.cx);
    r.ui.session_event(SessionEvent::Removed("s1".into(), None), &mut r.cx);
    assert_eq!(*calls.borrow(), ["delete c3 false", "delete c1 true"]);
    assert_eq!(toast(&r), None, "the message was said once, when the rows were asked");
    // what the single deletion refuses is refused here, with its reason: a conversation a background agent holds
    let (mut r, calls, _) = granted("ms-delete-bg", None);
    let dir = r.dir.clone();
    r.ui.deleting.bg = vec![job("job-1", "c3", &dir)];
    for id in [1, 3] { r.ui.marks_pick(id, Pick::Toggle); }
    r.ui.run_act(Act::DeleteMarked, Target::Marked, &mut r.cx);
    r.ui.dialog_button(1, &mut r.cx);
    assert!(calls.borrow().is_empty());
    assert_eq!(toast(&r).as_deref(), Some(format!("1 will be deleted once closed. 1 not deleted: s3: {BACKGROUND}").as_str()));
    assert_eq!(r.ui.toasts.current().map(|(_, error)| error), Some(true), "a refusal is told as an error");
    // without the right: the reason, nothing is called
    let mut r = rig("ms-delete-off");
    r.ui.registry = Gate::off("sample data");
    for id in [1, 3] { r.ui.marks_pick(id, Pick::Toggle); }
    r.ui.run_act(Act::DeleteMarked, Target::Marked, &mut r.cx);
    r.ui.dialog_button(1, &mut r.cx);
    assert_eq!(toast(&r).as_deref(), Some("sample data"));
    assert!(r.ui.state.marks.is_empty());
}
/// The menu of two ticked rows has the red «Delete N…» that works with the right to delete (its question is the one above).
#[test]
fn the_delete_item_of_the_menu_of_the_set_works_with_the_right() {
    let (mut r, _, _) = granted("ms-delete-menu", None);
    run(&mut r, "ctrl-click-session 0;ctrl-click-session 2;menu session 2");
    let menu = r.ui.menu.as_ref().expect("the menu of the set");
    assert_eq!(menu.target, Target::Marked);
    let delete = menu.items.last().unwrap();
    assert_eq!((delete.shown.as_deref(), delete.act, delete.danger), (Some("Delete 2…"), Some(Act::DeleteMarked), true));
    let last = menu.items.len() - 1;
    run(&mut r, &format!("menu-item {last}"));
    assert_eq!(alert(&r).0, "Delete 2 sessions?");
}
