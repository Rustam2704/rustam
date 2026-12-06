//! The reports panel: what a program in a session (Claude Code) reports to the owner with `rustam-ctl report`, shown in
//! the same third column right of the terminal as the questions (`ask.rs`), one of the two at a time.
//!
//! Who owns what:
//! - a report: its file `<report root>/<session>/<id>.json`, written once by `rustam-ctl` (`rustam_data::report`); the
//!   window reads it, learns of a new one from its inotify watch (`ReportWatch`, an event, never a look on a timer),
//!   marks it read (`<id>.read`) once the panel has shown it, and removes both files at the owner's «×»;
//! - whether the panel shows for a session is the window's memory (`Reports.opened`): a new report opens it, its button
//!   and «×» in its head close it. Which of the two panels stands is derived before every layout (`Ui::report_prepare`):
//!   the questions while they are open for the session (a question matters more than a report), else the reports while
//!   they are open. The buttons switch between them: opening one closes the other;
//! - what is unfolded: a section's state is its `open` from the file, flipped by a click (`Reports.flipped`); the newest
//!   report of a session stands on top, the older ones are folded into «Archive» (`Reports.archive`), each opened by a
//!   click on its title (`Reports.expanded`). All in memory only;
//! - a link (`http(s)://…`, `/…`, `~/…` in a text, a list item or a cell) is opened with `xdg-open` as a child process
//!   the window does not wait for (`Reports.opener`, a test gives its own).
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::PathBuf;
use std::rc::Rc;
use calloop::LoopHandle;
use rustam_data::report::{self as store, Job, Origin, Report, ReportChange, ReportWatch, Scanner, Section, Worker};
use rustam_tree::{Align, AxisRule, Behave, Cursor, Edges, Fills, Flex, Justify, Key, Kind, Leaf, Node, ScrollAxis, ScrollSpec, SizeRule, Stroke, Wrap};
use super::Ui;
use super::fold::BarLadder;
use super::gallery::Gallery;
use super::read_select::{Join, ReadSelect};
use crate::app::Board;
use crate::wl::input::InputEvent;
use super::widgets::{fill, fixed, fold_chevron, icon_button, panel, text};
use crate::app::Cx;
use crate::i18n::{tr, tr_key, trf};
use crate::wl::Win;

const PAD: f32 = 10.0;
const CARD_PAD: f32 = 10.0;
const SIZE: f32 = 13.0;

pub fn panel_key() -> Key { Key::from_text("report-panel") }
pub fn button_key() -> Key { Key::from_text("report-button") }
pub fn scroll_key() -> Key { Key::from_text("report-scroll") }
fn close_key() -> Key { Key::from_text("report-close") }
/// A report's key is its session's and its id's: an id is unique in its session only (`<millisecond>-<nnn>`, numbered in
/// the session's folder), and a panel shows the reports of several sessions (its own and «From closed tabs»): two
/// written in the same millisecond by two sessions were one key, and a click on one was taken for the other.
fn report_key(session: &str, id: &str) -> Key { Key::from_text("report").child_text(session).child_text(id) }
fn title_key(session: &str, id: &str) -> Key { report_key(session, id).child_text("title") }
fn remove_key(session: &str, id: &str) -> Key { report_key(session, id).child_text("remove") }
fn section_key(session: &str, id: &str, s: usize) -> Key { report_key(session, id).child_number(s as u64) }
pub fn heading_key(session: &str, id: &str, s: usize) -> Key { section_key(session, id, s).child_text("heading") }
pub fn images_key(session: &str, id: &str, s: usize) -> Key { section_key(session, id, s).child_text("images") }
fn archive_key() -> Key { Key::from_text("report-archive") }
/// The line under the panel's head that leads to the «Archive» («N older reports ↓»).
fn older_key() -> Key { Key::from_text("report-older") }
/// The folded band of the reports of the project's closed tabs («From closed tabs»).
fn closed_key() -> Key { Key::from_text("report-closed") }
/// The dot of the button while the session has a report the owner has not seen.
pub fn dot_key() -> Key { button_key().child_text("dot") }

/// What the journal says of a session: each Claude Code conversation it ran with the time it learned it
/// (`SessionRecord::claude_sessions`) and the folder it ran in; `None` when the journal has no record of it (rotated,
/// unreadable): nothing is known then.
type Journaled = Option<(Vec<(std::time::SystemTime, String)>, Option<String>)>;

/// Opens a link's target; the window's spawns `xdg-open`.
type Opener = Box<dyn FnMut(&str)>;

#[derive(Default)]
pub struct Reports {
    /// `<state>/rustam/report`; none in the sample and in tests that do not give one: no reports then.
    root: Option<PathBuf>,
    /// The reports of each session, in the order of their ids (time; the newest last).
    lists: BTreeMap<String, Vec<Report>>,
    /// The sessions the panel is open for.
    opened: BTreeSet<String>,
    /// (session, report id, section) whose fold is the other way than its `open`: by the session and the id, as the
    /// reports are, so two sessions' reports of the same millisecond do not share it.
    flipped: BTreeSet<(String, String, usize)>,
    /// The archived reports the owner unfolded (session, report id).
    expanded: BTreeSet<(String, String)>,
    /// The sessions whose «Archive» is unfolded.
    archive: BTreeSet<String>,
    /// The sessions whose band «From closed tabs» is unfolded.
    closed_open: BTreeSet<String>,
    /// The panel stands right of the terminal at this layout (`Ui::report_prepare`).
    pub(super) showing: bool,
    /// The links of the last built panel by their keys.
    links: RefCell<HashMap<Key, String>>,
    /// The selection of the panel's text (`read_select.rs`); the panel names its texts to it as it is made.
    pub(super) select: ReadSelect,
    /// What the journal says of a session whose reports lack their origin (the conversation it ran, the folder it ran
    /// in): asked once per session; `None` while the answer is awaited. Only for reports written before they carried
    /// their origin, while the journal still has the session.
    journal: HashMap<String, Option<Journaled>>,
    /// The reports whose completed origin was sent to the worker this run (each is sent once).
    completing: BTreeSet<(String, String)>,
    /// The sessions with a report whose origin the window has not completed yet.
    unchecked: BTreeSet<String>,
    /// The reads the worker gave back since the loop last took them.
    inbox: Rc<RefCell<Vec<store::Read>>>,
    /// The store's worker (`report_attach`): it reads, marks, removes and writes origins off the window's loop.
    worker: Option<Worker>,
    /// Without a worker (the window not attached to a loop: tests, the sample) the same jobs are done in place.
    local: Option<RefCell<Scanner>>,
    watch: Option<ReportWatch<'static, Win>>,
    opener: Option<Opener>,
}

impl Reports {
    pub fn set_root(&mut self, root: Option<PathBuf>) { self.local = root.clone().map(|r| RefCell::new(Scanner::new(r))); self.root = root; }
    /// A job for the store: to the worker, or done in place without one.
    pub(super) fn job(&self, job: Job) {
        if let Some(worker) = &self.worker { worker.send(job); return; }
        if let Some(local) = &self.local { local.borrow_mut().run(job, &mut |read| self.inbox.borrow_mut().push(read)); }
    }
    /// A session's reports as the worker read them; the ids of the new ones (none for a read of the window's start). A
    /// report never becomes unread: the window's mark stands over a read made before the worker wrote it. `None` when the
    /// read changed nothing the window holds (an empty folder, another session's same reports): nothing to lay out.
    fn apply(&mut self, read: store::Read) -> Option<Vec<String>> {
        let store::Read { session, reports: mut fresh, start } = read;
        let old: BTreeMap<String, bool> = self.list(&session).iter().map(|r| (r.id.clone(), r.read)).collect();
        for r in &mut fresh { r.read |= old.get(&r.id).copied().unwrap_or(false); }
        if self.list(&session) == fresh.as_slice() { return None; }
        let news: Vec<String> = if start { Vec::new() } else { fresh.iter().filter(|r| !old.contains_key(&r.id)).map(|r| r.id.clone()).collect() };
        let ids: BTreeSet<&str> = fresh.iter().map(|r| r.id.as_str()).collect();
        self.flipped.retain(|(s, id, _)| *s != session || ids.contains(id.as_str()) || !old.contains_key(id));
        self.expanded.retain(|(s, id)| *s != session || ids.contains(id.as_str()) || !old.contains_key(id));
        if fresh.iter().any(|r| !r.input.origin.as_ref().is_some_and(Origin::done)) { self.unchecked.insert(session.clone()); } else { self.unchecked.remove(&session); }
        if fresh.is_empty() { self.lists.remove(&session); } else { self.lists.insert(session, fresh); }
        Some(news)
    }
    fn list(&self, session: &str) -> &[Report] { self.lists.get(session).map_or(&[], Vec::as_slice) }
    /// The journal's answer for a session: the conversation it ran and the folder it ran in. True when it is news.
    pub(super) fn learn(&mut self, session: &str, record: Option<&rustam_client::journal::SessionRecord>) -> bool {
        if !self.journal.contains_key(session) && !self.lists.contains_key(session) { return false; }
        let answer = Some(record.map(|r| (r.claude_sessions.clone(), r.cwd.clone())));
        if self.journal.get(session) == Some(&answer) { return false; }
        self.journal.insert(session.to_owned(), answer);
        true
    }
    /// The conversation a report was written in: its origin's, else the one the journal says its session ran when it
    /// wrote it.
    fn conversation_of<'a>(&'a self, report: &'a Report) -> Option<&'a str> {
        report.input.origin.as_ref().and_then(|o| o.conversation.as_deref())
            .or_else(|| self.journaled(report).and_then(|(c, _)| c))
    }
    /// What the journal's answer says of a report: the conversation its session ran when it wrote it (the last one it
    /// learned not after the report's time), and the folder it ran in. `None`: the journal has no record of the session
    /// (or is not asked yet).
    fn journaled(&self, report: &Report) -> Option<(Option<&str>, Option<&str>)> {
        let (conversations, cwd) = self.journal.get(&report.session)?.as_ref()?.as_ref()?;
        let at = store::written(&report.id)?;
        Some((rustam_client::journal::conversation_at(conversations, at), cwd.as_deref()))
    }
    /// The journal shows the report's session learned `conversation` only after the report was written (no record of it
    /// at or before the report's time, one after): it was not the report's. False when the journal does not know it or
    /// has no record of the session.
    fn learned_after(&self, report: &Report, conversation: &str) -> bool {
        let Some(Some(Some((learned, _)))) = self.journal.get(&report.session) else { return false };
        let Some(at) = store::written(&report.id) else { return false };
        let times: Vec<_> = learned.iter().filter(|(_, c)| c == conversation).map(|(t, _)| *t).collect();
        !times.is_empty() && times.iter().all(|t| *t > at)
    }
    /// What the journal said of `session`: `None` when it was not asked, `Some(None)` while its answer is awaited. The
    /// question sets of the reader go by it too (`ask/kept.rs`): one table of the journal's answers for the window.
    pub(super) fn journal_of(&self, session: &str) -> Option<&Option<Journaled>> { self.journal.get(session) }
    /// The journal of `session` is asked for (`Ui::read_journal`): its answer is kept (`learn`).
    pub(super) fn await_journal(&mut self, session: &str) { self.journal.entry(session.to_owned()).or_insert(None); }
    /// The session with reports that ran `conversation`; of several, the one with the newest report.
    fn of_conversation(&self, conversation: &str) -> Option<&str> {
        self.lists.iter().filter(|(_, list)| list.iter().any(|r| self.conversation_of(r) == Some(conversation)))
            .max_by(|a, b| a.1.last().map(|r| &r.id).cmp(&b.1.last().map(|r| &r.id))).map(|(s, _)| s.as_str())
    }
    /// The session has a report the owner has not seen.
    pub fn unread(&self, session: &str) -> bool { self.list(session).iter().any(|r| !r.read) }
    pub fn open_for(&self, session: &str) -> bool { self.opened.contains(session) }
    /// The panel showed the session's reports: each is marked read, in memory and on disk.
    /// The marks are written by the worker: the window does not wait for the disk.
    pub(super) fn mark_read(&mut self, session: &str) {
        let mut ids = Vec::new();
        for report in self.lists.get_mut(session).into_iter().flatten().filter(|r| !r.read) {
            report.read = true;
            ids.push(report.id.clone());
        }
        if !ids.is_empty() { self.job(Job::Mark(session.to_owned(), ids)); }
    }
    /// «×» of a report: it goes with its files (removed by the worker).
    fn remove(&mut self, session: &str, id: &str) {
        self.job(Job::Remove(session.to_owned(), id.to_owned()));
        if let Some(list) = self.lists.get_mut(session) { list.retain(|r| r.id != id); if list.is_empty() { self.lists.remove(session); } }
        self.flipped.retain(|(s, r, _)| s != session || r != id);
        self.expanded.remove(&(session.to_owned(), id.to_owned()));
    }
    /// The session's unit is gone: its folder goes with what is in it.
    fn section_open(&self, report: &Report, s: usize) -> bool {
        report.input.sections.get(s).is_some_and(|sec| sec.open) != self.flipped.contains(&(report.session.clone(), report.id.clone(), s))
    }
    fn flip(&mut self, session: &str, id: &str, s: usize) {
        let key = (session.to_owned(), id.to_owned(), s);
        if !self.flipped.remove(&key) { self.flipped.insert(key); }
    }
    /// The report at place `r` of the panel (0: the newest).
    fn nth(&self, session: &str, r: usize) -> Option<&Report> { self.list(session).iter().rev().nth(r) }
    /// A report is in the archive: any but the newest.
    fn archived(&self, session: &str, id: &str) -> bool { self.list(session).last().is_some_and(|r| r.id != id) }
    /// A report's sections show: the newest always, an archived one while unfolded.
    fn unfolded(&self, session: &str, id: &str) -> bool { !self.archived(session, id) || self.expanded.contains(&(session.to_owned(), id.to_owned())) }
    fn open_link(&mut self, target: &str) {
        if let Some(opener) = self.opener.as_mut() { opener(target); return; }
        xdg_open(&expand_home(target));
    }
}

/// Opens `target` (an address or a path) with `xdg-open`, as a child the window never waits for on its loop. The panel's links and
/// the settings page's "Open folder" and "More colours" open it the same way.
pub(super) fn xdg_open(target: &str) {
    match std::process::Command::new("xdg-open").arg(target).stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn() {
        // The child is waited for off the window's loop, so it leaves no zombie and the loop never blocks on it.
        Ok(mut child) => { let _ = std::thread::Builder::new().name("xdg-open".into()).spawn(move || { let _ = child.wait(); }); }
        Err(e) => eprintln!("rustam: xdg-open {target}: {e}"),
    }
}

/// `~/…` with the home folder in its place.
fn expand_home(target: &str) -> String {
    match (target.strip_prefix("~/"), std::env::var_os("HOME")) {
        (Some(rest), Some(home)) => format!("{}/{rest}", home.to_string_lossy().trim_end_matches('/')),
        _ => target.to_owned(),
    }
}

/// A piece of a line: plain words, or a link.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Piece { Words(String), Link(String) }

/// The links of a line: `http://…`, `https://…`, an absolute path `/…` (more than the slash) or `~/…`, each ending at
/// white space; closing punctuation after it stays text.
pub(super) fn pieces(line: &str) -> Vec<Piece> {
    let mut out: Vec<Piece> = Vec::new();
    let mut words = String::new();
    let mut rest = line;
    while !rest.is_empty() {
        let at = rest.find(|c: char| !c.is_whitespace()).unwrap_or(rest.len());
        words.push_str(&rest[..at]);
        rest = &rest[at..];
        if rest.is_empty() { break; }
        let end = rest.find(char::is_whitespace).unwrap_or(rest.len());
        let token = &rest[..end];
        // An opening bracket or quote before the link stays text.
        let lead = token.len() - token.trim_start_matches(['(', '[', '"', '\'', '«', '<']).len();
        let body = &token[lead..];
        let link = body.trim_end_matches(['.', ',', ';', ':', ')', ']', '"', '\'', '»', '>', '!', '?']);
        let is_link = link.starts_with("http://") && link.len() > 7 || link.starts_with("https://") && link.len() > 8
            || link.starts_with('/') && link.len() > 1 && !link.starts_with("//") || link.starts_with("~/") && link.len() > 2;
        if is_link {
            words.push_str(&token[..lead]);
            if !words.is_empty() { out.push(Piece::Words(std::mem::take(&mut words))); }
            out.push(Piece::Link(link.to_owned()));
            words.push_str(&body[link.len()..]);
        } else {
            words.push_str(token);
        }
        rest = &rest[end..];
    }
    if !words.is_empty() { out.push(Piece::Words(words)); }
    out
}

/// A plain text that wraps to the width of its column.
/// The chevron of a heading that folds, in the place of the heading's first line: a cell as high as one line of text of
/// `size` (a line is about 1.3 times the size) with the chevron in its middle, so a heading that wraps keeps it at the top.
fn line_mark(key: Key, open: bool, size: f32) -> Node {
    let mut cell = Node::new(key, Kind::Row);
    cell.size.w = fixed(size); cell.size.h = fixed((size * 1.3).round());
    cell.flex = Flex { align: Align::Center, justify: Justify::Center, ..Flex::default() };
    cell.children.push(fold_chevron(key.child_text("chevron"), open, size, rustam_style::Role::Accent.color()));
    cell
}
fn wrapped(key: Key, value: impl Into<String>, color: rustam_tree::Color, size: f32, bold: bool) -> Node {
    let mut n = text(key, value, color, size, false);
    if let Kind::Leaf(Leaf::Text(spec)) = &mut n.kind {
        spec.wrap = true;
        if bold { for s in &mut spec.spans { s.weight = 700; } }
    }
    n.size.w = fill();
    n
}
/// A piece of a flow (a word, a part of a link) that breaks between its letters when it alone is wider than the line: the
/// flow narrows it to the line, and a narrow table cell («rustam-data/» in a column of 50 px) shows all of it on more
/// lines instead of cutting it at the cell's edge.
fn breaking(mut n: Node) -> Node {
    if let Kind::Leaf(Leaf::Text(spec)) = &mut n.kind { spec.wrap = true; }
    n
}
fn content_w() -> AxisRule { AxisRule { rule: SizeRule::Content, min: None, max: None } }
fn plate(fill_color: rustam_tree::Color) -> Option<Fills> { Some(Fills { normal: fill_color, hover: None, pressed: None, disabled: None, selected: None }) }

impl Reports {
    /// A text with line breaks: each line a wrapped text, or, with links in it, a flow of its words and its links.
    fn rich(&self, key: Key, value: &str, color: rustam_tree::Color, size: f32) -> Node {
        // One line without links is the wrapped text itself: a row (a list item, a table's row) measures the height of
        // a wrapping text it holds directly at its width, not of one inside a column of its own.
        if !value.contains('\n') && !pieces(value).iter().any(|p| matches!(p, Piece::Link(_))) { return self.select.text(wrapped(key, value, color, size, false), Join::Line); }
        let mut col = Node::new(key, Kind::Col);
        col.size.w = fill(); col.flex.gap = 2.0;
        for (l, line) in value.lines().enumerate() {
            let line_key = key.child_number(l as u64);
            let parts = pieces(line);
            if !parts.iter().any(|p| matches!(p, Piece::Link(_))) {
                // An empty line keeps its height.
                col.children.push(self.select.text(wrapped(line_key, if line.is_empty() { " " } else { line }, color, size, false), Join::Line));
                continue;
            }
            let mut flow = Node::new(line_key, Kind::Row);
            flow.size.w = fill();
            flow.flex = Flex { gap: 0.0, align: Align::Start, wrap: Some(Wrap { cell_w: 0.0, columns: 0, own_widths: true, whole: false }), ..Flex::default() };
            let mut n = 0u64;
            for part in parts {
                match part {
                    Piece::Words(words) => {
                        // Each word with the space after it, so the flow breaks the line between words.
                        for word in words.split_inclusive(' ') {
                            let mut w = breaking(text(line_key.child_number(n), word, color, size, false));
                            w.size.w = content_w();
                            flow.children.push(self.select.text(w, Join::Nothing));
                            n += 1;
                        }
                    }
                    Piece::Link(target) => {
                        // A long path or address breaks after its slashes: each part is a piece of the same link, so the
                        // flow puts the rest on the next line instead of cutting it.
                        let link_key = line_key.child_number(n).child_text("link");
                        n += 1;
                        for (c, part) in target.split_inclusive('/').enumerate() {
                            let part_key = link_key.child_number(c as u64);
                            let mut node = Node::new(part_key, Kind::Row);
                            node.size.w = content_w();
                            node.style.underline = Some(Stroke { color: rustam_style::Role::Accent.color(), width: 1.0 });
                            node.behave = Behave { hover: true, click: true, cursor: Cursor::Hand, tooltip: Some(trf("Open {0}", &[&target])), ..Behave::default() };
                            node.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
                            node.children.push(self.select.text(breaking(text(part_key.child_text("text"), part, rustam_style::Role::Accent.color(), size, false)), Join::Nothing));
                            self.links.borrow_mut().insert(part_key, target.clone());
                            flow.children.push(node);
                        }
                    }
                }
            }
            self.select.join_last(Join::Line);
            col.children.push(flow);
        }
        // One line is its own node, for the same reason as above.
        if col.children.len() == 1 && let Some(only) = col.children.pop() { return only; }
        col
    }
    fn table(&self, key: Key, table: &store::Table) -> Node {
        let mut grid = Node::new(key, Kind::Col);
        grid.size.w = fill(); grid.flex.gap = 1.0;
        grid.style.padding = Edges { left: 1.0, top: 1.0, right: 1.0, bottom: 1.0 };
        grid.style.radius = 4.0;
        grid.style.fill = plate(rustam_style::Role::Edge.color());
        let columns = table.rows.iter().map(Vec::len).chain([table.head.len()]).max().unwrap_or(0);
        let head = (!table.head.is_empty()).then_some(&table.head);
        for (r, cells) in head.into_iter().chain(table.rows.iter()).enumerate() {
            let is_head = head.is_some() && r == 0;
            let row_key = key.child_number(r as u64);
            let mut row = Node::new(row_key, Kind::Row);
            row.size.w = fill(); row.flex.gap = 1.0;
            for c in 0..columns {
                // The cell is its text itself (a wrapping text inside a column of its own did not give the row its height).
                let value = cells.get(c).map_or("", String::as_str);
                let cell_key = row_key.child_number(c as u64);
                let mut cell = if is_head { self.select.text(wrapped(cell_key, value, rustam_style::Role::Text.color(), 12.0, true), Join::Line) } else { self.rich(cell_key, value, rustam_style::Role::Text.color(), 12.0) };
                // The cells of a row are copied apart by tabs, the rows by lines.
                self.select.join_last(if c + 1 < columns { Join::Tab } else { Join::Line });
                cell.size.w = fill();
                cell.style.padding = Edges { left: 6.0, top: 4.0, right: 6.0, bottom: 4.0 };
                cell.style.fill = plate(if is_head { rustam_style::Role::Selected.color() } else if r % 2 == 0 { rustam_style::Role::Choice.color() } else { rustam_style::Role::Panel.color() });
                row.children.push(cell);
            }
            grid.children.push(row);
        }
        grid
    }
    fn section(&self, report: &Report, s: usize, section: &Section, gallery: &Gallery) -> Node {
        let (key_session, id) = (report.session.as_str(), &report.id);
        let open = self.section_open(report, s);
        let mut node = Node::new(section_key(key_session, id, s), Kind::Col);
        node.size.w = fill(); node.flex.gap = 6.0;
        let mut head = Node::new(heading_key(key_session, id, s), Kind::Row);
        head.size.w = fill();
        head.flex = Flex { gap: 6.0, align: Align::Start, ..Flex::default() };
        head.style.padding = Edges { left: 4.0, top: 3.0, right: 4.0, bottom: 3.0 };
        head.style.radius = 4.0;
        head.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
        head.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tooltip: Some(if open { tr("Fold") } else { tr("Unfold") }.into_owned()), ..Behave::default() };
        head.children.push(line_mark(heading_key(key_session, id, s).child_text("mark"), open, SIZE));
        head.children.push(self.select.text(wrapped(heading_key(key_session, id, s).child_text("text"), section.heading.as_str(), rustam_style::Role::Text.color(), SIZE, true), Join::Line));
        node.children.push(head);
        if !open { return node; }
        let mut body = Node::new(section_key(key_session, id, s).child_text("body"), Kind::Col);
        body.size.w = fill(); body.flex.gap = 6.0;
        body.style.padding = Edges { left: 18.0, top: 0.0, right: 0.0, bottom: 2.0 };
        if let Some(t) = section.text.as_deref().filter(|t| !t.trim().is_empty()) { body.children.push(self.rich(section_key(key_session, id, s).child_text("text"), t, rustam_style::Role::Text.color(), SIZE)); }
        if !section.list.is_empty() {
            let mut list = Node::new(section_key(key_session, id, s).child_text("list"), Kind::Col);
            list.size.w = fill(); list.flex.gap = 3.0;
            for (i, item) in section.list.iter().enumerate() {
                // The bullet leads the item's text (a row of a bullet and a wrapping text did not grow with its lines).
                let item_key = section_key(key_session, id, s).child_text("list").child_number(i as u64);
                list.children.push(self.rich(item_key, &format!("• {item}"), rustam_style::Role::Text.color(), SIZE));
            }
            body.children.push(list);
        }
        if let Some(table) = section.table.as_ref().filter(|t| !t.head.is_empty() || !t.rows.is_empty()) { body.children.push(self.table(section_key(key_session, id, s).child_text("table"), table)); }
        if !section.images.is_empty() {
            let paths: Vec<PathBuf> = section.images.iter().map(PathBuf::from).collect();
            body.children.push(super::gallery::strip(images_key(key_session, id, s), &paths, gallery));
        }
        node.children.push(body);
        node
    }
    /// One report: its title with «×», its time, its summary and its sections (an archived one only while unfolded).
    fn card(&self, session: &str, report: &Report, gallery: &Gallery) -> Node {
        let (key_session, id) = (report.session.as_str(), &report.id);
        let unfolded = self.unfolded(session, id);
        let archived = self.archived(session, id);
        let mut node = Node::new(report_key(key_session, id), Kind::Col);
        node.size.w = fill(); node.flex.gap = 6.0;
        node.style.padding = Edges { left: CARD_PAD, top: CARD_PAD, right: CARD_PAD, bottom: CARD_PAD };
        node.style.radius = 6.0;
        node.style.fill = plate(rustam_style::Role::Choice.color());
        // The title's row holds its wrapping text and «×» directly: a row measures the height of a wrapping text that is
        // its own child at its width, so a title of several lines in a narrow panel pushes the time down (as a row inside
        // a row it was one line high and the time stood over its second line).
        let mut title = Node::new(title_key(key_session, id), Kind::Row);
        title.size.w = fill(); title.flex = Flex { gap: 6.0, align: Align::Start, ..Flex::default() };
        if archived {
            title.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tooltip: Some(if unfolded { tr("Fold") } else { tr("Unfold") }.into_owned()), ..Behave::default() };
            title.style.radius = 4.0;
            title.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
            title.children.push(line_mark(title_key(key_session, id).child_text("mark"), unfolded, 14.0));
        }
        title.children.push(self.select.text(wrapped(title_key(key_session, id).child_text("text"), report.input.title.as_str(), rustam_style::Role::Accent.color(), 14.0, true), Join::Line));
        let mut remove = icon_button(remove_key(key_session, id), "×");
        remove.size.w = fixed(28.0); remove.size.h = fixed(28.0); remove.flex.justify = Justify::Center;
        remove.behave.tooltip = Some(tr("Remove this report").into_owned());
        title.children.push(remove);
        node.children.push(title);
        node.children.push(self.select.text(text(report_key(key_session, id).child_text("time"), when(id), rustam_style::Role::TextMuted.color(), 11.0, false), Join::Line));
        if !unfolded { return node; }
        if let Some(summary) = report.input.summary.as_deref().filter(|s| !s.trim().is_empty()) { node.children.push(self.rich(report_key(key_session, id).child_text("summary"), summary, rustam_style::Role::Text.color(), SIZE)); }
        for (s, section) in report.input.sections.iter().enumerate() { node.children.push(self.section(report, s, section, gallery)); }
        node
    }
    /// The panel of the session's reports, `width` logical points wide.
    fn panel(&self, session: &str, closed: &[&Report], width: f32, gallery: &Gallery) -> Node {
        self.links.borrow_mut().clear();
        let mut head = Node::new(Key::from_text("report-head"), Kind::Row);
        head.size.w = fill(); head.size.h = fixed(40.0);
        head.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
        head.style.padding = Edges { left: PAD + 2.0, top: 0.0, right: PAD + CARD_PAD, bottom: 0.0 };
        let mut title = text(Key::from_text("report-title"), tr("Reports"), rustam_style::Role::Text.color(), 14.0, true);
        title.size.w = fill();
        head.children.push(title);
        let mut close = icon_button(close_key(), "×");
        close.size.w = fixed(28.0); close.size.h = fixed(28.0); close.flex.justify = Justify::Center;
        close.behave.tooltip = Some(tr("Hide the reports").into_owned());
        head.children.push(close);
        let mut content = Node::new(Key::from_text("report-content"), Kind::Col);
        content.size.w = fill(); content.flex.gap = 10.0;
        content.style.padding = Edges { left: PAD, top: 0.0, right: PAD, bottom: PAD };
        let list = self.list(session);
        match list.split_last() {
            None => content.children.push(wrapped(Key::from_text("report-none"), tr("No reports from this session yet."), rustam_style::Role::TextMuted.color(), 12.0, false)),
            Some((newest, older)) => {
                content.children.push(self.card(session, newest, gallery));
                if !older.is_empty() {
                    let open = self.archive.contains(session);
                    let mut band = Node::new(archive_key(), Kind::Row);
                    band.size.w = fill();
                    band.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
                    band.style.padding = Edges { left: 4.0, top: 4.0, right: 4.0, bottom: 4.0 };
                    band.style.radius = 4.0;
                    band.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
                    band.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tooltip: Some(if open { tr("Fold the older reports") } else { tr("Show the older reports") }.into_owned()), ..Behave::default() };
                    band.children.push(fold_chevron(archive_key().child_text("chevron"), open, 12.0, rustam_style::Role::TextMuted.color()));
                    band.children.push(text(archive_key().child_text("label"), trf("Archive ({0})", &[&older.len()]), rustam_style::Role::TextMuted.color(), 12.0, true));
                    content.children.push(band);
                    if open { for report in older.iter().rev() { content.children.push(self.card(session, report, gallery)); } }
                }
            }
        }
        // The reports of the project's closed tabs that ran no Claude Code (one that did is read in the reader of its
        // conversation): folded under their band, each card as in its own session's panel.
        if !closed.is_empty() {
            let open = self.closed_open.contains(session);
            let mut band = Node::new(closed_key(), Kind::Row);
            band.size.w = fill();
            band.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
            band.style.padding = Edges { left: 4.0, top: 4.0, right: 4.0, bottom: 4.0 };
            band.style.radius = 4.0;
            band.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
            band.behave = Behave { hover: true, click: true, cursor: Cursor::Arrow, tooltip: Some(if open { tr("Fold the reports of closed tabs") } else { tr("Show the reports of this project's closed tabs") }.into_owned()), ..Behave::default() };
            band.children.push(fold_chevron(closed_key().child_text("chevron"), open, 12.0, rustam_style::Role::TextMuted.color()));
            band.children.push(text(closed_key().child_text("label"), trf("From closed tabs ({0})", &[&closed.len()]), rustam_style::Role::TextMuted.color(), 12.0, true));
            content.children.push(band);
            if open { for report in closed { content.children.push(self.card(&report.session, report, gallery)); } }
        }
        let mut scroll = Node::new(scroll_key(), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
        scroll.size.w = fill(); scroll.size.h = fill();
        scroll.children.push(content);
        self.select.built();
        let mut parts = vec![head];
        // With older reports: a line under the head says how many and a click on it scrolls to their «Archive».
        let older = list.len().saturating_sub(1);
        if older > 0 {
            let mut line = Node::new(older_key(), Kind::Row);
            line.size.w = fill();
            line.flex = Flex { gap: 6.0, align: Align::Center, ..Flex::default() };
            line.style.padding = Edges { left: PAD + 4.0, top: 0.0, right: PAD, bottom: 6.0 };
            line.style.fill = Some(Fills { normal: rustam_tree::Color { r: 0, g: 0, b: 0, a: 0 }, hover: Some(rustam_style::Role::Hover.color()), pressed: Some(rustam_style::Role::Pressed.color()), disabled: None, selected: None });
            line.behave = Behave { hover: true, click: true, cursor: Cursor::Hand, tooltip: Some(tr("Go to the Archive").into_owned()), ..Behave::default() };
            let what = if older == 1 { tr("1 older report ↓").into_owned() } else { trf("{0} older reports ↓", &[&older]) };
            line.children.push(text(older_key().child_text("text"), what, rustam_style::Role::Accent.color(), 12.0, false));
            parts.push(line);
        }
        parts.push(scroll);
        panel(panel_key(), Some(width), parts)
    }
}

/// The time of a report from its id (`<milliseconds>-<nnn>`), in local time: "26 Nov 02:41".
fn when(id: &str) -> String {
    use chrono::TimeZone;
    id.split('-').next().and_then(|ms| ms.parse::<i64>().ok())
        .and_then(|ms| chrono::Local.timestamp_millis_opt(ms).single())
        .map_or_else(String::new, |t| t.format("%-d %b %H:%M").to_string())
}

/// The button over the terminal beside «Questions»: a dot while the session has a report the owner has not seen.
pub fn button(unread: bool, open: bool) -> Node {
    let mut n = icon_button(button_key(), &tr("Reports"));
    n.size.w = content_w();
    n.size.h = fixed(22.0);
    n.flex.gap = 5.0;
    n.style.padding = Edges { left: 8.0, top: 0.0, right: 8.0, bottom: 0.0 };
    // On exactly while the panel shows the reports; the dot of a new one is apart from it.
    n.style.fill = Some(super::widgets::toggle_fill(open));
    n.behave.tooltip = Some(if open { tr("Hide the reports") } else if unread { tr("Show the reports: a new one came") } else { tr("Show the reports") }.into_owned());
    if let Some(label) = n.children.first_mut() && let Kind::Leaf(Leaf::Text(spec)) = &mut label.kind { for s in &mut spec.spans { s.color = rustam_style::Role::Text.color(); s.size = 12.0; } }
    if unread {
        let mut dot = Node::new(dot_key(), Kind::Row);
        dot.size.w = fixed(8.0); dot.size.h = fixed(8.0);
        dot.style.radius = 4.0;
        dot.style.fill = plate(rustam_style::Role::Accent.color());
        n.children.push(dot);
    }
    n
}

/// The steps of `--script` for the panel. Reports are counted from 0 in the panel's order (0: the newest).
#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    /// `report-toggle`: the button over the terminal.
    Toggle,
    /// `report-show PATH`: the report of the JSON file comes for the shown session, as `rustam-ctl report` gives it.
    Show(PathBuf),
    /// `report-section R S`: section S of report R folds or unfolds.
    Section(usize, usize),
    /// `report-archive`: «Archive» folds or unfolds.
    Archive,
    /// `report-unfold R`: the title of archived report R.
    Unfold(usize),
    /// `report-image R S I`: picture I of section S of report R opens in the viewer.
    Image(usize, usize, usize),
    /// `report-remove R`: «×» of report R.
    Remove(usize),
    /// `report-image-menu R S I`: the right button on picture I of section S of report R (its menu: Copy image, Copy path).
    ImageMenu(usize, usize, usize),
}
pub fn parse_step(part: &str) -> Option<Result<Step, String>> {
    let part = part.trim();
    let (word, rest) = part.split_once(' ').map_or((part, ""), |(w, r)| (w, r.trim()));
    let numbers = |n: usize| -> Result<Vec<usize>, String> {
        let got: Vec<&str> = rest.split_whitespace().collect();
        if got.len() != n { return Err(format!("{word}: {n} numbers expected")); }
        got.iter().map(|g| g.parse::<usize>().map_err(|_| format!("{word}: not a number: {g}"))).collect()
    };
    Some(match word {
        "report-toggle" => Ok(Step::Toggle),
        "report-show" if !rest.is_empty() => Ok(Step::Show(PathBuf::from(rest))),
        "report-show" => Err("report-show: PATH expected".into()),
        "report-section" => numbers(2).map(|n| Step::Section(n[0], n[1])),
        "report-archive" => Ok(Step::Archive),
        "report-unfold" => numbers(1).map(|n| Step::Unfold(n[0])),
        "report-image" => numbers(3).map(|n| Step::Image(n[0], n[1], n[2])),
        "report-image-menu" => numbers(3).map(|n| Step::ImageMenu(n[0], n[1], n[2])),
        "report-remove" => numbers(1).map(|n| Step::Remove(n[0])),
        _ => return None,
    })
}

/// Which panel stands right of the terminal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Right { Questions, Reports, Chat }

impl Ui {
    /// Where the reports are (`<state>/rustam/report`, from `main`); without it the window has no reports.
    pub fn set_report_root(&mut self, root: Option<PathBuf>) { self.reports.set_root(root); }
    /// Join the loop: the root is made and watched, the store's worker starts and reads it once. Every read after this is
    /// the worker's (the watch's changes go to it straight): the window's loop only takes what it read
    /// (`take_reports`).
    pub(super) fn report_attach(&mut self, handle: &LoopHandle<'static, Win>) {
        let Some(root) = self.reports.root.clone() else { return };
        if let Err(e) = std::fs::create_dir_all(&root) { eprintln!("rustam: reports: {}: {e}", root.display()); return; }
        let inbox = self.reports.inbox.clone();
        let worker = match Worker::spawn(handle, root.clone(), move |read| inbox.borrow_mut().push(read)) {
            Ok(worker) => worker,
            Err(e) => { eprintln!("rustam: reports: worker: {e}"); return; }
        };
        let jobs = worker.sender();
        match ReportWatch::new(handle, &root, move |change| { let _ = jobs.send(match change { ReportChange::Session(s) => Job::Session(s), ReportChange::All => Job::All }); }) {
            Ok(watch) => self.reports.watch = Some(watch),
            Err(e) => eprintln!("rustam: reports: watch: {e}"),
        }
        worker.send(Job::Start);
        self.reports.worker = Some(worker);
        self.reports.local = None;
    }
    /// What the watch said since the loop last woke: the sessions named are read again; a new report opens the panel of
    /// its session (the questions stay over it while they are open), and one for another session says so in a toast.
    pub(super) fn take_reports(&mut self, cx: &mut Cx) {
        let reads = std::mem::take(&mut *self.reports.inbox.borrow_mut());
        if reads.is_empty() { return; }
        let mut news = Vec::new();
        for read in reads { let session = read.session.clone(); if let Some(n) = self.reports.apply(read) { news.push((session, n)); } }
        // Reads that changed nothing (the start's empty folders, a folder read again as it was) lay nothing out.
        if news.is_empty() { return; }
        self.report_origins();
        let shown = super::view::selected_terminal(&self.model, &self.state).map(str::to_owned);
        for (session, ids) in news.into_iter().filter(|(_, ids)| !ids.is_empty()) {
            self.reports.opened.insert(session.clone());
            if shown.as_deref() == Some(session.as_str()) { continue; }
            let name = super::permission::name_of(&self.model, &session);
            // The reports of the session not seen yet: one notice of the lane tells them all, and a later one takes its
            // place (`notices.rs`).
            let unseen: Vec<&Report> = self.reports.list(&session).iter().filter(|r| !r.read).collect();
            let what = match unseen.as_slice() {
                [one] => trf("Report from {0}: {1}", &[&name, &one.input.title]),
                many => trf("{0} reports from {1}", &[&many.len().max(ids.len()), &name]),
            };
            self.notice(super::notices::News::Reports, &session, what);
        }
        self.rebuild(cx);
    }
    /// Which panel stands for the shown session: the questions while open for it, else the reports while open, else the
    /// chat while open (`chat.rs`).
    pub(super) fn right_panel(&self, session: &str) -> Option<Right> {
        if self.questions.open_for(session) { Some(Right::Questions) } else if self.reports.open_for(session) { Some(Right::Reports) }
        else if self.chat.open_for(session) { Some(Right::Chat) } else { None }
    }
    /// Before each layout, after the questions' own (`ask_prepare`): the reports panel stands when the questions do not,
    /// and what it shows is read once the window has room for it (`ask_prepare`).
    pub(super) fn report_prepare(&mut self, session: Option<&str>) {
        let right = session.and_then(|s| self.right_panel(s));
        self.reports.showing = right == Some(Right::Reports);
    }
    /// The panel and the buttons over the terminal (Questions and Reports side by side), for the view.
    pub(super) fn right_parts(&self) -> (Option<Node>, Vec<Node>) {
        let (questions, ask_button) = self.ask_parts();
        let Some(key) = self.questions.shown_session() else { return (questions, ask_button.into_iter().collect()) };
        // The reader of a saved conversation: its own panel (`ask/kept.rs`), the reports of the session that ran it.
        if self.shown_reader().is_some() {
            let reports = self.report_session().filter(|_| self.reports.showing).map(|s| self.reports.panel(s, &self.closed_reports(s), self.state.shown_ask(), &self.gallery));
            return (questions.or(reports).or_else(|| self.chat_panel()), self.reader_buttons());
        }
        let session = key;
        let reports = self.reports.showing.then(|| self.reports.panel(session, &self.closed_reports(session), self.state.shown_ask(), &self.gallery));
        // A tab whose program ended (its held screen or its card) asks nothing any more: its bar has «Reports» alone, while
        // it has reports. An open panel the window had no room for keeps its buttons as they are: a click on one is the
        // owner's asking, and it stands.
        if self.ended_session() == Some(session) { return (reports, self.held_buttons(session)); }
        (questions.or(reports).or_else(|| self.chat_panel()), self.right_buttons(session, ask_button))
    }
    /// The reports of the closed tabs of the shown session's project, newest first: written in a session that ran no
    /// Claude Code (by their origin, or the journal for an old one) in this project's folder, whose tab is gone (no live
    /// tab, no ended tab and no held screen is that session's).
    pub(super) fn closed_reports(&self, session: &str) -> Vec<&Report> {
        let row = self.model.sessions.iter().find(|r| r.terminal.as_deref() == Some(session))
            .or_else(|| self.model.sessions.iter().find(|s| Some(s.id) == self.state.selected_session && s.project_id == self.state.selected_project));
        let Some(dir) = row.and_then(|row| self.model.projects.iter().find(|p| p.id == row.project_id)).map(|p| p.dir.to_string_lossy().into_owned()).filter(|d| !d.is_empty()) else { return Vec::new() };
        let tabbed = |s: &str| s == session || self.state.held.as_ref().is_some_and(|h| h.session == s)
            || self.model.sessions.iter().any(|r| r.terminal.as_deref() == Some(s) || r.card.as_ref().is_some_and(|c| c.session == s));
        let mut out: Vec<&Report> = self.reports.lists.iter().filter(|(s, _)| !tabbed(s)).flat_map(|(_, list)| list.iter())
            .filter(|r| self.reports.conversation_of(r).is_none() && r.input.origin.as_ref().and_then(|o| o.project.as_deref()) == Some(dir.as_str()))
            .collect();
        out.sort_by(|a, b| b.id.cmp(&a.id));
        out
    }
    /// The bar's buttons of a session that asks nothing any more (an ended tab, the reader of its conversation):
    /// «Reports» alone, while it has reports.
    fn held_buttons(&self, session: &str) -> Vec<Node> {
        let has = !self.reports.list(session).is_empty();
        has.then(|| button(self.reports.unread(session), self.reports.showing)).into_iter().collect()
    }
    /// The session of an ended tab the selected row stands for: the one whose last screen the tab holds (`view::holds`),
    /// or, with no screen held, the one its card names (a tab without a record of its conversation shows the card).
    pub(super) fn ended_session(&self) -> Option<&str> {
        let row = self.model.sessions.iter().find(|s| Some(s.id) == self.state.selected_session && s.project_id == self.state.selected_project)?;
        if row.terminal.is_some() { return None; }
        if let Some(held) = self.state.held.as_ref().filter(|_| super::view::holds(&self.state, row)) { return Some(held.session.as_str()); }
        row.card.as_ref().map(|card| card.session.as_str())
    }
    /// The session whose reports the right panel shows: the shown session's own; for the reader of a conversation, the one
    /// with reports that ran it (the reports live under the rustam session's id, the reader knows the conversation's; the
    /// journal links the two).
    pub(super) fn report_session(&self) -> Option<&str> {
        let key = self.questions.shown_session()?;
        match super::ask::reader_conversation(key) { Some(conversation) => self.reports.of_conversation(conversation), None => Some(key) }
    }
    /// The buttons of the reader's bar, in the order of a live tab's: «Questions» while its conversation has a set,
    /// «Reports» while the session that ran it has reports, «Chat» while it has a file. The bar and its measure are made
    /// of these same nodes (`right_parts`, `right_least`).
    fn reader_buttons(&self) -> Vec<Node> {
        let mut out: Vec<Node> = self.kept_button().into_iter().collect();
        if let Some(session) = self.report_session() { out.push(button(self.reports.unread(session), self.reports.showing)); }
        out.extend(self.chat_button());
        out
    }
    /// Before each layout: the origin of each report not completed by the current rule (`Origin::done`) is completed
    /// once and written into its file by the worker (the report store is its own index). The conversation is the one the
    /// session ran when it wrote the report: the one `rustam-ctl report` wrote (the caller's own), else the journal's —
    /// asked once per session by the client's worker (the answer comes as `SessionEvent::Journal`, `Reports::learn`
    /// keeps it) — the last `claude-session` record not after the report's time. The live tab's conversation is never
    /// taken for it: after a `/clear` or a new `claude` the tab runs another one. The folder: the live tab's project, else
    /// the journal's. A journal with no record of the session tells nothing: a report without a conversation of its own
    /// is then left unchecked, and asked again at the next start.
    pub(super) fn report_links(&mut self) { self.report_origins(); }
    fn report_origins(&mut self) {
        if self.reports.unchecked.is_empty() { return; }
        let sessions: Vec<String> = self.reports.unchecked.iter().cloned().collect();
        for session in sessions {
            match self.reports.journal.get(&session) {
                Some(Some(_)) => {}
                Some(None) => continue,
                None => { self.reports.journal.insert(session.clone(), None); self.read_journal(&session); continue; }
            }
            let row = self.model.sessions.iter().find(|r| r.terminal.as_deref() == Some(session.as_str()));
            let tab_dir = row.and_then(|row| self.model.projects.iter().find(|p| p.id == row.project_id)).map(|p| p.dir.to_string_lossy().into_owned()).filter(|d| !d.is_empty());
            let todo: Vec<(String, Origin)> = self.reports.list(&session).iter()
                .filter(|r| !r.input.origin.as_ref().is_some_and(Origin::done) && !self.reports.completing.contains(&(session.clone(), r.id.clone())))
                .filter_map(|r| {
                    let had = r.input.origin.clone().unwrap_or_default();
                    // The command's own conversation stands. A window of the first rule kept it too, or put the tab's
                    // conversation at the time of its check in its place: that one is replaced only when the journal
                    // shows the session learned it after the report was written; a conversation the journal does not
                    // know (the command's, from a `claude` started by hand) or ran by then stands (hour-crit-06 B5).
                    let own = had.conversation.clone().filter(|c| !had.checked || !self.reports.learned_after(r, c));
                    let journaled = self.reports.journaled(r);
                    let conversation = match (own, journaled) {
                        (Some(own), _) => Some(own),
                        (None, Some((conversation, _))) => conversation.map(str::to_owned),
                        (None, None) => return None,
                    };
                    let project = had.project.or_else(|| tab_dir.clone()).or_else(|| journaled.and_then(|(_, cwd)| cwd.map(str::to_owned)));
                    Some((r.id.clone(), Origin { session: session.clone(), conversation, project, checked: true, rule: store::ORIGIN_RULE }))
                }).collect();
            for (id, origin) in todo {
                // In memory at once (the reader and «From closed tabs» go by it); on disk by the worker.
                if let Some(r) = self.reports.lists.get_mut(&session).and_then(|l| l.iter_mut().find(|r| r.id == id)) { r.input.origin = Some(origin.clone()); }
                self.reports.completing.insert((session.clone(), id.clone()));
                self.reports.job(Job::Origin(session.clone(), id, origin));
            }
            self.reports.unchecked.remove(&session);
        }
    }
    /// «Questions» and «Reports»: the first items of the bar's icon flow, each an item of its own, so in a bar too narrow
    /// for both «Reports» goes whole to the line the bar's clip does not show and «Questions» stays. (As one row of both,
    /// the row was one item wider than the flow's line and the clip cut «Reports» to a sliver at its edge.)
    fn right_buttons(&self, session: &str, ask_button: Option<Node>) -> Vec<Node> {
        let mut buttons: Vec<Node> = ask_button.into_iter().collect();
        buttons.push(button(self.reports.unread(session), self.reports.showing));
        // «Chat» for a session with a conversation (`chat.rs`).
        buttons.extend(self.chat_button());
        buttons
    }
    /// The least the work area keeps, the right panel open or not, is what the bar over the shown live terminal needs for
    /// its buttons, laid out from the same nodes the bar is made of (`bar::least_row`), so a longer label or another
    /// button moves it with them; a layout that changes none of it measures nothing. The open reader's bar is measured the
    /// same way from its own nodes (`reader::bar_least_row`: Resume, «Reports», ⋯), and an ended tab's from its bar and
    /// its "Resume" and "Remove" (`bar::ended_ladder_row`). None shown: 0.
    pub(super) fn right_least(&mut self, session: Option<&str>, cx: &mut Cx) {
        let row = session.and_then(|s| self.model.sessions.iter().find(|r| r.terminal.as_deref() == Some(s)));
        let node = row.zip(session).and_then(|(row, session)| {
            let ask = super::ask::button(self.questions.count(session), self.questions.showing);
            let own = row.own.as_ref()?;
            Some(super::bar::ladder_row(row, own, self.state.bars.get(session), self.right_buttons(session, Some(ask))))
        }).or_else(|| self.ended_least())
            .or_else(|| self.reader.row().map(|_| super::reader::bar_least_row(if self.shown_reader().is_some() { self.reader_buttons() } else { Vec::new() })));
        // No bar of a live session, an ended tab or a reader (none shown): the work area keeps its plain least, not
        // the bar measured for what was shown before; that one is measured afresh when it is shown again.
        let Some(node) = node else {
            self.state.bar_least = 0.0;
            self.state.bar_icons = 0.0;
            self.state.bar_ladder = BarLadder::default();
            self.state.measured.bar = None;
            return;
        };
        let scale = self.state.scale120.max(1);
        // Measured again only when the bar's content or the scale changed (`ViewState::measured`).
        if self.state.measured.bar.as_ref().is_some_and(|(last, at)| *at == scale && *last == node) { return; }
        self.state.measured.bar = Some((node.clone(), scale));
        let measure = super::text::TextMeasure::new(cx, &self.measures);
        (self.state.bar_least, self.state.bar_icons, self.state.bar_ladder) = super::bar::measure_steps(&node, scale, &measure);
    }
    /// The least of the work area of an ended tab: its held last screen or its card (the same bar),
    /// as the view shows them (`view.rs`: a screen before the reader, the reader before the card).
    fn ended_least(&self) -> Option<Node> {
        let row = self.model.sessions.iter().find(|s| Some(s.id) == self.state.selected_session && s.project_id == self.state.selected_project)?;
        if row.terminal.is_some() { return None; }
        let resume = self.resume_shown()?;
        Some(super::bar::ended_ladder_row(row, self.held_buttons(self.ended_session()?), &resume))
    }
    /// The pictures the panel shows now (the unfolded sections of the shown reports), for the gallery's prepare.
    pub(super) fn report_images(&self) -> Vec<PathBuf> {
        let Some(session) = self.report_session().filter(|_| self.reports.showing) else { return Vec::new() };
        let r = &self.reports;
        let archive = r.archive.contains(session);
        let closed = if r.closed_open.contains(session) { self.closed_reports(session) } else { Vec::new() };
        r.list(session).iter()
            .filter(|x| !r.archived(session, &x.id) || archive && r.expanded.contains(&(x.session.clone(), x.id.clone())))
            .chain(closed.into_iter().filter(|x| r.unfolded(&x.session, &x.id)))
            .flat_map(|x| x.input.sections.iter().enumerate().filter(|(s, _)| r.section_open(x, *s)).flat_map(|(_, sec)| sec.images.iter().map(PathBuf::from)))
            .collect()
    }
    /// The reports' button and «×»: the panel closes, or opens in place of the questions (closing them).
    fn report_toggle(&mut self) -> bool {
        let Some(session) = self.questions.shown_session().map(str::to_owned) else { return false };
        if self.reports.showing {
            self.reports.opened.remove(&session);
        } else {
            // Opened, or open where the window had no room for it: the click is the owner's asking, it stands.
            self.ask_close_for_reports(&session);
            self.chat_close(&session);
            self.ask_insist(&session);
            self.reports.opened.insert(session);
        }
        true
    }
    /// The questions' button opens them: the reports close for the session.
    pub(super) fn report_close(&mut self, session: &str) { self.reports.opened.remove(session); }
    /// The session's unit went: its reports go with its folder.
    /// The selection of the panel's text (`read_select.rs`): the left button presses, drags and lets go on it (the tree
    /// still gets each, so a click without a move is a click on a link or a heading, and a drag lets the tree's press
    /// go); the right button opens the text's
    /// menu (Copy, Select All); Ctrl+C copies the selection while the keyboard is not in the terminal. True when taken.
    /// The point is on the shown reports panel: a press there takes the keyboard for the panel's text (`report_event`).
    pub(super) fn report_at(&self, x: f64, y: f64) -> bool {
        let Some(session) = self.questions.shown_session() else { return false };
        self.right_panel(session) == Some(Right::Reports) && rustam_tree::hit(&self.laid, self.point(x, y)).contains(&panel_key())
    }
    pub(super) fn report_event(&mut self, ev: &InputEvent, cx: &mut Cx) -> bool {
        let Some(session) = self.questions.shown_session().map(str::to_owned) else { return false };
        if self.right_panel(&session) != Some(Right::Reports) { return false; }
        let scale = self.state.scale120;
        match ev {
            InputEvent::PointerButton { x, y, button, pressed: true } => {
                let p = self.point(*x, *y);
                if !rustam_tree::hit(&self.laid, p).contains(&panel_key()) { return false; }
                self.keys_off_terminal();
                match *button {
                    0x110 => { if self.reports.select.press(&self.laid, p, ((*x, *y), cx.now(), self.press_kind()), scale, false, cx) { self.rebuild(cx); } false }
                    0x111 => { self.open_report_menu(p, cx); true }
                    _ => false,
                }
            }
            InputEvent::PointerMove { x, y } if self.reports.select.held() => {
                let p = self.point(*x, *y);
                // A press that drags the selection is no click any more: the tree lets its press go (a link or a heading
                // under the release is not clicked).
                if self.reports.select.drag_to(&self.laid, p, scale, cx) { self.state.tree.pressed = None; self.rebuild(cx); }
                false
            }
            InputEvent::PointerButton { button: 0x110, pressed: false, .. } if self.reports.select.held() => {
                let (changed, text) = self.reports.select.release();
                if let Some(text) = text { cx.copy(Board::Primary, text); }
                if changed { self.rebuild(cx); }
                false
            }
            InputEvent::Key { unshifted: 0x63, mods, pressed: true, .. } if mods.ctrl && !mods.alt && !mods.logo && !self.term_keys() => {
                let Some(text) = self.reports.select.selected() else { return false };
                cx.copy(Board::Clipboard, text);
                true
            }
            _ => false,
        }
    }
    /// One selection in the window, at the part the last press went to: a press of a pointer button outside the panel, or
    /// a key other than Ctrl+C and the modifiers (the panel takes no other key, so it went to another part), takes the
    /// panel's selection away; Ctrl+C then copies what that part selected. Its own text menu (Copy, Select All) is the
    /// panel's. Seen before any part of the window takes the input (`Ui::event`); takes nothing.
    pub(super) fn report_select_elsewhere(&mut self, ev: &InputEvent, cx: &mut Cx) {
        if self.menu.as_ref().is_some_and(|m| m.target == super::menu::Target::Report) { return; }
        let elsewhere = match ev {
            InputEvent::PointerButton { x, y, pressed: true, .. } => {
                !(self.reports.showing && rustam_tree::hit(&self.laid, self.point(*x, *y)).contains(&panel_key()))
            }
            InputEvent::Key { keysym, unshifted, mods, pressed: true, .. } => {
                let modifier = matches!(keysym, 0xffe1..=0xffee | 0xfe01..=0xfe0f);
                let copy = *unshifted == 0x63 && mods.ctrl && !mods.alt && !mods.logo;
                !modifier && !copy
            }
            _ => false,
        };
        if elsewhere && self.reports.select.clear() { self.rebuild(cx); }
    }
    /// The selection of the right panel shown: the chat's when it stands, else the reports'. The text's menu serves both.
    fn right_select(&mut self) -> &mut ReadSelect {
        let chat = self.questions.shown_session().is_some_and(|s| self.right_panel(s) == Some(Right::Chat));
        if chat { &mut self.chat.select } else { &mut self.reports.select }
    }
    /// The menu of the panel's text at the device point `at`: Copy (dimmed without a selection), Select All. The chat's
    /// text has the same menu (`chat.rs`).
    pub(super) fn open_report_menu(&mut self, at: rustam_tree::Point, cx: &mut Cx) {
        let copy = self.right_select().selected().is_some();
        self.show_menu(super::menu::Menu { anchor: at, around: None, target: super::menu::Target::Report, items: vec![super::menu::item(tr_key("Copy"), super::menu::Act::ReportCopy, copy), super::menu::item(tr_key("Select All"), super::menu::Act::ReportSelectAll, true)], actions: false, width: super::menu::WIDTH, finger: false, sub: None });
        self.rebuild(cx);
    }
    /// An item of the text's menu.
    pub(super) fn report_menu_act(&mut self, act: super::menu::Act, cx: &mut Cx) {
        match act {
            super::menu::Act::ReportCopy => { if let Some(text) = self.right_select().selected() { cx.copy(Board::Clipboard, text); } }
            super::menu::Act::ReportSelectAll if self.right_select().select_all() => {
                if let Some(text) = self.right_select().selected() { cx.copy(Board::Primary, text); }
                self.rebuild(cx);
            }
            _ => {}
        }
    }
    /// Whether the text the panel's menu was opened on is still shown.
    pub(super) fn report_menu_holds(&self) -> bool { self.questions.shown_session().is_some_and(|s| matches!(self.right_panel(s), Some(Right::Reports | Right::Chat))) }
    /// A click on the panel or its button. `None`: not the panel's key.
    pub(super) fn report_click(&mut self, key: Key, cx: &mut Cx) -> Option<bool> {
        if key == button_key() || key == close_key() { return Some(self.report_toggle()); }
        if !self.reports.showing { return None; }
        let session = self.report_session()?.to_owned();
        if key == older_key() || key == older_key().child_text("text") {
            // The older reports unfold under their «Archive», laid out, and the band is brought to the panel's top.
            self.reports.archive.insert(session);
            self.rebuild(cx);
            self.report_to_archive();
            return Some(true);
        }
        if key == archive_key() {
            if !self.reports.archive.remove(&session) { self.reports.archive.insert(session); }
            return Some(true);
        }
        let link = self.reports.links.borrow().get(&key).cloned();
        if let Some(target) = link { self.reports.open_link(&target); return Some(false); }
        if key == closed_key() {
            if !self.reports.closed_open.remove(&session) { self.reports.closed_open.insert(session); }
            return Some(true);
        }
        // The session's own reports, and those of the closed tabs while their band is unfolded: each by its own session.
        let mut reports: Vec<(String, String, usize)> = self.reports.list(&session).iter().map(|r| (r.session.clone(), r.id.clone(), r.input.sections.len())).collect();
        if self.reports.closed_open.contains(&session) {
            reports.extend(self.closed_reports(&session).iter().map(|r| (r.session.clone(), r.id.clone(), r.input.sections.len())));
        }
        for (session, id, sections) in &reports {
            if key == remove_key(session, id) { self.reports.remove(session, id); return Some(true); }
            if key == title_key(session, id) && self.reports.archived(session, id) {
                let key = (session.clone(), id.clone());
                if !self.reports.expanded.remove(&key) { self.reports.expanded.insert(key); }
                return Some(true);
            }
            for s in 0..*sections {
                if key == heading_key(session, id, s) { self.reports.flip(session, id, s); return Some(true); }
            }
        }
        if let Some((paths, i)) = self.report_image_at(key) {
            self.gallery_open(paths, i, cx);
            return Some(true);
        }
        None
    }
    /// The pictures of the section whose thumbnail `key` is, and which of them it is: of the session's own reports, and of
    /// the closed tabs' while their band is unfolded (`gallery.rs` opens the viewer or the picture's menu on it).
    pub(super) fn report_image_at(&self, key: Key) -> Option<(Vec<PathBuf>, usize)> {
        if !self.reports.showing { return None; }
        let session = self.report_session()?;
        let closed = if self.reports.closed_open.contains(session) { self.closed_reports(session) } else { Vec::new() };
        self.reports.list(session).iter().chain(closed).find_map(|r| r.input.sections.iter().enumerate().find_map(|(s, sec)| {
            let at = super::gallery::hit(images_key(&r.session, &r.id, s), key, sec.images.len())?;
            Some((sec.images.iter().map(PathBuf::from).collect(), at))
        }))
    }
    /// The «N older reports ↓» line: the panel scrolls so the «Archive» band stands at its top (as far as the panel goes).
    fn report_to_archive(&mut self) -> bool {
        let (Some(view), Some(band)) = (self.laid.get(scroll_key()), self.laid.get(archive_key())) else { return false };
        let offset = self.state.tree.scroll.get(&scroll_key()).copied().unwrap_or_default().y;
        let most = view.content_size.map_or(i32::MAX, |c| (c.h - view.inner.h).max(0));
        let wanted = (band.rect.y - view.inner.y + offset).clamp(0, most);
        if wanted == offset { return false; }
        self.state.tree.scroll.insert(scroll_key(), rustam_tree::Offset { x: 0, y: wanted });
        true
    }
    /// A step of `--script`.
    pub(super) fn script_report(&mut self, step: Step, cx: &mut Cx) -> (usize, u64) {
        // The toggle is the panel's (a reader's too); the rest is of the reports shown.
        if step == Step::Toggle { let done = self.report_toggle(); return if done { self.rebuild(cx) } else { (0, 0) }; }
        let Some(session) = self.report_session().map(str::to_owned) else { return (0, 0) };
        let id_at = |ui: &Ui, r: usize| ui.reports.nth(&session, r).map(|x| x.id.clone());
        let done = match step {
            Step::Toggle => self.report_toggle(),
            Step::Show(path) => {
                let Some(root) = self.reports.root.clone() else { return (0, 0) };
                let input = match std::fs::read(&path).map_err(|e| e.to_string()).and_then(|b| store::parse_input(&b)) {
                    Ok(input) => input,
                    Err(e) => { eprintln!("rustam: script: report-show {}: {e}", path.display()); return (0, 0); }
                };
                if let Err(e) = store::write_report(&root, &session, &input, std::time::SystemTime::now()) { eprintln!("rustam: script: report-show: {e}"); return (0, 0); }
                self.reports.job(Job::Session(session.clone()));
                self.take_reports(cx);
                true
            }
            Step::Section(r, s) => match id_at(self, r) { Some(id) => { self.reports.flip(&session, &id, s); true } None => false },
            Step::Archive => self.report_click(archive_key(), cx).unwrap_or(false),
            Step::Unfold(r) => match id_at(self, r) { Some(id) => self.report_click(title_key(&session, &id), cx).unwrap_or(false), None => false },
            Step::Remove(r) => match id_at(self, r) { Some(id) => { self.reports.remove(&session, &id); true } None => false },
            Step::Image(r, s, i) => {
                let images = self.reports.nth(&session, r).and_then(|x| x.input.sections.get(s)).map(|sec| sec.images.clone()).unwrap_or_default();
                if i >= images.len() { return (0, 0); }
                self.gallery_open(images.into_iter().map(PathBuf::from).collect(), i, cx);
                true
            }
            Step::ImageMenu(r, s, i) => {
                let Some(report) = self.reports.nth(&session, r) else { return (0, 0) };
                let strip = images_key(&report.session, &report.id, s);
                return self.script_thumb_menu(strip, i, cx);
            }
        };
        if !done { return (0, 0); }
        self.rebuild(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::SystemTime;
    use rustam_data::report::{Input, Table};
    use super::super::foreign::tests::{Rig, click, rig};
    use super::super::model::SessionRow;
    use super::super::view::session_key;

    type Opened = Rc<RefCell<Vec<String>>>;
    fn section(heading: &str, open: bool) -> Section { Section { heading: heading.into(), open, text: Some("See https://example.org/a, and /tmp/x.log.".into()), list: vec!["one ~/notes.txt".into(), "two".into()], table: Some(Table { head: vec!["Name".into(), "Value".into()], rows: vec![vec!["a".into(), "1".into()], vec!["b".into(), "/etc/hosts".into()]] }), images: Vec::new() } }
    fn input(title: &str) -> Input { Input { title: title.into(), summary: Some("All done.".into()), sections: vec![section("Open part", true), section("Folded part", false)], origin: None } }
    /// The rig's window with report and ask roots of its own, session 1 ("s1") shown, "s4" (a shell) in the column, and
    /// the links it opens recorded.
    fn window(name: &str) -> (Rig, PathBuf, Opened) {
        let mut r = rig(name);
        // The tests' journal knows no session (each test that needs one gives its own: `journal`).
        r.ui.link.hooks.journal = Box::new(|_| Ok(None));
        let root = r.scratch.join("report");
        std::fs::create_dir_all(&root).unwrap();
        r.ui.reports.set_root(Some(root.clone()));
        r.ui.questions.set_root(Some(r.scratch.join("ask")));
        let mut model = r.ui.model.clone();
        let shell = SessionRow { id: 4, name: "shell".into(), terminal: Some("s4".into()), claude: None, ..model.sessions[0].clone() };
        model.sessions.push(shell);
        r.ui.apply_model(model, &mut r.cx);
        let opened = Opened::default();
        let log = opened.clone();
        r.ui.reports.opener = Some(Box::new(move |target| log.borrow_mut().push(target.to_owned())));
        click(&mut r, session_key(1));
        (r, root, opened)
    }
    fn report(r: &mut Rig, root: &std::path::Path, session: &str, input: &Input) -> String { report_at(r, root, session, input, SystemTime::now()) }
    fn report_at(r: &mut Rig, root: &std::path::Path, session: &str, input: &Input, at: SystemTime) -> String {
        let id = store::write_report(root, session, input, at).unwrap();
        r.ui.reports.job(Job::Session(session.into()));
        r.ui.take_reports(&mut r.cx);
        id
    }
    fn laid(r: &Rig, key: Key) -> bool { r.ui.laid.get(key).is_some() }
    /// The drawn chevron under `chevron_key` and every text leaf under `control`, which must carry no triangle glyph.
    fn chevron_and_texts(r: &Rig, control: Key, chevron_key: Key) -> (Option<super::super::icons::Chevron>, Vec<String>) {
        fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
        fn texts(n: &Node, out: &mut Vec<String>) {
            if let Kind::Leaf(Leaf::Text(spec)) = &n.kind { out.push(spec.spans.iter().map(|s| s.text.as_str()).collect()); }
            for c in &n.children { texts(c, out); }
        }
        let kind = match find(&r.ui.root, chevron_key).map(|n| &n.kind) { Some(Kind::Leaf(Leaf::Image(spec))) => super::super::icons::Chevron::of(&spec.source), _ => None };
        let mut out = Vec::new();
        texts(find(&r.ui.root, control).expect("the control is in the tree"), &mut out);
        assert!(out.iter().all(|t| !t.contains(['▸', '▾', '▴', '◂', '▼', '▶', '▲', '◀'])), "a triangle glyph in {out:?}");
        (kind, out)
    }

    /// The right button on a report's thumbnail opens the picture's menu (not the text's): "Copy image" puts the picture on
    /// the clipboard in its own type and as PNG (a JPEG made PNG) with a toast, "Copy path" its path. In the viewer the right
    /// button on the picture opens the same menu; on the backdrop beside it nothing. On the panel's text the text's menu
    /// stays.
    #[test]
    fn the_right_button_on_a_picture_opens_its_menu_and_copies_it() {
        use super::super::script::ScriptAction;
        use super::super::gallery::Step as G;
        use crate::app::Content;
        let (mut r, root, _) = window("report-image-menu");
        let png = super::super::gallery::tests::png(&r.scratch, "shot.png", 40, 30);
        let jpeg = r.scratch.join("photo.jpg");
        std::fs::write(&jpeg, include_bytes!("../../assets/testdata/red-4x3.jpg")).unwrap();
        let mut with_images = input("Pictures");
        with_images.sections[0].images = vec![png.display().to_string(), jpeg.display().to_string()];
        let id = report(&mut r, &root, "s1", &with_images);
        // The report shows the copies the store made of its pictures (`store::write_report`): their paths are copied.
        let stored = store::read_reports(&root, "s1").0[0].input.sections[0].images.clone();
        let (png, jpeg) = (std::path::PathBuf::from(&stored[0]), std::path::PathBuf::from(&stored[1]));
        assert!([&png, &jpeg].iter().all(|p| p.starts_with(root.join("s1").join("images"))), "{stored:?}");
        let menu = |r: &Rig| r.ui.menu.as_ref().map(|m| (m.target, m.items.iter().map(|i| (i.label, i.act.is_some())).collect::<Vec<_>>()));
        let image_menu = Some((super::super::menu::Target::Image, vec![("Copy image", true), ("Copy path", true)]));
        assert!(laid(&r, images_key("s1", &id, 0).child_number(1)), "the thumbnail is laid");

        r.ui.run_script(ScriptAction::Report(Step::ImageMenu(0, 0, 1)), &mut r.cx);
        assert_eq!(menu(&r), image_menu, "the picture's menu, not the text's");
        r.ui.run_script(ScriptAction::MenuItem(0), &mut r.cx);
        // The ask takes its place among the copies first, then its picture comes with its ticket (here at once: the rig
        // has no loop).
        let asks = r.cx.take_copy_asks();
        let (crate::app::CopyAsk::ImageAsked(asked), crate::app::CopyAsk::Image(ticket, copy)) = (&asks[0], &asks[1]) else { panic!("an ask, then its picture: {asks:?}") };
        assert_eq!((asks.len(), asked), (2, ticket), "Copy image asks one picture, named by its ticket");
        assert_eq!((copy.mime, copy.path.clone()), ("image/jpeg", jpeg.clone()), "in the file's own type, with its path");
        assert_eq!(copy.bytes, std::fs::read(&jpeg).unwrap(), "the file's own bytes");
        let made = tiny_skia::Pixmap::decode_png(copy.png.as_deref().expect("a JPEG is made PNG too")).expect("a PNG");
        assert_eq!((made.width(), made.height()), (4, 3));
        assert!(r.ui.toasts.current().is_none(), "no toast before the clipboard took it");
        r.ui.event(InputEvent::ImageCopied, &mut r.cx);
        assert_eq!(r.ui.toasts.current().map(|(t, _)| t.to_owned()).as_deref(), Some("Image copied!"), "the toast when the window's clipboard took it");
        assert!(r.ui.menu.is_none(), "the choice closes the menu");

        r.ui.run_script(ScriptAction::Report(Step::ImageMenu(0, 0, 0)), &mut r.cx);
        r.ui.run_script(ScriptAction::MenuItem(1), &mut r.cx);
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, png.display().to_string())], "Copy path copies the path");
        assert!(r.cx.take_image_copies().is_empty());

        // The panel's text keeps its own menu.
        let time = r.ui.laid.get(report_key("s1", &id).child_text("time")).unwrap().inner;
        let (tx, ty) = (f64::from(time.x + time.w / 2), f64::from(time.y + time.h / 2));
        for pressed in [true, false] { r.ui.event(InputEvent::PointerButton { x: tx, y: ty, button: 0x111, pressed }, &mut r.cx); }
        assert_eq!(menu(&r).map(|(t, _)| t), Some(super::super::menu::Target::Report), "the text's menu on the text");
        r.ui.run_script(ScriptAction::MenuClose, &mut r.cx);

        // The viewer: the right button on its picture, then "Copy image" by the script's own step.
        r.ui.run_script(ScriptAction::Report(Step::Image(0, 0, 0)), &mut r.cx);
        assert!(r.ui.gallery_is_open());
        r.ui.run_script(ScriptAction::Gallery(G::Menu), &mut r.cx);
        assert_eq!(menu(&r), image_menu, "the viewer's picture has the same menu");
        r.ui.run_script(ScriptAction::Gallery(G::Copy), &mut r.cx);
        let copies = r.cx.take_image_copies();
        assert_eq!(copies.iter().map(|c| (c.mime, c.png.is_none(), c.path.clone())).collect::<Vec<_>>(), [("image/png", true, png.clone())], "a PNG is copied as it is");
        assert!(r.ui.gallery_is_open(), "the viewer stays open under the menu");
        // The backdrop beside the picture (its top left corner, in the margin) opens nothing.
        let corner = r.ui.laid.get(super::super::gallery::viewer_key()).unwrap().rect;
        for pressed in [true, false] { r.ui.event(InputEvent::PointerButton { x: f64::from(corner.x + 4), y: f64::from(corner.y + 4), button: 0x111, pressed }, &mut r.cx); }
        assert!(r.ui.menu.is_none(), "no menu off the picture");
    }
    /// w11-glyphs: two sessions' reports with the same id (written in the same millisecond) each keep their own fold of
    /// a section and their own unfolding in the archive, and «×» of one leaves the other's: the folds are kept by session
    /// and id, as the reports are.
    #[test]
    fn two_sessions_reports_of_one_id_keep_their_own_folds() {
        let mut reports = Reports::default();
        let of = |session: &str, id: &str| Report { session: session.into(), id: id.into(), input: input("Same"), read: true };
        for s in ["s1", "s4"] { reports.lists.insert(s.into(), vec![of(s, "1000"), of(s, "2000")]); }
        reports.flip("s1", "2000", 0);
        assert!(!reports.section_open(&of("s1", "2000"), 0), "the flipped section folds");
        assert!(reports.section_open(&of("s4", "2000"), 0), "the other session's report of that id keeps its own");
        assert!(reports.archived("s1", "1000") && !reports.unfolded("s1", "1000") && !reports.unfolded("s4", "1000"));
        reports.expanded.insert(("s1".into(), "1000".into()));
        assert!(reports.unfolded("s1", "1000") && !reports.unfolded("s4", "1000"), "unfolded in the archive of its own session only");
        reports.flip("s4", "2000", 1);
        reports.remove("s1", "2000");
        assert!(reports.section_open(&of("s4", "2000"), 1) != input("Same").sections[1].open, "«×» of s1's report keeps s4's fold");
        reports.remove("s1", "1000");
        assert_eq!(reports.expanded.len(), 0);
    }
    /// A journal that has a record of each named session, with the conversations it learned at their times; the
    /// sessions it was asked of.
    fn journal(r: &mut Rig, known: Vec<(&'static str, Vec<(SystemTime, &'static str)>)>) -> Opened {
        let asked = Opened::default();
        let log = asked.clone();
        r.ui.link.hooks.journal = Box::new(move |session| {
            log.borrow_mut().push(session.to_owned());
            Ok(known.iter().find(|(s, _)| *s == session).map(|(_, learned)| rustam_client::journal::SessionRecord {
                id: session.into(), started: None, program: None, cwd: None, launch_name: None, pid: None,
                claude_session_id: learned.last().map(|(_, c)| (*c).to_owned()), claude_sessions: learned.iter().map(|(t, c)| (*t, (*c).to_owned())).collect(),
                state: None, alive: None, ended: None, last_screen: None }))
        });
        asked
    }

    #[test]
    fn links_are_found_in_a_line_with_their_punctuation_left_as_text() {
        let p = pieces("See https://a.org/x, (/tmp/f.log) and ~/n.txt. Not / or // or http:// alone");
        assert_eq!(p, vec![Piece::Words("See ".into()), Piece::Link("https://a.org/x".into()), Piece::Words(", (".into()), Piece::Link("/tmp/f.log".into()),
            Piece::Words(") and ".into()), Piece::Link("~/n.txt".into()), Piece::Words(". Not / or // or http:// alone".into())]);
        assert_eq!(pieces("plain words"), vec![Piece::Words("plain words".into())]);
        assert!(pieces("").is_empty());
    }

    #[test]
    fn a_new_report_opens_the_panel_with_a_dot_until_shown_and_marks_it_read() {
        let (mut r, root, _) = window("report-open");
        assert!(laid(&r, button_key()) && !laid(&r, panel_key()), "the button stands with nothing reported");
        assert!(!laid(&r, dot_key()));
        let id = report(&mut r, &root, "s1", &input("Night"));
        assert!(laid(&r, panel_key()), "a new report opens the panel");
        assert!(laid(&r, heading_key("s1", &id, 0)) && laid(&r, heading_key("s1", &id, 1)));
        assert!(laid(&r, section_key("s1", &id, 0).child_text("table")), "the open section shows its table");
        assert!(!laid(&r, section_key("s1", &id, 1).child_text("body")), "the folded one only its heading");
        assert!(store::read_reports(&root, "s1").0[0].read, "shown: read on disk");
        assert!(!laid(&r, dot_key()), "read: no dot");
        // One for another session: a toast, and that session's button has the dot.
        report(&mut r, &root, "s4", &input("Shell report"));
        assert!(r.ui.reports.unread("s4") && !r.ui.reports.unread("s1"));
    }

    /// hour-crit-05 C2: every read of a folder laid the window out again, an empty one and one read again as it was (at
    /// the start one layout per session folder). A read that changes nothing the window holds lays nothing out.
    #[test]
    fn a_read_that_changes_nothing_lays_nothing_out() {
        let (mut r, root, _) = window("report-same");
        let rebuilds = |r: &Rig| r.ui.stats.rebuilds.load(std::sync::atomic::Ordering::Relaxed);
        let before = rebuilds(&r);
        r.ui.reports.job(Job::Session("s4".into()));
        r.ui.take_reports(&mut r.cx);
        assert_eq!(rebuilds(&r), before, "an empty folder");
        let id = report(&mut r, &root, "s1", &input("Night"));
        assert!(laid(&r, report_key("s1", &id)));
        let before = rebuilds(&r);
        r.ui.reports.job(Job::Session("s1".into()));
        r.ui.take_reports(&mut r.cx);
        assert_eq!(rebuilds(&r), before, "the same report read again");
        report(&mut r, &root, "s1", &input("Morning"));
        assert!(rebuilds(&r) > before, "a new report is laid out");
    }

    /// In a window too narrow for the panel a new report's panel gives way (its button keeps the dot, not muted); a click
    /// of «Reports» makes it stand, the columns folding for it, and marks the report read. (The rig measures text narrower
    /// than the window's font: its 560 is the squeeze the live window has at 640.)
    #[test]
    fn a_click_of_reports_in_a_narrow_window_makes_the_panel_stand_the_columns_folding() {
        let (mut r, root, _) = window("report-insist");
        r.ui.state.viewport.w = 560;
        let id = report(&mut r, &root, "s1", &input("Night"));
        r.ui.rebuild(&mut r.cx);
        assert!(!laid(&r, panel_key()) && laid(&r, dot_key()) && r.ui.reports.unread("s1"), "opened by itself: it gives way, the dot stays");
        let button = r.ui.laid.get(button_key()).expect("the button stays in the bar");
        assert!(!button.behave.disabled && button.behave.click, "not muted: {:?}", button.behave);
        click(&mut r, button_key());
        assert!(laid(&r, panel_key()) && laid(&r, report_key("s1", &id)), "clicked: the panel stands with the report");
        // Two rails leave it no room beside the work area here: it lies over the work area (`fold.rs`).
        assert!(r.ui.state.room().over && !r.ui.state.project_folded, "over the work area, the owner's column unchanged: {:?}", r.ui.state.room());
        assert!(!r.ui.reports.unread("s1"), "shown: read");
        click(&mut r, button_key());
        assert!(!laid(&r, panel_key()) && !r.ui.state.shown_columns().0.folded, "closed: the columns are back");
    }

    /// The lead's decision (26.11, w6-cols3): «Questions» and «Reports» have one look rule — on (as a pressed toggle)
    /// exactly while their panel is shown, off otherwise; the dot of a new report is apart from it. Before, «Questions»
    /// was drawn brighter closed than open, and «Reports» open was barely told from closed.
    #[test]
    fn questions_and_reports_look_on_exactly_while_their_panel_is_shown_and_the_dot_is_apart() {
        fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
        let on = super::super::widgets::toggle_fill(true).normal;
        let off = super::super::widgets::toggle_fill(false).normal;
        assert_ne!(on, off);
        let look = |r: &Rig| {
            let fill = |key: Key| find(&r.ui.root, key).unwrap_or_else(|| panic!("{key:?} in the bar")).style.fill.as_ref().map(|f| f.normal);
            let shown = |panel: Key| laid(r, panel);
            (fill(super::super::ask::button_key()) == Some(on), shown(super::super::ask::panel_key()), fill(button_key()) == Some(on), shown(panel_key()), laid(r, dot_key()))
        };
        let (mut r, root, _) = window("report-look");
        // 1. Nothing open: both off.
        assert_eq!(look(&r), (false, false, false, false, false), "nothing open");
        // 2. The questions open: «Questions» on, «Reports» off.
        click(&mut r, super::super::ask::button_key());
        assert_eq!(look(&r), (true, true, false, false, false), "the questions open");
        click(&mut r, super::super::ask::button_key());
        assert_eq!(look(&r), (false, false, false, false, false), "the questions closed");
        // 3. A report came in a window with no room for the panel (it gave way): both off, the dot on «Reports».
        r.ui.state.viewport.w = 560;
        report(&mut r, &root, "s1", &input("Night"));
        r.ui.rebuild(&mut r.cx);
        assert_eq!(look(&r), (false, false, false, false, true), "a new report, its panel not shown: off with the dot");
        // 4. The reports shown: «Reports» on, the dot gone with the reading, «Questions» off.
        click(&mut r, button_key());
        assert_eq!(look(&r), (false, false, true, true, false), "the reports shown");
        click(&mut r, button_key());
        assert_eq!(look(&r), (false, false, false, false, false), "the reports closed");
    }

    #[test]
    fn the_buttons_switch_between_questions_and_reports_and_a_question_wins_over_a_report() {
        let (mut r, root, _) = window("report-switch");
        report(&mut r, &root, "s1", &input("One"));
        assert!(laid(&r, panel_key()));
        click(&mut r, button_key());
        assert!(!laid(&r, panel_key()), "the button closes it");
        click(&mut r, super::super::ask::button_key());
        assert!(laid(&r, super::super::ask::panel_key()) && !laid(&r, panel_key()), "Questions open alone");
        click(&mut r, button_key());
        assert!(laid(&r, panel_key()) && !laid(&r, super::super::ask::panel_key()), "Reports take the place of Questions");
        click(&mut r, super::super::ask::button_key());
        assert!(laid(&r, super::super::ask::panel_key()) && !laid(&r, panel_key()), "and back");
        click(&mut r, super::super::ask::button_key());
        assert!(!laid(&r, super::super::ask::panel_key()) && !laid(&r, panel_key()), "a second press closes");
        // Reports open, a question comes: the questions stand, and a report coming then keeps its dot.
        click(&mut r, button_key());
        let ask_root = r.scratch.join("ask");
        std::fs::create_dir_all(&ask_root).unwrap();
        let set = rustam_data::ask::Input { title: None, questions: vec![rustam_data::ask::Question { short: "Go?".into(), details: None, options: Vec::new(), multi: false, images: Vec::new() }] };
        rustam_data::ask::write_set(&ask_root, "s1", &set, SystemTime::now()).unwrap();
        r.ui.questions_changed("s1", &mut r.cx);
        assert!(laid(&r, super::super::ask::panel_key()) && !laid(&r, panel_key()), "the question wins");
        report(&mut r, &root, "s1", &input("Two"));
        assert!(laid(&r, dot_key()), "the report waits with its dot");
        assert!(!laid(&r, panel_key()));
    }

    #[test]
    fn sections_fold_older_reports_go_to_the_archive_and_the_cross_removes_one() {
        let (mut r, root, _) = window("report-fold");
        let old = report(&mut r, &root, "s1", &input("Old"));
        let new = report(&mut r, &root, "s1", &input("Old"));
        assert_ne!(old, new, "the same title again is a new report");
        click(&mut r, heading_key("s1", &new, 1));
        assert!(laid(&r, section_key("s1", &new, 1).child_text("body")), "a click unfolds");
        click(&mut r, heading_key("s1", &new, 0));
        assert!(!laid(&r, section_key("s1", &new, 0).child_text("body")), "and folds");
        assert!(laid(&r, archive_key()) && !laid(&r, report_key("s1", &old)), "the older one is in the folded archive");
        click(&mut r, archive_key());
        assert!(laid(&r, title_key("s1", &old)) && !laid(&r, heading_key("s1", &old, 0)), "the archive lists it folded");
        click(&mut r, title_key("s1", &old));
        assert!(laid(&r, heading_key("s1", &old, 0)));
        click(&mut r, remove_key("s1", &new));
        assert_eq!(store::read_reports(&root, "s1").0.iter().map(|x| x.id.as_str()).collect::<Vec<_>>(), [old.as_str()], "its files went");
        assert!(laid(&r, report_key("s1", &old)) && !laid(&r, archive_key()), "the older one is the newest now");
    }

    /// A section's heading, «Archive (N)» and «From closed tabs (N)» each mark their fold with a drawn chevron: folded `>`,
    /// open `v`; no text carries a glyph.
    #[test]
    fn the_folds_of_a_report_panel_show_a_drawn_chevron_and_no_glyph() {
        use super::super::icons::Chevron;
        let (mut r, root, _) = window("report-fold-chevron");
        let mut model = r.ui.model.clone();
        model.sessions.push(SessionRow { id: 9, name: "t9".into(), terminal: Some("s9".into()), claude: None, ..model.sessions[0].clone() });
        r.ui.apply_model(model, &mut r.cx);
        journal(&mut r, vec![("s9", Vec::new())]);
        report_at(&mut r, &root, "s9", &input("From a shell"), SystemTime::now());
        r.ui.report_links();
        report(&mut r, &root, "s1", &input("Old"));
        let new = report(&mut r, &root, "s1", &input("New"));
        let mut model = r.ui.model.clone();
        model.sessions.retain(|s| s.id != 9);
        r.ui.apply_model(model, &mut r.cx);
        r.ui.choose_session(4, &mut r.cx);
        if !laid(&r, panel_key()) { assert_eq!(r.ui.report_click(button_key(), &mut r.cx), Some(true)); r.ui.rebuild(&mut r.cx); }
        // The shell tab shows the folded band of the closed tab's report only; the newest report is of "s1".
        let fold = |r: &mut Rig, control: Key, chevron: Key, label: &str| {
            let (kind, texts) = chevron_and_texts(r, control, chevron);
            assert_eq!((kind, texts), (Some(Chevron::Unfold), vec![label.to_owned()]), "{control:?} folded");
            assert_eq!(r.ui.report_click(control, &mut r.cx), Some(true));
            r.ui.rebuild(&mut r.cx);
            let (kind, texts) = chevron_and_texts(r, control, chevron);
            assert_eq!((kind, texts), (Some(Chevron::Down), vec![label.to_owned()]), "{control:?} open");
        };
        fold(&mut r, closed_key(), closed_key().child_text("chevron"), "From closed tabs (1)");
        click(&mut r, session_key(1));
        let heading = heading_key("s1", &new, 1);
        let mark = heading.child_text("mark").child_text("chevron");
        let (kind, _) = chevron_and_texts(&r, heading, mark);
        assert_eq!(kind, Some(Chevron::Unfold), "a folded section: the chevron to the end");
        click(&mut r, heading);
        assert_eq!(chevron_and_texts(&r, heading, mark).0, Some(Chevron::Down), "open: the chevron down");
        fold(&mut r, archive_key(), archive_key().child_text("chevron"), "Archive (1)");
    }

    #[test]
    fn a_click_on_a_link_asks_to_open_it() {
        let (mut r, root, opened) = window("report-link");
        let id = report(&mut r, &root, "s1", &input("Links"));
        let links: Vec<(Key, String)> = r.ui.reports.links.borrow().iter().map(|(k, t)| (*k, t.clone())).collect();
        let (key, target) = links.iter().find(|(_, t)| t == "https://example.org/a").cloned().expect("the link is in the panel");
        assert!(laid(&r, key));
        // The rig's text measure gives words no width: the click goes to the panel's owner by its key.
        assert_eq!(r.ui.report_click(key, &mut r.cx), Some(false), "the panel's owner takes the link's click");
        assert_eq!(opened.borrow().as_slice(), [target]);
        assert!(links.iter().any(|(_, t)| t == "/etc/hosts"), "a path in a cell is a link");
        assert!(links.iter().any(|(_, t)| t == "~/notes.txt"), "a path in a list item is a link");
        let _ = id;
    }

    /// The left button pressed on the report's time and dragged up over the panel's head selects from the title's start
    /// to the time's end, the release puts it in the primary selection, Ctrl+C in the clipboard, the right button opens
    /// Copy and Select All; a click without a move takes the selection away. (The rig's measure gives words no width, so
    /// a place inside a text is its end and the drag is by whole texts.)
    #[test]
    fn a_drag_over_the_panels_text_selects_it_and_ctrl_c_and_the_menu_copy_it() {
        use crate::app::{Board, Content};
        use crate::wl::input::Modifiers;
        let (mut r, root, _) = window("report-select");
        let id = report(&mut r, &root, "s1", &input("Selected"));
        let centre = |r: &Rig, key: Key| { let i = r.ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is laid")).inner; (f64::from(i.x + i.w / 2), f64::from(i.y + i.h / 2)) };
        let (tx, ty) = centre(&r, report_key("s1", &id).child_text("time"));
        let head = r.ui.laid.get(Key::from_text("report-head")).unwrap().rect;
        r.ui.event(InputEvent::PointerMove { x: tx, y: ty }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x: tx, y: ty, button: 0x110, pressed: true }, &mut r.cx);
        let (hx, hy) = (tx, f64::from(head.y + 4));
        r.ui.event(InputEvent::PointerMove { x: hx, y: hy }, &mut r.cx);
        assert!(r.ui.state.tree.pressed.is_none(), "the drag lets the tree's press go: its release clicks nothing");
        r.cx.take_copies();
        r.ui.event(InputEvent::PointerButton { x: hx, y: hy, button: 0x110, pressed: false }, &mut r.cx);
        let want = format!("Selected\n{}", when(&id));
        assert_eq!(r.cx.take_copies(), vec![(Board::Primary, want.clone())], "the release gives the primary selection");
        fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
        let title = find(&r.ui.root, title_key("s1", &id).child_text("text")).expect("the title's leaf");
        assert!(matches!(&title.kind, Kind::Leaf(Leaf::Text(s)) if s.caret.and_then(|c| c.selection).is_some()), "the title is drawn selected");
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        for pressed in [true, false] {
            r.ui.event(InputEvent::Key { raw: 46, keysym: 0x63, unshifted: 0x63, base: 0x63, keypad: false, text: None, mods: ctrl, pressed, repeat: false }, &mut r.cx);
        }
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, want.clone())], "Ctrl+C copies it");
        r.ui.event(InputEvent::PointerButton { x: tx, y: ty, button: 0x111, pressed: true }, &mut r.cx);
        r.ui.event(InputEvent::PointerButton { x: tx, y: ty, button: 0x111, pressed: false }, &mut r.cx);
        let items: Vec<(&str, bool)> = r.ui.menu.as_ref().map(|m| m.items.iter().map(|i| (i.label, i.act.is_some())).collect()).unwrap_or_default();
        assert_eq!(items, [("Copy", true), ("Select All", true)], "the text's menu");
        r.ui.run_script(super::super::script::ScriptAction::MenuItem(0), &mut r.cx);
        assert_eq!(r.cx.take_copies(), vec![(Board::Clipboard, want)], "Copy copies it");
        click(&mut r, report_key("s1", &id).child_text("summary"));
        assert_eq!(r.ui.reports.select.selected(), None, "a click without a move takes the selection away");
        click(&mut r, report_key("s1", &id).child_text("summary"));
        assert_eq!(r.ui.reports.select.selected().as_deref(), Some("."), "the second click selects the word (the place is the text's end in the rig)");
    }

    /// The reports live until «×»: the session's end and the window's next start (no live session) keep them, and the tab
    /// that holds the ended session's last screen has «Reports» alone in its bar, with the panel.
    #[test]
    fn reports_outlive_their_session_and_its_ended_tab_shows_them() {
        let (mut r, root, _) = window("report-held");
        let id = report(&mut r, &root, "s1", &input("Kept"));
        r.ui.sessions_up(Some(Vec::new()));
        assert_eq!(store::read_reports(&root, "s1").0.len(), 1, "a start without the session keeps its reports");
        let mut model = r.ui.model.clone();
        // The row stands for the ended tab now: its card names the session.
        if let Some(row) = model.sessions.iter_mut().find(|s| s.terminal.as_deref() == Some("s1")) {
            row.terminal = None;
            row.card = Some(super::super::model::Card { session: "s1".into(), title: "t".into(), lines: vec![], can_resume: false, no_id: true, ended: true, tip: String::new(), screen: None });
        }
        r.ui.apply_model(model, &mut r.cx);
        r.ui.state.held = Some(super::super::view::Held { session: "s1".into(), conversation: None, can_resume: false });
        r.ui.rebuild(&mut r.cx);
        assert_eq!(r.ui.ended_session(), Some("s1"), "the tab holds the ended session");
        assert!(laid(&r, button_key()) && !laid(&r, super::super::ask::button_key()), "its bar has «Reports» alone");
        assert!(laid(&r, panel_key()) && laid(&r, report_key("s1", &id)), "and the panel with the report");
        // (The held screen here is set by hand, without the session link that keeps it through the pointer's events: the
        // panel's owner takes the «×» by its key.)
        assert_eq!(r.ui.report_click(remove_key("s1", &id), &mut r.cx), Some(true));
        r.ui.rebuild(&mut r.cx);
        assert_eq!(store::read_reports(&root, "s1").0.len(), 0, "«×» removes it");
        assert!(!laid(&r, button_key()), "no reports left: no button on the ended tab");
    }
    /// A tab without a record of its conversation shows its card, with an ended tab's bar over it: that bar has «Reports»
    /// too while the card's session has reports (it had none), and the button opens their panel beside the card.
    #[test]
    fn the_card_of_an_ended_tab_has_reports_in_its_bar_as_the_ended_tab_does() {
        let (mut r, root, _) = window("report-card");
        let id = report(&mut r, &root, "s1", &input("Kept"));
        r.ui.sessions_up(Some(Vec::new()));
        let mut model = r.ui.model.clone();
        if let Some(row) = model.sessions.iter_mut().find(|s| s.terminal.as_deref() == Some("s1")) {
            row.terminal = None;
            row.own = None;
            row.card = Some(super::super::model::Card { session: "s1".into(), title: "t".into(), lines: vec![], can_resume: false, no_id: true, ended: true, tip: String::new(), screen: None });
        }
        r.ui.apply_model(model, &mut r.cx);
        r.ui.state.held = None;
        r.ui.rebuild(&mut r.cx);
        assert!(laid(&r, Key::from_text("dead-card")), "the card is shown");
        assert_eq!(r.ui.ended_session(), Some("s1"), "the card stands for the ended session");
        assert!(laid(&r, Key::from_text("bar-name")) && laid(&r, button_key()) && !laid(&r, super::super::ask::button_key()), "its bar has «Reports» alone");
        // The panel opened for the session when the report came stays open beside the card; the button folds it and opens it.
        assert!(laid(&r, panel_key()) && laid(&r, report_key("s1", &id)), "the panel with the report beside the card");
        click(&mut r, button_key());
        assert!(!laid(&r, panel_key()), "the button folds the panel");
        click(&mut r, button_key());
        assert!(laid(&r, panel_key()) && laid(&r, report_key("s1", &id)), "and opens it again");
        assert_eq!(r.ui.report_click(remove_key("s1", &id), &mut r.cx), Some(true));
        r.ui.rebuild(&mut r.cx);
        assert!(!laid(&r, button_key()), "no reports left: no button over the card");
    }

    /// With older reports, the line under the head counts them and a click on it brings the «Archive» to the panel's top.
    #[test]
    fn the_older_reports_line_counts_them_and_scrolls_to_the_archive() {
        let (mut r, root, _) = window("report-older");
        report(&mut r, &root, "s1", &input("One"));
        assert!(!laid(&r, older_key()), "one report: no line");
        report(&mut r, &root, "s1", &input("Two"));
        report(&mut r, &root, "s1", &input("Three"));
        r.ui.state.viewport.h = 300;
        r.ui.rebuild(&mut r.cx);
        fn words(node: &Node, key: Key) -> Option<String> { if node.key == key && let Kind::Leaf(Leaf::Text(s)) = &node.kind { return Some(s.spans.iter().map(|x| x.text.as_str()).collect()); } node.children.iter().find_map(|c| words(c, key)) }
        assert_eq!(words(&r.ui.root, older_key().child_text("text")).as_deref(), Some("2 older reports ↓"));
        let view = r.ui.laid.get(scroll_key()).unwrap().inner;
        assert!(r.ui.laid.get(archive_key()).is_none_or(|i| i.culled || i.rect.y >= view.bottom()), "the Archive is below the panel's view");
        click(&mut r, older_key());
        let band = r.ui.laid.get(archive_key()).unwrap().rect;
        // At the top, or as near it as the end of the content lets the panel go.
        let laid_view = r.ui.laid.get(scroll_key()).unwrap();
        let at_end = laid_view.content_size.is_some_and(|c| r.ui.state.tree.scroll.get(&scroll_key()).copied().unwrap_or_default().y >= c.h - view.h - 1);
        assert!(band.y >= view.y && band.bottom() <= view.bottom() && (band.y <= view.y + 2 || at_end), "the Archive is brought up: {band:?} in {view:?}");
        assert!(laid(&r, report_key("s1", &r.ui.reports.nth("s1", 1).unwrap().id.clone())), "the older reports are unfolded under it");
    }

    /// Reports from a session of ANOTHER project: several at once are one notice of the lane that counts them (3.12: the
    /// toast moved there), and its "Show", clicked with the pointer, goes to that project and tab with the panel open.
    #[test]
    fn many_reports_of_a_session_in_another_project_are_one_notice_and_show_goes_there() {
        use crate::app::Content;
        
        use super::super::model::ProjectRow;
        let (mut r, root, _) = window("report-show-other");
        let mut model = r.ui.model.clone();
        model.projects.push(ProjectRow { id: 1, name: "other".into(), ..model.projects[0].clone() });
        model.sessions.push(SessionRow { id: 5, project_id: 1, name: "far".into(), terminal: Some("s5".into()), claude: None, ..model.sessions[0].clone() });
        r.ui.apply_model(model, &mut r.cx);
        assert_eq!((r.ui.state.selected_project, r.ui.state.selected_session), (0, Some(1)));
        report(&mut r, &root, "s5", &input("First"));
        assert_eq!(r.ui.notices.words(), ["Report from «far» in other: First"]);
        assert!(r.ui.toasts.current().is_none(), "no toast: the lane tells it");
        report(&mut r, &root, "s5", &input("Second"));
        let third = report(&mut r, &root, "s5", &input("Third"));
        assert_eq!(r.ui.notices.words(), ["3 reports from «far» in other"], "one notice counts them");
        let show = super::super::notices::show_key(r.ui.notices.newest().expect("a notice").order);
        r.ui.rebuild(&mut r.cx);
        let button = r.ui.laid.get(show).expect("the button is laid out").rect;
        r.ui.event(InputEvent::PointerMove { x: f64::from(button.x + button.w / 2), y: f64::from(button.y + button.h / 2) }, &mut r.cx);
        click(&mut r, show);
        assert_eq!(r.ui.notices.len(), 0, "the notice went");
        assert_eq!((r.ui.state.selected_project, r.ui.state.selected_session), (1, Some(5)), "its project and its tab are shown");
        assert!(laid(&r, panel_key()) && laid(&r, report_key("s5", &third)), "the panel stands with its newest report");
    }

    /// The reports of a session whose tab is closed stay under its id; the reader of the conversation it ran shows them,
    /// found through the journal's record of that conversation. A reader of another conversation has no «Reports».
    #[test]
    fn the_reader_of_a_conversation_shows_the_reports_of_the_session_that_ran_it() {
        let (mut r, root, _) = window("report-reader");
        let asked: Opened = Opened::default();
        let log = asked.clone();
        r.ui.link.hooks.journal = Box::new(move |session| {
            log.borrow_mut().push(session.to_owned());
            Ok(Some(rustam_client::journal::SessionRecord { id: session.into(), started: None, program: None, cwd: None, launch_name: None, pid: None,
                claude_session_id: (session == "gone-1").then(|| "c-read".to_owned()), claude_sessions: if session == "gone-1" { vec![(std::time::UNIX_EPOCH, "c-read".to_owned())] } else { Vec::new() }, state: None, alive: None, ended: None, last_screen: None }))
        });
        // An old report, without its origin: the window asks the journal once and writes what it says into the report.
        let id = report(&mut r, &root, "gone-1", &input("From a closed tab"));
        r.ui.report_links();
        let origin = store::read_reports(&root, "gone-1").0[0].input.origin.clone();
        assert_eq!(origin, Some(Origin { session: "gone-1".into(), conversation: Some("c-read".into()), project: None, checked: true, rule: store::ORIGIN_RULE }), "the link is in the report now");
        let mut model = r.ui.model.clone();
        let saved = |id: u64, conversation: &str| SessionRow { id, name: format!("saved {id}"), terminal: None, live: false, card: None, own: None,
            claude: Some(conversation.into()), transcript: Some(PathBuf::from(format!("/nowhere/{conversation}.jsonl"))), ..model.sessions[0].clone() };
        let (one, other) = (saved(7, "c-read"), saved(8, "c-other"));
        model.sessions.extend([one, other]);
        r.ui.apply_model(model, &mut r.cx);
        // The least a live terminal's bar needed, left from the tab shown before.
        r.ui.state.bar_least = 500.0;
        r.ui.choose_session(7, &mut r.cx);
        assert!(laid(&r, Key::from_text("reader")), "the reader shows the conversation");
        // The reader's panel is its own (`ask/kept.rs`): the session's open panel does not open it; its «Reports» does.
        assert!(laid(&r, button_key()) && !laid(&r, panel_key()), "«Reports» in the reader's bar");
        click(&mut r, button_key());
        assert!(laid(&r, panel_key()) && laid(&r, title_key("gone-1", &id)), "its session's reports stand beside it");
        // Beside a reader the work area keeps what the reader's own bar needs (Resume, «Reports», ⋯), measured from its
        // nodes, not the last terminal's bar nor the plain `MIN_WORK`.
        let with_reports = r.ui.state.bar_least;
        let reports_w = r.ui.laid.get(button_key()).expect("«Reports» laid").rect.w as f32;
        assert!(with_reports != 500.0 && with_reports >= 72.0 + 32.0 + reports_w, "the reader's bar is measured: {with_reports}");
        r.ui.choose_session(8, &mut r.cx);
        assert!(laid(&r, Key::from_text("reader")) && !laid(&r, button_key()) && !laid(&r, panel_key()), "another conversation has none");
        let without = r.ui.state.bar_least;
        assert!(without >= 72.0 + 32.0 && without < with_reports, "without «Reports» its bar needs less: {without} < {with_reports}");
        r.ui.choose_session(7, &mut r.cx);
        assert_eq!(asked.borrow().iter().filter(|s| *s == "gone-1").count(), 1, "the journal is asked once per session");
    }
    /// A report of a session without Claude Code outlives its tab (hour-crit-04 B3): its origin, completed from the live
    /// tab, names the project; once the tab is closed, every tab of that project shows it in its panel under the folded
    /// band «From closed tabs», and a click unfolds it. A closed Claude Code session's report is not there (its
    /// conversation's reader shows it), nor one of another project.
    #[test]
    fn the_reports_of_a_closed_tab_without_claude_code_stand_in_the_project_s_other_tabs() {
        let (mut r, root, _) = window("report-closed");
        let mut model = r.ui.model.clone();
        let tab = |id: u64, terminal: &str, claude: Option<&str>| SessionRow { id, name: format!("t{id}"), terminal: Some(terminal.into()), claude: claude.map(Into::into), ..model.sessions[0].clone() };
        model.sessions.extend([tab(9, "s9", None), tab(10, "s10", Some("c-10"))]);
        r.ui.apply_model(model, &mut r.cx);
        journal(&mut r, vec![("s9", Vec::new()), ("s10", vec![(std::time::UNIX_EPOCH, "c-10")])]);
        // Both written in the same millisecond: the same id in two sessions (it failed now and then when the two writes
        // fell into one millisecond: the two reports were one key in the panel).
        let now = SystemTime::now();
        let shell = report_at(&mut r, &root, "s9", &input("From a shell"), now);
        let claude = report_at(&mut r, &root, "s10", &input("From Claude Code"), now);
        assert_eq!(shell, claude, "one id in two sessions");
        r.ui.report_links();
        let dir = r.ui.model.projects.iter().find(|p| p.id == r.ui.model.sessions[0].project_id).unwrap().dir.to_string_lossy().into_owned();
        let origin = store::read_reports(&root, "s9").0[0].input.origin.clone();
        assert_eq!(origin, Some(Origin { session: "s9".into(), conversation: None, project: Some(dir), checked: true, rule: store::ORIGIN_RULE }), "the live tab gives the project");
        assert_eq!(store::read_reports(&root, "s10").0[0].input.origin.as_ref().and_then(|o| o.conversation.as_deref()), Some("c-10"));
        // Both tabs are closed.
        let mut model = r.ui.model.clone();
        model.sessions.retain(|s| s.id != 9 && s.id != 10);
        r.ui.apply_model(model, &mut r.cx);
        r.ui.choose_session(4, &mut r.cx);
        if !laid(&r, panel_key()) { assert_eq!(r.ui.report_click(button_key(), &mut r.cx), Some(true)); r.ui.rebuild(&mut r.cx); }
        assert!(laid(&r, panel_key()) && laid(&r, closed_key()), "the shell tab of the same project has the band");
        assert!(!laid(&r, title_key("s9", &shell)), "folded");
        assert_eq!(r.ui.report_click(closed_key(), &mut r.cx), Some(true));
        r.ui.rebuild(&mut r.cx);
        assert!(laid(&r, title_key("s9", &shell)) && !laid(&r, title_key("s10", &claude)), "unfolded: the shell's report, not Claude Code's");
        assert_eq!(r.ui.report_click(remove_key("s9", &shell), &mut r.cx), Some(true));
        r.ui.rebuild(&mut r.cx);
        assert!(store::read_reports(&root, "s9").0.is_empty() && !laid(&r, closed_key()), "«×» removes it, by its own session");
    }
    /// p-crit3 B1: an old report (no origin) gets the conversation its session ran when it wrote it — the journal's
    /// last `claude-session` not after the report's time — not the one its live tab runs now (after a `/clear`); a
    /// session the journal has no record of (a live tab with no transcript yet, or a rotated journal) leaves the report
    /// unchecked, to be asked again later, not checked with nothing; one checked by the first rule (the tab's
    /// conversation then) is taken again from the journal. The journal is asked once per session.
    #[test]
    fn an_old_report_gets_the_conversation_its_session_ran_when_it_wrote_it_not_the_tab_s_current_one() {
        let (mut r, root, _) = window("report-origin-time");
        let t = |secs: u64| std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
        let mut model = r.ui.model.clone();
        let tab = |id: u64, terminal: &str, claude: Option<&str>| SessionRow { id, name: format!("t{id}"), terminal: Some(terminal.into()), claude: claude.map(Into::into), ..model.sessions[0].clone() };
        model.sessions.extend([tab(11, "s11", Some("c-new")), tab(12, "s12", None), tab(13, "s13", Some("c-wrong")), tab(14, "s14", Some("c-later")), tab(15, "s15", None)]);
        r.ui.apply_model(model, &mut r.cx);
        let asked = journal(&mut r, vec![("s11", vec![(t(1000), "c-old"), (t(3000), "c-new")]), ("s13", vec![(t(1000), "c-right"), (t(3000), "c-wrong")]), ("s14", vec![(t(3000), "c-later")]), ("s15", vec![])]);
        let old = |session: &str| store::write_report(&root, session, &input("Old"), t(2000)).unwrap();
        let (cleared, fresh, first_rule) = (old("s11"), old("s12"), old("s13"));
        store::write_origin(&root, "s13", &first_rule, Origin { session: "s13".into(), conversation: Some("c-wrong".into()), checked: true, ..Origin::default() }).unwrap();
        // hour-crit-06 B5: the command's own conversation, which a first-rule window kept and checked, stands: the journal
        // has no record of the session's conversation by then (s14) or none at all (s15, a `claude` started by hand).
        for (session, conversation) in [("s14", "c-ctl"), ("s15", "c-hand")] {
            let id = old(session);
            store::write_origin(&root, session, &id, Origin { session: session.into(), conversation: Some(conversation.into()), checked: true, ..Origin::default() }).unwrap();
        }
        for session in ["s11", "s12", "s13", "s14", "s15"] { r.ui.reports.job(Job::Session(session.into())); }
        r.ui.take_reports(&mut r.cx);
        for _ in 0..3 { r.ui.report_links(); r.ui.rebuild(&mut r.cx); }
        let origin = |session: &str| store::read_reports(&root, session).0[0].input.origin.clone();
        let dir = r.ui.model.projects.iter().find(|p| p.id == r.ui.model.sessions[0].project_id).unwrap().dir.to_string_lossy().into_owned();
        assert_eq!(origin("s11"), Some(Origin { session: "s11".into(), conversation: Some("c-old".into()), project: Some(dir.clone()), checked: true, rule: store::ORIGIN_RULE }),
            "the conversation it ran at the report's time, not the tab's current one ({cleared})");
        assert_eq!(origin("s12"), None, "nothing known: not checked with nothing ({fresh})");
        assert_eq!(origin("s13").and_then(|o| o.conversation.filter(|_| o.rule == store::ORIGIN_RULE)).as_deref(), Some("c-right"), "the first rule's guess is taken again from the journal");
        for (session, conversation) in [("s14", "c-ctl"), ("s15", "c-hand")] {
            assert_eq!(origin(session).filter(|o| o.rule == store::ORIGIN_RULE).and_then(|o| o.conversation).as_deref(), Some(conversation), "{session}: the command's conversation is kept");
        }
        let counts: Vec<usize> = ["s11", "s12", "s13"].iter().map(|s| asked.borrow().iter().filter(|a| a == s).count()).collect();
        assert_eq!(counts, [1, 1, 1], "the journal is asked once per session");
    }
    /// One selection in the window (hour-crit-04 B1): text selected in the panel, then a press in the reader beside it
    /// (where the owner selects next) or a key that goes to it (Ctrl+A selects its conversation): Ctrl+C no longer copies
    /// the report's text, the panel lets it go and draws none. Ctrl+C itself and Ctrl alone keep it.
    #[test]
    fn a_press_in_the_reader_after_a_selection_in_the_panel_gives_ctrl_c_to_the_reader() {
        use crate::app::{Board, Content};
        use crate::wl::input::Modifiers;
        let (mut r, root, _) = window("report-one-selection");
        r.ui.link.hooks.journal = Box::new(|session| Ok(Some(rustam_client::journal::SessionRecord { id: session.into(), started: None, program: None, cwd: None,
            launch_name: None, pid: None, claude_session_id: Some("c-read".into()), claude_sessions: vec![(std::time::UNIX_EPOCH, "c-read".into())], state: None, alive: None, ended: None, last_screen: None })));
        report(&mut r, &root, "gone-1", &input("Selected first"));
        let mut model = r.ui.model.clone();
        model.sessions.push(SessionRow { id: 7, name: "saved".into(), terminal: None, live: false, card: None, own: None, claude: Some("c-read".into()),
            transcript: Some(PathBuf::from("/nowhere/c-read.jsonl")), ..model.sessions[0].clone() });
        r.ui.apply_model(model, &mut r.cx);
        r.ui.choose_session(7, &mut r.cx);
        // The reader's panel is its own (`ask/kept.rs`): its «Reports» opens it.
        click(&mut r, button_key());
        assert!(laid(&r, Key::from_text("reader")) && laid(&r, panel_key()), "the reader with the panel beside it");
        let centre = |r: &Rig, key: Key| { let i = r.ui.laid.get(key).unwrap().inner; (f64::from(i.x + i.w / 2), f64::from(i.y + i.h / 2)) };
        let ctrl = Modifiers { ctrl: true, ..Modifiers::default() };
        let key = |r: &mut Rig, letter: u32| for pressed in [true, false] {
            r.ui.event(InputEvent::Key { raw: 30, keysym: letter, unshifted: letter, base: letter, keypad: false, text: None, mods: ctrl, pressed, repeat: false }, &mut r.cx);
        };
        let press = |r: &mut Rig, (x, y): (f64, f64)| for pressed in [true, false] {
            r.ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed }, &mut r.cx);
        };
        let select = |r: &mut Rig| { assert!(r.ui.reports.select.select_all()); r.ui.rebuild(&mut r.cx); r.cx.take_copies(); };
        let report_copied = |r: &mut Rig| r.cx.take_copies().iter().any(|(b, t)| *b == Board::Clipboard && t.contains("Selected first"));

        select(&mut r);
        key(&mut r, 0x63);
        assert!(report_copied(&mut r), "Ctrl+C right after the selection copies the report's text");
        assert!(r.ui.reports.select.selected().is_some(), "and keeps it");
        let at = centre(&r, Key::from_text("reader"));
        press(&mut r, at);
        assert_eq!(r.ui.reports.select.selected(), None, "a press in the reader takes the panel's selection away");
        key(&mut r, 0x63);
        assert!(!report_copied(&mut r), "Ctrl+C after it is the reader's, not the report's");

        select(&mut r);
        key(&mut r, 0x61);
        assert_eq!(r.ui.reports.select.selected(), None, "a key that goes to another part (Ctrl+A in the reader) takes it away too");
        key(&mut r, 0x63);
        assert!(!report_copied(&mut r));

        select(&mut r);
        r.ui.event(InputEvent::Key { raw: 37, keysym: 0xffe3, unshifted: 0xffe3, base: 0xffe3, keypad: false, text: None, mods: Modifiers::default(), pressed: true, repeat: false }, &mut r.cx);
        key(&mut r, 0x63);
        assert!(report_copied(&mut r), "Ctrl alone keeps the selection");
    }
    /// A measure with width (the rig's gives text none): 7 px a character, 15 px a line, a wrapping text broken at the
    /// width it is given.
    struct Wide;
    impl rustam_tree::Measure for Wide {
        fn text(&self, spec: &rustam_tree::TextSpec, max: Option<i32>, _: u32) -> rustam_tree::SizePx {
            let w = spec.spans.iter().map(|s| s.text.chars().count() as i32).sum::<i32>() * 7;
            match max.filter(|_| spec.wrap) {
                Some(m) if m > 0 && w > m => rustam_tree::SizePx { w: m, h: 15 * ((w + m - 1) / m) },
                _ => rustam_tree::SizePx { w, h: 15 },
            }
        }
        fn image(&self, _: &rustam_tree::ImageSpec, _: u32) -> rustam_tree::SizePx { rustam_tree::SizePx { w: 0, h: 0 } }
    }
    /// The narrow panel (w4-cols, 26.11): a long title pushed the time under it only by one line and stood over it, and a
    /// table cell's long path ran past the panel's edge. At 240 and 380 points: the time is under the whole title, and
    /// every leaf of the table is inside the panel.
    #[test]
    fn in_a_narrow_panel_the_title_wraps_over_its_time_and_the_table_keeps_inside() {
        let (mut r, root, _) = window("report-narrow");
        let mut long = input("Critic pass: a long report with everything in it, and a title of several lines");
        long.sections[0].table = Some(Table { head: vec!["Part".into(), "State".into(), "Where".into()],
            rows: vec![vec!["Store".into(), "done".into(), "/home/user/ai/claude/rustam/crates/rustam-data/src/report.rs".into()],
                vec!["Panel".into(), "done".into(), "ui/report.rs and ui/gallery.rs".into()]] });
        let id = report(&mut r, &root, "s1", &long);
        let gallery = Gallery::default();
        for width in [240.0_f32, 380.0] {
            let panel = r.ui.reports.panel("s1", &[], width, &gallery);
            let mut top = Node::new(Key::from_text("narrow-root"), Kind::Row);
            top.flex.align = Align::Start;
            top.children.push(panel);
            let laid = rustam_tree::layout(&top, rustam_tree::SizePx { w: width as i32, h: 4000 }, 120, &Wide, &Default::default());
            let rect = |key: Key| laid.get(key).unwrap_or_else(|| panic!("{key:?} laid at {width}")).rect;
            let (title, time) = (rect(title_key("s1", &id).child_text("text")), rect(report_key("s1", &id).child_text("time")));
            assert!(title.h > 15, "at {width}: the title wraps ({title:?})");
            assert!(time.y >= title.y + title.h, "at {width}: the time {time:?} is under the title {title:?}");
            let edge = rect(panel_key());
            let table = section_key("s1", &id, 0).child_text("table");
            let at = laid.index[&table];
            let under = |mut i: usize| loop { if i == at { break true; } match laid.items[i].parent { Some(p) => i = p, None => break false } };
            let inside: Vec<_> = laid.items.iter().enumerate().filter(|(n, i)| under(*n) && i.rect.w > 0).map(|(_, i)| i)
                .filter(|i| i.rect.x + i.rect.w > edge.x + edge.w).map(|i| (i.key, i.rect)).collect();
            assert!(inside.is_empty(), "at {width}: past the panel's right edge {}: {inside:?}", edge.x + edge.w);
        }
    }

    #[test]
    fn beside_the_panel_the_work_area_keeps_what_the_bar_needs_for_its_buttons() {
        let (mut r, root, _) = window("report-least");
        report(&mut r, &root, "s1", &input("Wide"));
        let measured = r.ui.state.bar_least;
        let (ask, rep) = (r.ui.laid.get(super::super::ask::button_key()).unwrap().rect, r.ui.laid.get(button_key()).unwrap().rect);
        let buttons = (rep.x + rep.w - ask.x) as f32 * 120.0 / r.ui.state.scale120 as f32;
        assert!(measured > buttons + 16.0, "the bar's padding, the name's letter, both buttons and Close: {measured} > {buttons}");
        for w in [1400, 1000, 760] {
            r.ui.state.viewport.w = w;
            r.ui.rebuild(&mut r.cx);
            let divider = r.ui.laid.get(super::super::ask::divider_key()).expect("the panel stands").rect;
            let reports = r.ui.laid.get(button_key()).expect("the Reports button stands").rect;
            assert!(reports.x + reports.w <= divider.x, "at {w}: the button {reports:?} stays left of the panel {divider:?}");
            // (Measured again as the bar changes: the button loses its dot once the panel shows the report.)
            let least = r.ui.state.bar_least;
            assert!(least >= measured - 16.0 && r.ui.state.work_width_px() as f32 * 120.0 / r.ui.state.scale120 as f32 >= least - 1.0, "at {w}: {least}");
        }
    }

    /// p-crit3 B2, B3: with the right panel open and the owner's wide columns, the bar over the terminal keeps its name
    /// (at least its first letters and "…") and all four icons, and the bar of an ended tab its Resume and Remove: the
    /// columns give way for them, not the bar's buttons.
    #[test]
    fn beside_the_panel_the_bar_keeps_every_icon_and_the_ended_bar_its_resume_and_remove() {
        use super::super::bar::Tool;
        let (mut r, root, _) = window("report-least-icons");
        report(&mut r, &root, "s1", &input("Wide"));
        let right_of = |r: &Rig, key: Key| r.ui.laid.get(key).map(|i| i.rect);
        let shown = |r: &mut Rig, w: i32| {
            (r.ui.state.project_width, r.ui.state.session_width) = (420.0, 380.0);
            r.ui.state.viewport.w = w;
            r.ui.rebuild(&mut r.cx);
            right_of(r, super::super::ask::divider_key()).expect("the panel stands")
        };
        for w in [1500, 1100] {
            let divider = shown(&mut r, w);
            let first = right_of(&r, Tool::ICONS[0].key()).expect("the first icon");
            for tool in Tool::ICONS {
                let icon = right_of(&r, tool.key()).expect("each icon is laid out");
                assert!(icon.y == first.y && icon.x + icon.w <= divider.x, "at {w}: {tool:?} {icon:?} shows on the bar's line, left of the panel {divider:?}");
            }
            // (The tests' text measure gives text no width: the name's letters are seen on the rig, `shots/w9-fix-*`.)
            assert!(laid(&r, Key::from_text("bar-name")) && r.ui.state.work_width_px() as f32 * 120.0 / r.ui.state.scale120 as f32 >= r.ui.state.bar_least - 1.0, "at {w}: the work area keeps the bar's least");
        }
        // The tab's session ended and its last screen is held: its bar with «Resume» before the name and «Remove» after the icons stands whole.
        let mut model = r.ui.model.clone();
        if let Some(row) = model.sessions.iter_mut().find(|s| s.terminal.as_deref() == Some("s1")) {
            row.terminal = None;
            row.card = Some(super::super::model::Card { session: "s1".into(), title: "t".into(), lines: vec![], can_resume: false, no_id: true, ended: true, tip: String::new(), screen: None });
        }
        r.ui.apply_model(model, &mut r.cx);
        r.ui.state.held = Some(super::super::view::Held { session: "s1".into(), conversation: None, can_resume: false });
        for w in [1500, 1100] {
            let divider = shown(&mut r, w);
            for key in [Tool::Resume.key(), super::super::bar::Act::Remove.key()] {
                let button = right_of(&r, key).expect("the bar's text button");
                assert!(button.w > 0 && button.x + button.w <= divider.x, "at {w}: {key:?} {button:?} whole, left of the panel {divider:?}");
            }
            for tool in Tool::ICONS { assert!(right_of(&r, tool.key()).is_some_and(|i| i.x + i.w <= divider.x), "at {w}: the ended bar's {tool:?}"); }
        }
    }

    /// A finger held on a word of the panel's text selects it at once (the press of the panel's selection by words) and
    /// clicks nothing under it; its lift opens the text's menu over the selection, made for a finger. Before: the hold
    /// opened the menu at the finger with nothing selected.
    #[test]
    fn a_finger_held_on_the_panels_text_selects_a_word_and_its_lift_opens_the_menu_over_it() {
        use super::super::touch::{LONG_PRESS, Sample};
        use crate::app::Content;
        use crate::wl::input::TouchPhase;
        let full_of = |spec: &rustam_tree::TextSpec| spec.spans.iter().map(|s| s.text.as_str()).collect::<String>();
        if !std::path::Path::new("/usr/share/fonts/TTF/DejaVuSans.ttf").is_file() { eprintln!("skipped: DejaVu fonts missing"); return; }
        let (mut r, root, opened) = window("report-finger");
        // The text with widths: the selection is drawn as boxes the menu stands over.
        r.cx = Cx::with_text(Rc::new(RefCell::new(crate::fonts::Fonts::new(Some("DejaVu Sans")).unwrap())), 120, r.cx.now());
        report(&mut r, &root, "s1", &input("Selected first"));
        let panel = r.ui.laid.get(panel_key()).unwrap().rect;
        // A text of the panel's selection, wholly in view.
        let text = r.ui.laid.items.iter().filter(|i| !i.culled && i.rect.w > 20 && i.rect.y > panel.y && i.rect.bottom() < panel.bottom())
            .find(|i| super::super::caret::laid_text(&r.ui.root, &r.ui.laid, i.key).is_some_and(|(spec, _)| spec.selectable && full_of(spec).starts_with("All done")))
            .map(|i| i.rect).expect("the summary is laid out");
        let at = (f64::from(text.x + 2), f64::from(text.y + text.h / 2));
        let t0 = r.cx.now();
        r.ui.finger_event(Sample { id: 0, phase: TouchPhase::Down, x: at.0, y: at.1, time_ms: 0 }, t0, &mut r.cx);
        r.ui.timer(t0 + LONG_PRESS, &mut r.cx);
        let word = r.ui.reports.select.selected().expect("the hold selected a word");
        assert!(!word.is_empty() && !word.contains(' '), "one word: {word:?}");
        assert!(r.ui.menu.is_none());
        r.ui.finger_event(Sample { id: 0, phase: TouchPhase::Up, x: at.0, y: at.1, time_ms: 700 }, t0 + std::time::Duration::from_millis(700), &mut r.cx);
        assert_eq!(r.ui.reports.select.selected(), Some(word), "the lift keeps it");
        let menu = r.ui.menu.clone().expect("the text's menu");
        assert_eq!(menu.target, super::super::menu::Target::Report);
        assert!(menu.finger && menu.items[0].act.is_some(), "made for a finger, Copy works");
        assert!(menu.around.is_some_and(|(key, over)| key == super::super::menu::selection_key() && over.y >= text.y - 2 && over.bottom() <= text.bottom() + 2), "over the selection: {:?}", menu.around);
        assert!(opened.borrow().is_empty(), "nothing under the text was clicked");
    }
    #[test]
    fn script_steps_parse() {
        assert_eq!(parse_step("report-toggle"), Some(Ok(Step::Toggle)));
        assert_eq!(parse_step("report-show /tmp/r.json"), Some(Ok(Step::Show("/tmp/r.json".into()))));
        assert_eq!(parse_step("report-section 0 2"), Some(Ok(Step::Section(0, 2))));
        assert_eq!(parse_step("report-image 0 1 2"), Some(Ok(Step::Image(0, 1, 2))));
        assert_eq!(parse_step("report-image-menu 0 1 2"), Some(Ok(Step::ImageMenu(0, 1, 2))));
        assert!(matches!(parse_step("report-section 0"), Some(Err(_))));
        assert!(matches!(parse_step("report-show"), Some(Err(_))));
        assert_eq!(parse_step("ask-toggle"), None);
    }
}
