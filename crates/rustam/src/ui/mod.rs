pub mod data;
mod account;
mod attached;
pub use self::attached::Attached;
mod bar;
mod caret;
#[cfg(test)]
mod chrome_tests;
mod columns;
mod icons;
mod theme_icons;
mod trust;
mod conversation;
mod delete;
mod dialog;
mod foreign;
mod new_session;
mod new_project;
pub mod model;
mod commands;
mod launch;
mod menu;
mod overview;
mod painter;
mod picker;
mod icon_picker;
mod move_picker;
mod header_menu;
mod quick_ref;
mod reader;
mod registry;
mod reorder;
mod search;
mod settings;
mod settings_dialog;
mod text;
mod toast;
mod tooltip;
#[cfg(test)]
mod test_dir;
mod touch;
pub mod tray;
mod usage;
mod view;
mod widgets;

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};
use crate::anim::{Players, RenderStats};
use calloop::LoopHandle;
use crate::app::{Canvas, Content, Cx, Rect, Size};
use crate::term::{Pane, Stats as TermStats};
use crate::wl::Win;
use crate::wl::input::{InputEvent, Modifiers, TouchPhase};
use rustam_tree::{Action, Button, Cursor, Key, KeyInput, Laid, Node, Outcome, Point, RectPx, SizePx, anim_rects, diff, layout_with_state, paint, reconcile};
pub use self::commands::Inbox;
use self::data::{Data, initial_selection, stable_id};
use self::dialog::Dialog;
use self::menu::{Menu, RowKind};
use self::model::Model;
use self::columns::Column;
use self::painter::{CanvasPainter, app_rect, tree_rect};
use self::text::{MeasureCache, TextMeasure};
use self::reader::READER_TOOLS;
use self::view::{DROP_TAB, FOREIGN_MONITOR, FOREIGN_READ, FOREIGN_SHOW, READER_SCROLL, RESUME_TAB, ViewState, background_key, PROJECT_SCROLL, TERM_VIEW, project_key, selected_reader, session_key, view_with};

#[derive(Default)]
pub struct UiStats {
    pub rebuilds: AtomicU64, pub layouts: AtomicU64, pub marked_area: AtomicU64,
    /// The rectangles the rebuilds marked (with `marked_area`: what a step of the script changed on the screen).
    pub marks: AtomicU64,
    /// Events of each kind taken from the data sources, and full loads started.
    pub records: AtomicU64, pub gone: AtomicU64, pub bg_changed: AtomicU64, pub bg: AtomicU64, pub tasks: AtomicU64, pub loads: AtomicU64,
}
impl UiStats {
    pub fn counts(&self) -> (u64, u64, u64) { (self.rebuilds.load(Ordering::Relaxed), self.layouts.load(Ordering::Relaxed), self.marked_area.load(Ordering::Relaxed)) }
    /// records, gone, bg_changed, bg, tasks, loads
    pub fn events(&self) -> [u64; 6] { [&self.records, &self.gone, &self.bg_changed, &self.bg, &self.tasks, &self.loads].map(|c| c.load(Ordering::Relaxed)) }
}

#[derive(Clone, Debug)]
pub enum ScriptAction { SelectProject(u64), SelectSession(u64), OpenSession(String), ScrollProjects(i32), Hover(i32, i32), Wait(u64), Type(String), Pointer(PointerStep, f64, f64), NewSession, ResumeTab, DropTab, ReadTab, Bar(bar::Act), BarTool(bar::Tool),Fold(Side), TogglePanel, StepSession(i32), DragDivider(Side, f32), Menu(RowKind, usize), MenuItem(usize), MenuClose, ReaderSearch(String), ReaderStep(i32), ReaderTools, ReaderScroll(i32), ReaderPrevious, ReaderRefresh, ReaderActions, ReaderZoom(i32), ReaderSelect(usize, usize), ReaderCopy, Compose(String), ComposeSend, ComposeAttach(std::path::PathBuf),Toast(String), DialogKey(u32), DialogType(String), OverviewPin, OverviewArchive, OverviewTitle(String), OverviewSummary(String), OverviewCopyPath, OverviewRegenerate, OverviewReference, OverviewSend,UsageOpen, UsageClose, UsageRefresh, AccountMenu, SettingsOpen, SettingsEmpty, Search(String), SearchPick(usize), DelegatesToggle, SearchDelegates, DragPinned(usize, usize), DragOpen(usize, usize), SessionsToggle,NewDialog, DialogField(usize, String), DialogProgram(new_session::Program), NewProject, NewProjectHere(usize), Touch(TouchPhase, Option<(f64, f64)>), DialogChoose(std::path::PathBuf), Icon(icon_picker::Step), ToastOk(String), ToastButton, Move(move_picker::Step), Quit, Quick(quick_ref::Step), AccountItem(usize), SettingsCount(usize, u64), ComposeDrop(std::path::PathBuf), ComposePointer(PointerStep, f64, f64), Delete(delete::Step), TermMenu(f64, f64), TermText(String), ReaderMenu(f64, f64), Leave }
/// The two side columns.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Side { Projects, Sessions }
/// A divider held by the pointer: the column as it stood and where the pointer went down (device pixels).
#[derive(Clone, Copy, Debug)]
struct Drag { side: Side, start: Column, down_x: i32 }
/// A key combination the window keeps for itself, even when the terminal has the keyboard.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Chord { TogglePanel, Step(i32), Number(usize), FocusSearch, NewSession, NewProject, CloseSession, Quit, QuickReference }
fn chord(keysym: u32, unshifted: u32, mods: Modifiers) -> Option<Chord> {
    if mods.alt || mods.logo { return None; }
    match keysym {
        // As in the old hub: Ctrl+W closes the selected open session, Ctrl+Q quits.
        _ if mods.ctrl && !mods.shift && unshifted == 0x77 => Some(Chord::CloseSession),
        _ if mods.ctrl && !mods.shift && unshifted == 0x71 => Some(Chord::Quit),
        // As in the old hub: Ctrl+N a new session, Ctrl+Shift+N a new project.
        _ if mods.ctrl && !mods.shift && unshifted == 0x6e => Some(Chord::NewSession),
        _ if mods.ctrl && mods.shift && unshifted == 0x6e => Some(Chord::NewProject),
        _ if mods.ctrl && mods.shift && unshifted == 0x66 => Some(Chord::FocusSearch),
        // As in the old hub: Ctrl+Shift+R the "Quick reference" popup.
        _ if mods.ctrl && mods.shift && unshifted == 0x72 => Some(Chord::QuickReference),
        0xffc6 if !mods.ctrl => Some(Chord::TogglePanel),
        0xff09 | 0xfe20 if mods.ctrl => Some(Chord::Step(if mods.shift || keysym == 0xfe20 { -1 } else { 1 })),
        _ if mods.ctrl && (0x31..=0x39).contains(&unshifted) => Some(Chord::Number((unshifted - 0x31) as usize)),
        _ => None,
    }
}
/// A scripted left-button step in logical window coordinates; it goes through the same input route as the real pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerStep { Press, Move, Release }
pub fn parse_script(raw: &str) -> Result<Vec<ScriptAction>, String> {
    raw.split(';').filter(|part| !part.trim().is_empty()).map(|part| {
        // `type TEXT`: the rest of the part is typed as it is; `\n` is the Enter key.
        if let Some(text) = part.trim().strip_prefix("type ") { return Ok(ScriptAction::Type(text.replace("\\n", "\n"))); }
        // `term-text TEXT`: the terminal node shows TEXT as if its session had printed it (`\n` is a new line): the stand
        // has no session behind the node.
        if let Some(text) = part.trim().strip_prefix("term-text ") { return Ok(ScriptAction::TermText(text.replace("\\n", "\r\n"))); }
        // `icon-open N`, `icon-search TEXT`, `icon-page icons|emoji`, `icon-pick K`, `icon-emoji TEXT`, `icon-reset`,
        // `icon-file PATH`, `icon-close`: the icon chooser (see `icon_picker.rs`).
        if let Some(step) = icon_picker::parse_step(part) { return step.map(ScriptAction::Icon); }
        // `move-open N`, `move-search TEXT`, `move-pick K`: the chooser of "Move to project…" (see `move_picker.rs`).
        if let Some(step) = move_picker::parse_step(part) { return step.map(ScriptAction::Move); }
        // `overview-delete`, `delete-open project`, `delete-open session N`: deleting (see `delete.rs`).
        if let Some(step) = delete::parse_step(part) { return step.map(ScriptAction::Delete); }
        // `quick-open`, `quick-search TEXT`, `quick-pick K`: the "Quick reference" popup (see `quick_ref.rs`).
        if let Some(step) = quick_ref::parse_step(part) { return step.map(ScriptAction::Quick); }
        // `reader-search TEXT`: the rest of the part is the search text.
        if let Some(text) = part.trim().strip_prefix("reader-search ") { return Ok(ScriptAction::ReaderSearch(text.to_string())); }
        // `compose TEXT`: the composer of the reader takes the keyboard and the rest of the part is typed into it (`\n` is a new line).
        if let Some(text) = part.trim().strip_prefix("compose ") { return Ok(ScriptAction::Compose(text.replace("\\n", "\n"))); }
        // `compose-attach PATH`: the composer takes the keyboard and the file is pasted into it (a picture with its thumbnail).
        if let Some(path) = part.trim().strip_prefix("compose-attach ") { return Ok(ScriptAction::ComposeAttach(path.trim().into())); }
        // `compose-drop PATH`: the file is dropped on the composer's box, as from a file manager.
        if let Some(path) = part.trim().strip_prefix("compose-drop ") { return Ok(ScriptAction::ComposeDrop(path.trim().into())); }
        // `toast TEXT` / `dialog-type TEXT`: the rest of the part is the text.
        if let Some(text) = part.trim().strip_prefix("toast ") { return Ok(ScriptAction::Toast(text.to_string())); }
        if let Some(text) = part.trim().strip_prefix("toast-ok ") { return Ok(ScriptAction::ToastOk(text.to_string())); }
        if let Some(text) = part.trim().strip_prefix("dialog-type ") { return Ok(ScriptAction::DialogType(text.replace("\\n", "\n"))); }
        // `dialog-choose PATH`: as if the folder chooser of the open form answered PATH.
        if let Some(path) = part.trim().strip_prefix("dialog-choose ").map(str::trim).filter(|p| !p.is_empty()) { return Ok(ScriptAction::DialogChoose(path.into())); }
        // `dialog-field N TEXT`: the N-th field (from 0) of the open dialog takes TEXT in place of what it held.
        if let Some(rest) = part.trim().strip_prefix("dialog-field ") {
            let (n, text) = rest.split_once(' ').unwrap_or((rest, ""));
            return n.parse().map(|n| ScriptAction::DialogField(n, text.to_string())).map_err(|_| format!("invalid field number: {n}"));
        }
        // `search TEXT`: the search field takes the keyboard and holds TEXT (`search` alone clears it); `search-pick N` is Enter on result N.
        if let Some(text) = part.trim().strip_prefix("search ") { return Ok(ScriptAction::Search(text.to_string())); }
        // `overview-title TEXT` / `overview-summary TEXT`: the rest of the part is the text.
        if let Some(text) = part.trim().strip_prefix("overview-title ") { return Ok(ScriptAction::OverviewTitle(text.to_string())); }
        if let Some(text) = part.trim().strip_prefix("overview-summary ") { return Ok(ScriptAction::OverviewSummary(text.replace("\\n", "\n"))); }
        let words: Vec<_> = part.split_whitespace().collect();
        match words.as_slice() {
            ["compose-send"] => Ok(ScriptAction::ComposeSend),
            ["overview-pin"] => Ok(ScriptAction::OverviewPin),
            ["overview-archive"] => Ok(ScriptAction::OverviewArchive),
            ["overview-copy-path"] => Ok(ScriptAction::OverviewCopyPath),
            ["overview-regenerate"] => Ok(ScriptAction::OverviewRegenerate),
            ["overview-reference"] => Ok(ScriptAction::OverviewReference),
            ["overview-send"] => Ok(ScriptAction::OverviewSend),
            ["usage-open"] => Ok(ScriptAction::UsageOpen),
            ["usage-close"] => Ok(ScriptAction::UsageClose),
            ["usage-refresh"] => Ok(ScriptAction::UsageRefresh),
            ["settings-open"] => Ok(ScriptAction::SettingsOpen),
            ["settings-empty"] => Ok(ScriptAction::SettingsEmpty),
            ["settings-count", n, bytes] => match (n.parse(), bytes.parse()) {
                (Ok(n), Ok(bytes)) => Ok(ScriptAction::SettingsCount(n, bytes)),
                _ => Err(format!("invalid trash count: {n} {bytes}")),
            },
            ["toast-button"] => Ok(ScriptAction::ToastButton),
            ["account-menu"] => Ok(ScriptAction::AccountMenu),
            // `account-item K`: the click on item K of the open account menu (the items of the old header menu are in it,
            // see `account.rs`).
            ["account-item", k] => k.parse().map(ScriptAction::AccountItem).map_err(|_| format!("invalid item number: {k}")),
            ["search"] => Ok(ScriptAction::Search(String::new())),
            ["delegates-toggle"] => Ok(ScriptAction::DelegatesToggle),
            ["search-delegates"] => Ok(ScriptAction::SearchDelegates),
            // `drag-pinned FROM TO`: the FROM-th pinned row (from 0) is dragged to the place of the TO-th.
            ["drag-pinned", from, to] => match (from.parse(), to.parse()) {
                (Ok(from), Ok(to)) => Ok(ScriptAction::DragPinned(from, to)),
                _ => Err(format!("invalid pinned row numbers: {from} {to}")),
            },
            // `drag-open FROM TO`: the FROM-th draggable open row of the session column (from 0) to the place of the TO-th.
            ["drag-open", from, to] => match (from.parse(), to.parse()) {
                (Ok(from), Ok(to)) => Ok(ScriptAction::DragOpen(from, to)),
                _ => Err(format!("invalid open row numbers: {from} {to}")),
            },
            ["sessions-toggle"] => Ok(ScriptAction::SessionsToggle),
            ["search-pick", n] => n.parse().map(ScriptAction::SearchPick).map_err(|_| format!("invalid result number: {n}")),
            ["select-project", n] => n.parse().map(ScriptAction::SelectProject).map_err(|_| format!("invalid project number: {n}")),
            ["select-session", n] => n.parse().map(ScriptAction::SelectSession).map_err(|_| format!("invalid session number: {n}")),
            // `open-session ID`: the tab of the live rustam session ID is selected as by the owner (see `open_session`).
            ["open-session", id] if rustam_proto::names::valid_id(id) => Ok(ScriptAction::OpenSession(id.to_string())),
            ["open-session", id] => Err(format!("invalid session id: {id}")),
            ["scroll-projects", n] => n.parse().map(ScriptAction::ScrollProjects).map_err(|_| format!("invalid scroll amount: {n}")),
            ["hover", xy] => { let (x, y) = xy.split_once(',').ok_or("hover requires X,Y")?; Ok(ScriptAction::Hover(x.parse().map_err(|_| "invalid hover X")?, y.parse().map_err(|_| "invalid hover Y")?)) },
            // `compose-press DX,DY` / `compose-move DX,DY` / `compose-release DX,DY`: the pointer at DX, DY logical points from
            // the top left of the reader composer's text.
            [step @ ("compose-press" | "compose-move" | "compose-release"), xy] => {
                let (x, y) = xy.split_once(',').ok_or("composer pointer step requires DX,DY")?;
                let step = match *step { "compose-press" => PointerStep::Press, "compose-move" => PointerStep::Move, _ => PointerStep::Release };
                Ok(ScriptAction::ComposePointer(step, x.parse().map_err(|_| "invalid composer DX")?, y.parse().map_err(|_| "invalid composer DY")?))
            },
            [step @ ("press" | "move" | "release"), xy] => {
                let (x, y) = xy.split_once(',').ok_or("pointer step requires X,Y")?;
                let step = match *step { "press" => PointerStep::Press, "move" => PointerStep::Move, _ => PointerStep::Release };
                Ok(ScriptAction::Pointer(step, x.parse().map_err(|_| "invalid pointer X")?, y.parse().map_err(|_| "invalid pointer Y")?))
            },
            // `touch-down X,Y` / `touch-move X,Y` / `touch-up`: the one finger of the window (outside the terminal as inside it).
            [step @ ("touch-down" | "touch-move"), xy] => {
                let (x, y) = xy.split_once(',').ok_or("touch step requires X,Y")?;
                let phase = if *step == "touch-down" { TouchPhase::Down } else { TouchPhase::Move };
                Ok(ScriptAction::Touch(phase, Some((x.parse().map_err(|_| "invalid touch X")?, y.parse().map_err(|_| "invalid touch Y")?))))
            },
            ["touch-up"] => Ok(ScriptAction::Touch(TouchPhase::Up, None)),
            // `leave`: the pointer leaves the window without the release (a compositor that breaks the grab).
            ["leave"] => Ok(ScriptAction::Leave),
            ["new-session"] => Ok(ScriptAction::NewSession),
            ["new-dialog"] => Ok(ScriptAction::NewDialog),
            // `new-project`: the dialog of a new project; `new-project-here N`: the same from the menu of project N.
            ["new-project"] => Ok(ScriptAction::NewProject),
            ["new-project-here", n] => n.parse().map(ScriptAction::NewProjectHere).map_err(|_| format!("invalid project number: {n}")),
            ["dialog-program", "codex"] => Ok(ScriptAction::DialogProgram(new_session::Program::Codex)),
            ["dialog-program", "claude"] => Ok(ScriptAction::DialogProgram(new_session::Program::Claude)),
            ["resume-tab"] => Ok(ScriptAction::ResumeTab),
            ["drop-tab"] => Ok(ScriptAction::DropTab),
            ["who-alive"] => Ok(ScriptAction::Bar(bar::Act::Who)),
            ["close-session"] => Ok(ScriptAction::Bar(bar::Act::Close)),
            // `quit`: Ctrl+Q — the window leaves as by its close button.
            ["quit"] => Ok(ScriptAction::Quit),
            ["close-program"] => Ok(ScriptAction::Bar(bar::Act::CloseProgram)),
            ["end-all"] => Ok(ScriptAction::Bar(bar::Act::EndAll)),
            ["stop-unit"] => Ok(ScriptAction::Bar(bar::Act::StopUnit)),
            ["remove-session"] => Ok(ScriptAction::Bar(bar::Act::Remove)),
            // `bar copy-reference|read|show-location|rename|ended-resume|ended-close`: an icon button of the bar over the
            // terminal, or a button of the strip "Session ended".
            ["bar", name] => bar::Tool::from_name(name).map(ScriptAction::BarTool).ok_or_else(|| format!("unknown bar button: {name}")),
            ["read-tab"] => Ok(ScriptAction::ReadTab),
            ["fold-projects"] => Ok(ScriptAction::Fold(Side::Projects)),
            ["fold-sessions"] => Ok(ScriptAction::Fold(Side::Sessions)),
            ["toggle-projects"] => Ok(ScriptAction::TogglePanel),
            ["next-session"] => Ok(ScriptAction::StepSession(1)),
            ["prev-session"] => Ok(ScriptAction::StepSession(-1)),
            ["drag-divider", side @ ("projects" | "sessions"), dx] => {
                let dx = dx.parse::<f32>().ok().filter(|dx| dx.is_finite()).ok_or_else(|| format!("invalid drag distance: {dx}"))?;
                Ok(ScriptAction::DragDivider(if *side == "projects" { Side::Projects } else { Side::Sessions }, dx))
            }
            ["menu", kind @ ("project" | "session" | "background"), n] => {
                let kind = match *kind { "project" => RowKind::Project, "session" => RowKind::Session, _ => RowKind::Background };
                n.parse().map(|n| ScriptAction::Menu(kind, n)).map_err(|_| format!("invalid row number: {n}"))
            }
            ["menu-item", k] => k.parse().map(ScriptAction::MenuItem).map_err(|_| format!("invalid item number: {k}")),
            ["menu-close"] => Ok(ScriptAction::MenuClose),
            ["term-menu", x, y] => Ok(ScriptAction::TermMenu(x.parse().map_err(|_| format!("invalid term-menu X: {x}"))?, y.parse().map_err(|_| format!("invalid term-menu Y: {y}"))?)),
            ["reader-menu", x, y] => Ok(ScriptAction::ReaderMenu(x.parse().map_err(|_| format!("invalid reader-menu X: {x}"))?, y.parse().map_err(|_| format!("invalid reader-menu Y: {y}"))?)),
            ["dialog-key", name] => match name.to_ascii_lowercase().as_str() {
                "enter" => Ok(ScriptAction::DialogKey(0xff0d)),
                "esc" | "escape" => Ok(ScriptAction::DialogKey(0xff1b)),
                "tab" => Ok(ScriptAction::DialogKey(0xff09)),
                "space" => Ok(ScriptAction::DialogKey(0x20)),
                // The keys that move an open menu's items (`menu::scroll_by_key`).
                "up" => Ok(ScriptAction::DialogKey(0xff52)),
                "down" => Ok(ScriptAction::DialogKey(0xff54)),
                "pageup" => Ok(ScriptAction::DialogKey(0xff55)),
                "pagedown" => Ok(ScriptAction::DialogKey(0xff56)),
                "home" => Ok(ScriptAction::DialogKey(0xff50)),
                // The caret's keys of a field (to put it inside a word on the rig).
                "left" => Ok(ScriptAction::DialogKey(0xff51)),
                "right" => Ok(ScriptAction::DialogKey(0xff53)),
                "end" => Ok(ScriptAction::DialogKey(0xff57)),
                _ => Err(format!("invalid dialog key: {name}")),
            },
            ["reader-next"] => Ok(ScriptAction::ReaderStep(1)),
            ["reader-prev"] => Ok(ScriptAction::ReaderStep(-1)),
            ["reader-tools"] => Ok(ScriptAction::ReaderTools),
            ["reader-previous"] => Ok(ScriptAction::ReaderPrevious),
            ["reader-refresh"] => Ok(ScriptAction::ReaderRefresh),
            ["reader-actions"] => Ok(ScriptAction::ReaderActions),
            ["reader-zoom", "in"] => Ok(ScriptAction::ReaderZoom(1)),
            ["reader-zoom", "out"] => Ok(ScriptAction::ReaderZoom(-1)),
            ["reader-zoom", "reset"] => Ok(ScriptAction::ReaderZoom(0)),
            // `reader-select A B`: the words A to B of the shown text (runs of non-blanks, counted from 1); `reader-copy`: Ctrl+C in the text.
            ["reader-select", a, b] => match (a.parse(), b.parse()) { (Ok(a), Ok(b)) if a >= 1 && b >= a => Ok(ScriptAction::ReaderSelect(a, b)), _ => Err(format!("invalid words: {a} {b}")) },
            ["reader-copy"] => Ok(ScriptAction::ReaderCopy),
            ["reader-scroll", dy] => dy.parse().map(ScriptAction::ReaderScroll).map_err(|_| format!("invalid scroll amount: {dy}")),
            ["wait", ms] => ms.parse().map(ScriptAction::Wait).map_err(|_| format!("invalid wait duration: {ms}")),
            _ => Err(format!("invalid script action: {part}")),
        }
    }).collect()
}

/// When each script action is due. It knows nothing about the window's exit time: the window quits only at
/// `--exit-after` or on close, whatever the script does or leaves undone.
pub struct Schedule { actions: Vec<ScriptAction>, index: usize, due: Option<Instant> }
impl Schedule {
    pub fn new(actions: Vec<ScriptAction>) -> Self { Self { actions, index: 0, due: None } }
    pub fn start(&mut self, now: Instant) -> Option<Instant> { self.due = (!self.actions.is_empty()).then_some(now); self.due }
    pub fn due(&self) -> Option<Instant> { self.due }
    #[cfg(test)]
    fn done(&self) -> usize { self.index }
    /// The action that is due at `now`; the next one is due after this one's `wait` (for `wait` actions).
    pub fn take_due(&mut self, now: Instant) -> Option<ScriptAction> {
        if !self.due.is_some_and(|due| now >= due) || self.index >= self.actions.len() { return None; }
        let action = self.actions[self.index].clone(); self.index += 1;
        let wait = if let ScriptAction::Wait(ms) = action { ms } else { 0 };
        self.due = (self.index < self.actions.len()).then(|| now + Duration::from_millis(wait));
        Some(action)
    }
}

/// The terminal node of the visible tab. The window holds at most one; the session units own the sessions themselves.
struct Open { session: String, tree_id: u64, pane: Pane, placed: Option<(Rect, u32)> }

/// One key press and release, as the keyboard adapter would deliver it.
fn key_events(ch: char) -> [InputEvent; 2] {
    let (keysym, text) = match ch { '\n' => (0xff0d, None), '\t' => (0xff09, None), c => (c as u32, Some(c.to_string())) };
    let unshifted = ch.to_lowercase().next().map_or(keysym, |c| if ch == '\n' || ch == '\t' { keysym } else { c as u32 });
    let key = |pressed| InputEvent::Key { raw: 0, keysym, unshifted, base: unshifted, keypad: false, text: if pressed { text.clone() } else { None }, mods: Modifiers::default(), pressed, repeat: false };
    [key(true), key(false)]
}

/// One press and release of a key that has no text.
fn dialog_key_events(keysym: u32) -> [InputEvent; 2] {
    let key = |pressed| InputEvent::Key { raw: 0, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods: Modifiers::default(), pressed, repeat: false };
    [key(true), key(false)]
}

pub struct Ui {
    /// The window has the keyboard (from the compositor).
    win_focus: bool,
    /// What the terminal node was last told about its focus.
    pane_focus_told: bool,
    pub model: Model,
    pub state: ViewState,
    root: Node,
    laid: Laid,
    players: Players,
    measures: MeasureCache,
    stats: Arc<UiStats>,
    schedule: Schedule,
    started: Instant,
    data: Option<Data>,
    pub freeze_anim: bool,
    handle: Option<LoopHandle<'static, Win>>,
    term_stats: TermStats,
    pane: Option<Open>,
    /// When the node asked to be woken (the loop has one exact-time slot, shared with the script).
    pane_due: Option<Instant>,
    /// The keyboard goes to the terminal.
    focus_term: bool,
    /// A button pressed inside the terminal is still down: moves and the release belong to the node.
    grab: bool,
    /// Fingers that went down inside the terminal and have not lifted yet.
    touch_term: Vec<i32>,
    /// The finger outside the terminal, its glide and the time of the long touch (see `touch.rs`).
    touch: touch::Touch,
    over_term: bool,
    /// The state file, the launch of a session from "+" and the tab to return to (see `launch.rs`).
    link: launch::Link,
    /// Requests from the instance transport (filled by its source in the loop, taken in `wake`), and the commands
    /// taken from them that wait their turn: the queue is this window's own (see `commands.rs`).
    inbox: Option<commands::Inbox>,
    commands: std::collections::VecDeque<rustam_instance::Command>,
    /// The token of the last request that came with one, until the window has asked the compositor to raise itself.
    activation: Option<String>,
    /// The divider the pointer holds (set by the tree's `DragStart`, cleared by `DragEnd`).
    drag: Option<Drag>,
    /// A button pressed outside the terminal is still down: moves and the release belong to the tree.
    tree_grab: bool,
    /// Keys the window took (by scancode): their release is not the terminal's either.
    swallowed: Vec<u32>,
    /// The context menu that is open, if any: the only copy of that fact (see `menu.rs`).
    menu: Option<Menu>,
    /// "Send to a session": the live session selected last and the requests waiting for answers (`conversation.rs`).
    sending: conversation::Sending,
    /// The reader of the selected saved conversation: the only copy of that fact (see `reader.rs`).
    reader: reader::Host,
    /// The dialog that is open, if any: the only copy of that fact (see `dialog.rs`).
    dialog: Option<Dialog>,
    /// The toasts: the queue, the one shown and its time (see `toast.rs`).
    toasts: toast::Toasts,
    /// The one owner of the project registry: the right to write and to delete, and the registry open for writing that
    /// every writer of the window goes through (see `registry.rs`).
    registry: registry::Gate,
    /// The field of the overview page that has the keyboard and the summaries Claude is writing (see `overview.rs`).
    overview: overview::Overview,
    /// The project the dialog made, until the model shows it (see `new_project.rs`).
    new_project: new_project::NewProject,
    /// The way to the system's folder chooser and back (see `picker.rs`).
    picker: picker::Picker,
    /// The icon chooser of "Icon…" and the file it waits for (see `icon_picker.rs`).
    icon_picker: icon_picker::IconPicker,
    /// The project chooser of "Move to project…" (see `move_picker.rs`).
    move_picker: move_picker::MovePicker,
    /// The deletion that waits for a session's end, and the stops of background jobs in flight (`delete.rs`).
    deleting: delete::Deleting,
    /// The "Quick reference" popup (see `quick_ref.rs`).
    quick: quick_ref::QuickRef,
    /// The batch of "Generate missing summaries" while it runs (see `header_menu.rs`).
    batch: Option<header_menu::Batch>,
    /// What the window takes from the hub's config (see `settings.rs`): the last load's, until the next one.
    settings: settings::Settings,
    /// The tray item asked for with `--tray` (until `attach` puts it up) and the one that is up (see `tray.rs`).
    tray_wanted: Option<rustam_tray::TrayConfig>,
    tray: Option<tray::Link>,
    /// The account bar and its menu: the only copy of that fact (see `account.rs`).
    account: account::Strip,
    /// What was read of the usage limits and the window of them (see `usage.rs`).
    usage: usage::Usage,
    /// The hub's trash as the settings page shows it: who may empty it, the one count or emptying at work.
    trash: settings_dialog::Trash,
    /// The search field of the project column: the query and who has the keyboard (see `search.rs`).
    search: search::Search,
    /// The pinned row in the hand while it is dragged to a new place, and the place shown (see `reorder.rs`).
    reorder: reorder::Reorder,
    /// The pictures of the project badges, made at their first showing (see `icons.rs`).
    icons: icons::Cache,
    /// The tooltip that waits or is shown: the only copy of that fact (see `tooltip.rs`).
    tip: tooltip::Tip,
}
impl Ui {
    pub fn new(model: Model, stats: Arc<UiStats>, render_stats: Arc<RenderStats>, script: Vec<ScriptAction>) -> Self {
        let now = Instant::now();
        let state = ViewState::default();
        let root = menu::wrap(view_with(&model, &state, None, view::Chrome::default()), None, &state.tree.scroll, state.viewport, state.scale120);
        Self { win_focus: false, pane_focus_told: false, touch_term: Vec::new(), touch: touch::Touch::default(), model, state, root, laid: Laid::default(), players: Players::new(now, render_stats), measures: MeasureCache::default(), stats, schedule: Schedule::new(script), started: now, data: None, freeze_anim: false, handle: None, term_stats: TermStats::default(), pane: None, pane_due: None, focus_term: false, grab: false, over_term: false, link: launch::Link::default(), inbox: None, commands: std::collections::VecDeque::new(), activation: None, drag: None, tree_grab: false, swallowed: Vec::new(), menu: None, sending: conversation::Sending::default(), reader: reader::Host::default(), dialog: None, toasts: toast::Toasts::default(), registry: registry::Gate::default(), overview: overview::Overview::default(), new_project: new_project::NewProject::default(), picker: picker::Picker::default(), icon_picker: icon_picker::IconPicker::default(), move_picker: move_picker::MovePicker::default(), quick: quick_ref::QuickRef::default(), batch: None,settings: settings::Settings::default(), tray_wanted: None, tray: None, account: account::Strip::sample(), usage: usage::Usage::sample(), trash: Default::default(), search: search::Search::default(), reorder: reorder::Reorder::default(), icons: icons::Cache::default(), tip: tooltip::Tip::default(), deleting: delete::Deleting::default() }
    }
    pub fn initial(&mut self, cx: &mut Cx) {
        self.schedule.start(cx.now());
        // The ring's 5-minute re-read starts with the window (`Usage::arm`; nothing on the sample window).
        self.usage.arm(cx.now());
    }
    /// Take the data from the hub's store and watch it for changes (joins the loop in `attach`).
    pub fn live_data(&mut self, paths: rustam_data::load::Paths) { self.registry = registry::Gate::real(paths.clone()); self.data =Some(Data::new(paths, self.stats.clone())); self.model = Model::loading(); self.account = account::Strip::default(); self.usage.go_live(); self.trash.go_live(&rustam_data::write::empty_trash_access(&rustam_data::store::sessions_fs::trash_root())); self.root = self.compose(self.work_rect(&self.laid)); }
    /// Show a new model: rebuild only when it differs from the shown one.
    pub fn apply_model(&mut self, mut next: Model, cx: &mut Cx) -> bool {
        self.inject_dead(&mut next);
        if next == self.model { return false; }
        let first = self.model.loading && !next.loading;
        self.model = next;
        self.icons.retain(&self.model.projects);
        self.sync_tray();
        if first || !self.model.projects.iter().any(|p| p.id == self.state.selected_project) {
            // The project of the last run, when it is still there; otherwise the one of the launch folder.
            let restored = if first { self.restored_project() } else { None };
            let cwd = std::env::current_dir().unwrap_or_default();
            if let Some(id) = restored.or_else(|| initial_selection(&self.model, &cwd)) { self.state.selected_project = id; self.state.tree.scroll.remove(&view::SESSION_SCROLL); }
            // The home project, as the old hub at start: registered when missing, selected without a project of the last run.
            if first && let Some(home) = std::env::var_os("HOME").map(std::path::PathBuf::from) { self.start_home(&home, restored.is_some(), cx); }
        }
        // The project the dialog just made, once the model holds it.
        self.resolve_new_project();
        if self.state.selected_session.is_some_and(|id| !self.model.sessions.iter().any(|s| s.id == id && s.project_id == self.state.selected_project)) { self.state.selected_session = None; }
        if self.state.reading.is_some() && self.state.reading != self.state.selected_session { self.state.reading = None; }
        let by_owner = self.resolve_want().unwrap_or(false);
        self.sync_pane(by_owner);
        // The row in the hand stays while the new lists (and the selection they follow) still have it.
        self.reorder_keep();
        self.rebuild(cx);
        true
    }
    /// Run a call on the terminal node. The loop has one exact-time slot: the node's own request is kept apart
    /// and given back together with whatever was asked before it. The slot follows the node's terms after every call
    /// (`Pane::due`): a term the node dropped (a released trough) is not asked for again.
    fn with_pane<R>(&mut self, cx: &mut Cx, f: impl FnOnce(&mut Pane, &mut Cx) -> R) -> Option<R> {
        let open = self.pane.as_mut()?;
        let out = f(&mut open.pane, cx);
        // The node's times are read from it (`Pane::due`), not from what it asked: a term it dropped leaves `pane_due`,
        // and with it the window's slot (`Ui::due`).
        self.pane_due = open.pane.due();
        // What the node asked of the window meanwhile (its toast, its context menu: `term::Ask`).
        let asks = self.pane.as_mut().map(|open| open.pane.take_asks()).unwrap_or_default();
        for ask in asks { self.pane_asked(ask, cx); }
        Some(out)
    }
    /// The node follows the selected row: a row with a terminal has exactly one node, any other row has none.
    /// A new node connects with `take` only when the owner chose the row.
    /// The reader follows the same row: a saved conversation has one, a row with a terminal or none has not.
    fn sync_pane(&mut self, by_owner: bool) {
        self.reader.sync(selected_reader(&self.model, &self.state));
        // A kept reader tab whose row went from the model goes with it.
        let model = &self.model;
        self.reader.retain(|row| model.sessions.iter().any(|s| s.id == row));
        // A held last screen (the session ended while it was shown) keeps its node; with the node it goes for good.
        let wanted = view::selected_screen(&self.model, &self.state).map(str::to_string);
        if self.pane.as_ref().map(|o| &o.session) == wanted.as_ref() { return; }
        self.state.held = None;
        self.pane = None; self.pane_due = None; self.touch_term.clear(); self.grab = false; self.over_term = false; self.focus_term = false; self.pane_focus_told = false;
        let Some(session) = wanted else { return };
        let redo = self.redo_for(&session);
        match Pane::with_look(session.clone(), by_owner, self.term_stats.clone(), self.settings.look.clone()) {
            Ok(mut pane) => {
                pane.set_redo(redo);
                // The window's strip "Session ended" says that the program exited (`bar::with_ended_strip`).
                pane.set_end_shown_outside(true);
                if let Some(handle) = &self.handle { pane.give_loop(handle); }
                self.focus_term = by_owner;
                self.selected_live(&session);
                self.pane = Some(Open { tree_id: stable_id(&session), session, pane, placed: None });
            }
            Err(error) => eprintln!("rustam: terminal {session}: {error}"),
        }
    }
    /// The leaf's rectangle from the layout goes to the node.
    fn place_pane(&mut self, cx: &mut Cx) {
        let Some(rect) = self.laid.get(TERM_VIEW).map(|item| app_rect(item.rect)) else { return };
        let scale = self.state.scale120;
        let Some(open) = self.pane.as_mut() else { return };
        if open.placed == Some((rect, scale)) { return; }
        open.placed = Some((rect, scale));
        if let Some(size) = self.with_pane(cx, |pane, cx| { pane.set_rect(rect, scale, cx); pane.size_message() }) { self.link.remember_size(&size); }
    }
    fn in_term(&self, x: f64, y: f64) -> bool {
        let (Some(_), Some(item)) = (&self.pane, self.laid.get(TERM_VIEW)) else { return false };
        let (r, p) = (item.rect, self.point(x, y));
        let inside = |r: RectPx| p.x >= r.x && p.x < r.right() && p.y >= r.y && p.y < r.bottom();
        // The strip "Session ended" over the terminal's bottom takes the pointer for its buttons.
        inside(r) && !self.laid.get(bar::ended_key()).is_some_and(|strip| inside(strip.rect))
    }
    /// The tree of the window: the model's view, and over it the open menu, the toast and the dialog (in that order).
    /// `work` is the work area the toast is centred over.
    fn compose(&self, work: RectPx) -> Node {
        let (search_field, search_rows) = self.search_parts();
        let chrome = view::Chrome { strip: Some(self.account.bar(self.state.project_folded)), ring: Some(self.usage.ring_node()), search_field: Some(search_field), search_rows, reorder: self.reorder_lanes() };
        let mut tree = menu::wrap(view_with(&self.model, &self.state, self.reader.node(&self.state, self.reader_head().as_ref()).or_else(|| self.overview_node()), chrome), self.menu.as_ref(), &self.state.tree.scroll, self.state.viewport, self.state.scale120);
        // The picture of a row in the hand, over the lists and under the windows that come after it.
        tree.children.extend(self.reorder_ghost());
        tree.children.extend(self.icon_branch());
        tree.children.extend(self.move_branch());
        tree.children.extend(self.quick_branch());
        tree.children.extend(self.usage.popup(self.state.tree.scroll.get(&usage::USAGE_SCROLL).copied().unwrap_or_default().y, self.state.scale120));
        tree.children.extend(self.account.menu_branch(&self.header_items()));
        // The settings page has the toast over it (the old hub said the trash's result on the Settings dialog itself); a
        // branch painted after the modal one takes the pointer, so a click closes that toast as anywhere else.
        let toast = self.toasts.branch(work, self.state.scale120);
        let (under, over) = if matches!(self.dialog, Some(dialog::Dialog::Settings(_))) { (None, toast) } else { (toast, None) };
        tree.children.extend(under);
        tree.children.extend(self.dialog.as_ref().map(|d| dialog::branch(d, self.state.viewport, self.state.scale120)));
        // "Empty the hub trash?" over the settings page (the old hub's `AlertDialog` over its Settings dialog).
        tree.children.extend(self.dialog.as_ref().and_then(|d| settings_dialog::question_branch(d, self.state.viewport, self.state.scale120)));
        tree.children.extend(over);
        // The tooltip over everything.
        tree.children.extend(self.tip.branch(self.state.scale120));
        tree
    }
    /// The work area of the last layout (the whole window before there is one).
    fn work_rect(&self, laid: &Laid) -> RectPx { laid.get(Key::from_text("work-panel")).map_or(RectPx { x: 0, y: 0, w: self.state.viewport.w, h: self.state.viewport.h }, |i| i.rect) }
    fn rebuild(&mut self, cx: &mut Cx) -> (usize, u64) {
        self.refresh_menu();
        // The one path of the checks of the new session's form: the line follows its texts and what the window knows now.
        self.recheck_new_session();
        self.reader.prepare(&mut self.state, cx, &self.measures, &self.settings.look);
        {
            let measure = TextMeasure::new(cx, &self.measures);
            self.toasts.fit(&measure, self.state.scale120);
            self.tip.fit(&measure, self.state.scale120);
            if let Some(dialog) = self.dialog.as_mut() { dialog.fit(&measure, self.state.scale120); }
            if let Some(menu) = self.menu.as_mut() { menu.fit(&measure, self.state.scale120); }
        }
        let work = self.work_rect(&self.laid);
        self.root = self.compose(work);
        self.stats.rebuilds.fetch_add(1, Ordering::Relaxed);
        let mut next = layout_with_state(&self.root, self.state.viewport, self.state.scale120, &TextMeasure::new(cx, &self.measures), &self.state.tree);
        self.stats.layouts.fetch_add(1, Ordering::Relaxed);
        // The toast is centred over the work area, and this layout has just moved it: put the toast over the new place.
        if self.toasts.is_shown() && self.work_rect(&next) != work {
            self.root = self.compose(self.work_rect(&next));
            next = layout_with_state(&self.root, self.state.viewport, self.state.scale120, &TextMeasure::new(cx, &self.measures), &self.state.tree);
            self.stats.layouts.fetch_add(1, Ordering::Relaxed);
        }
        // A shown tooltip whose node this layout no longer has goes with it (not at the next move of the pointer).
        if self.tip.lost(&next) {
            self.root = self.compose(self.work_rect(&next));
            next = layout_with_state(&self.root, self.state.viewport, self.state.scale120, &TextMeasure::new(cx, &self.measures), &self.state.tree);
            self.stats.layouts.fetch_add(1, Ordering::Relaxed);
        }
        let dirty = diff(&self.laid, &next);
        let area: u64 = dirty.iter().map(|r| (r.w.max(0) as u64) * (r.h.max(0) as u64)).sum();
        self.stats.marked_area.fetch_add(area, Ordering::Relaxed);
        self.stats.marks.fetch_add(dirty.len() as u64, Ordering::Relaxed);
        for &r in &dirty { cx.mark(app_rect(r)); }
        self.laid = next;
        reconcile(&mut self.state.tree, &self.laid);
        self.place_pane(cx);
        self.reader_ime(cx);
        self.dialog_ime(cx);
        self.overview_ime(cx);
        self.search_ime(cx);
        self.icon_ime(cx);
        self.move_ime(cx);
        self.quick_ime(cx);
        let placements: Vec<_> = anim_rects(&self.laid).into_iter().filter_map(|(key, asset, rect, fps)| Some((key.0, crate::anim::numbered(asset)?, app_rect(rect), f64::from(fps), !self.freeze_anim))).collect();
        self.players.sync(&placements, cx.now(), cx);
        (dirty.len(), area)
    }
    fn select_project(&mut self, id: u64) -> bool {
        if self.state.selected_project == id || !self.model.projects.iter().any(|p| p.id == id) { return false; }
        self.state.selected_project = id;
        self.state.selected_session = None;
        self.state.delegates_open = false;
        self.state.reading = None;
        self.state.tree.scroll.remove(&view::SESSION_SCROLL);
        true
    }
    /// The script's `open-session ID`: the row whose terminal is the session ID is selected (its project first). A window
    /// without data behind it (the sample) has no row for a session started beside it: the row comes in the selected
    /// project as the data makes the row of a rustam session that has no transcript yet (`data::own_row`), then it is selected.
    fn open_session(&mut self, session: &str) -> bool {
        let found = self.model.sessions.iter().find(|s| s.terminal.as_deref() == Some(session)).map(|s| (s.project_id, s.id));
        let (project, id) = match found {
            Some(found) => found,
            None if self.data.is_none() => {
                let (project, id) = (self.state.selected_project, stable_id(session));
                let running = Some(rustam_proto::ProgramState::Running);
                self.model.sessions.push(model::SessionRow { id, project_id: project, name: "session".into(), subtitle: data::program_words(running.as_ref()), live: true,
                    status: model::Status::Idle, time: String::new(), terminal: Some(session.to_string()), card: None,
                    own: Some(model::OwnState { state: running, agents: 0, tasks: 0 }), claude: None, transcript: None, foreign_pid: None });
                (project, id)
            }
            None => return false,
        };
        if self.state.selected_project != project && self.select_project(project) { self.persist_project(); }
        self.select_session(id)
    }
    fn select_session(&mut self, id: u64) -> bool {
        if self.state.selected_session == Some(id) || !self.model.sessions.iter().any(|s| s.id == id && s.project_id == self.state.selected_project) { return false; }
        self.state.selected_session = Some(id); self.state.reading = None; true
    }
    fn apply(&mut self, outcome: Outcome, cx: &mut Cx) -> (usize, u64) {
        let mut changed = outcome.changed;
        let (mut by_owner, mut refocus) = (false, false);
        for action in outcome.actions {
            match action {
                Action::SecondaryClick(key, point) => changed |= self.open_menu(key, point),
                Action::DismissOverlay(id) if id == menu::menu_key() => changed |= self.close_menu(),
                Action::DismissOverlay(id) if id == icon_picker::popup_key() => changed |= self.icon_close(cx),
                Action::DismissOverlay(id) if id == move_picker::popup_key() => changed |= self.move_close(cx),
                Action::DismissOverlay(id) if id == quick_ref::popup_key() => changed |= self.quick_close(cx),
                Action::DismissOverlay(id) if id == usage::popup_key() => changed |= self.usage.close(),
                Action::DismissOverlay(id) if id == account::menu_key() => changed |= self.account.close(),
                Action::Click(key) | Action::DoubleClick(key) => {
                    if let Some(k) = dialog::button_index(key).or_else(|| settings_dialog::question_button(key)) { changed |= self.dialog_button(k, cx); }
                    else if let Some(k) = dialog::field_index(key) { changed |= self.dialog_field_clicked(k); }
                    else if key == toast::toast_button_key() { changed |= self.toast_button(cx); }
                    else if key == toast::toast_key() { changed |= self.toast_clicked(cx); }
                    else if let Some(done) = self.icon_click(key, cx) { changed |= done; }
                    else if let Some(done) = self.move_click(key, cx) { changed |= done; }
                    else if let Some(done) = self.quick_click(key, cx) { changed |= done; }
                    else if let Some(done) = self.chrome_click(key, cx) { changed |= done; }
                    else if let Some(k) = self.menu.as_ref().and_then(|m| menu::item_index(key, m.items.len())) { changed |= self.choose_item(k, cx); }
                    else if let Some(done) = self.overview_click(key, cx) { changed |= done; }
                    else if let Some(done) = self.search_click(key, cx) { changed |= done; }
                    else if let Some(id) = self.model.projects.iter().find(|p| project_key(p.id) == key).map(|p| p.id) {
                        self.link.cancel_restore();
                        if self.select_project(id) { changed = true; self.persist_project(); }
                    }
                    else if let Some((id, has_terminal)) = self.model.sessions.iter().find(|s| session_key(s.id) == key).map(|s| (s.id, s.terminal.is_some())) {
                        self.link.cancel_restore();
                        let moved = self.select_session(id);
                        changed |= moved; by_owner |= moved;
                        if moved { self.persist_tab(); }
                        // The row of the open reader chosen again: back from the previous transcript, or the file read again.
                        else if self.reader.row() == Some(id) { changed |= self.reader_refresh(true, cx); }
                        refocus |= has_terminal && self.state.selected_session == Some(id);
                    }
                    else if let Some(id) = self.model.background.iter().find(|b| background_key(b.id) == key).map(|b| b.id) {
                        // Choosing a background row is "Attach".
                        self.link.cancel_restore();
                        changed |= self.attach_background(id, cx);
                    }
                    else if let Some(done) = self.reader_click(key, cx) { changed |= done; }
                    else if key == Key::from_text(READER_TOOLS) { changed |= self.reader.tools(); }
                    else if key == Key::from_text("overview") {
                        self.link.cancel_restore();
                        self.state.reading = None;
                        if self.state.selected_session.take().is_some() { changed = true; self.persist_tab(); }
                    }
                    else if key == Key::from_text("fold-projects") { self.fold(Side::Projects); changed = true; }
                    else if key == Key::from_text("fold-sessions") { self.fold(Side::Sessions); changed = true; }
                    else if key == Key::from_text("new-session") { changed |= self.open_new_dialog(cx); }
                    else if key == Key::from_text("new-project") { changed |= self.open_new_project(None, cx); }
                    else if key == Key::from_text(FOREIGN_SHOW) { changed |= self.foreign_show(); }
                    else if key == Key::from_text(FOREIGN_MONITOR) { changed |= self.foreign_monitor(); }
                    else if key == Key::from_text(FOREIGN_READ) { changed |= self.foreign_read(); }
                    else if key == Key::from_text(RESUME_TAB) { changed |= self.resume_tab(cx); }
                    else if key == Key::from_text(DROP_TAB) { changed |= self.drop_tab(); }
                    else if key == Key::from_text(view::READ_TAB) { changed |= self.read_tab(); }
                    else if let Some(done) = self.bar_tool_click(key, cx) { changed |= done; }
                    else if let Some(done) = self.bar_click(key) { changed |= done; }
                    else if let Some(i) = (0..4).find(|i| Key::from_text("section").child_number(*i as u64) == key) { self.state.collapsed[i] = !self.state.collapsed[i]; changed = true; self.persist_collapsed(); }
                    else if key == view::delegates_key() { self.state.delegates_open = !self.state.delegates_open; changed = true; }
                    else if key == view::sessions_header_key() { self.state.sessions_open = !self.state.sessions_open; changed = true; }
                }
                // A row taken in the hand is dimmed in its list at once (`reorder`, the old hub's `drag-source`).
                Action::DragStart(key, point) => if self.reorder_start(key, point) { changed = true; } else {
                    let side = if key == Key::from_text("project-divider") { Some(Side::Projects) } else if key == Key::from_text("session-divider") { Some(Side::Sessions) } else { None };
                    // The drag starts from the column as shown (narrowed in a narrow window), where the divider stands.
                    let shown = self.state.shown_columns();
                    self.drag = side.map(|side| Drag { side, start: if side == Side::Projects { shown.0 } else { shown.1 }, down_x: point.x });
                },
                Action::DragMove(point) => {
                    changed |= self.reorder_move(point);
                    if let Some(drag) = self.drag {
                        let dx = (point.x - drag.down_x) as f32 * 120.0 / self.state.scale120 as f32;
                        let column = drag.start.dragged(dx, self.state.widest(drag.side == Side::Projects));
                        if column != self.column(drag.side) { self.set_column(drag.side, column); changed = true; }
                    }
                }
                // The result is written once, here: the working copy in `ViewState` was the owner while the pointer held the divider.
                // A pinned row in the hand is dropped here too: the registry is asked, the line goes.
                Action::DragEnd(_) => {
                    changed |= self.reorder_end(cx);
                    if self.drag.take().is_some() { self.persist_columns(); }
                }
                Action::Scrolled(key, _) => {
                    if key == READER_SCROLL { self.reader.scrolled(&self.state); }
                    if key == reader::compose_scroll_key() { self.reader.compose_scrolled(&self.state); }
                    changed = true;
                }
                _ => {}
            }
        }
        self.sync_pane(by_owner);
        if refocus && self.pane.is_some() { self.focus_term = true; }
        if changed { self.rebuild(cx) } else { (0, 0) }
    }
    fn column(&self, side: Side) -> Column { match side { Side::Projects => self.state.projects_column(), Side::Sessions => self.state.sessions_column() } }
    fn set_column(&mut self, side: Side, column: Column) { match side { Side::Projects => self.state.set_projects_column(column), Side::Sessions => self.state.set_sessions_column(column) } }
    /// The «‹» / «›» button: the other state, the full width is kept.
    fn fold(&mut self, side: Side) { let column = self.column(side).toggled(); self.set_column(side, column); self.persist_columns(); }
    /// F9: the project panel goes away or comes back.
    fn toggle_panel(&mut self) { self.state.projects_hidden = !self.state.projects_hidden; self.persist_columns(); }
    /// A row of the session column chosen by the owner (a click, Ctrl+Tab, Ctrl+1..9): the same steps as the click.
    fn choose_session(&mut self, id: u64, cx: &mut Cx) -> (usize, u64) {
        self.link.cancel_restore();
        if !self.select_session(id) { return (0, 0); }
        self.persist_tab(); self.sync_pane(true);
        if self.pane.is_some() { self.focus_term = true; }
        self.rebuild(cx)
    }
    /// The next (`delta` 1) or previous (-1) row of the session column, round the ring.
    fn step_session(&mut self, delta: i32, cx: &mut Cx) -> (usize, u64) {
        let ring = view::session_ring(&self.model, &self.state);
        if ring.is_empty() { return (0, 0); }
        let len = ring.len() as i32;
        let next = match self.state.selected_session.and_then(|id| ring.iter().position(|r| *r == id)) {
            Some(at) => (at as i32 + delta).rem_euclid(len),
            None => if delta > 0 { 0 } else { len - 1 },
        };
        self.choose_session(ring[next as usize], cx)
    }
    fn run_chord(&mut self, chord: Chord, cx: &mut Cx) -> (usize, u64) {
        match chord {
            Chord::TogglePanel => { self.toggle_panel(); self.rebuild(cx) }
            Chord::Step(delta) => self.step_session(delta, cx),
            Chord::FocusSearch => self.search_chord(cx),
            Chord::QuickReference => self.quick_chord(cx),
            Chord::NewSession => { self.open_new_dialog(cx); (0, 0) }
            Chord::NewProject => { self.open_new_project(None, cx); (0, 0) }
            // The old hub's `close-tab`: the selected open session is closed as by the bar's close button (with its
            // question "who is alive" when it asks one); a reader tab closes; a saved conversation or an overview: nothing.
            Chord::CloseSession => if self.bar_do(bar::Act::Close) || self.close_selected_reader(cx) { self.rebuild(cx) } else { (0, 0) },
            Chord::Quit => { cx.quit(); (0, 0) }
            Chord::Number(n) => match view::session_ring(&self.model, &self.state).get(n) { Some(&id) => self.choose_session(id, cx), None => (0, 0) },
        }
    }
    /// The pointer's shape over what lies under it, told to the window (which asks the compositor only on a change).
    /// Only an outcome of a pointer event knows it: the tree names it from the nodes under the point (or the node that
    /// holds the pointer while a drag goes on); any other outcome carries the default and says nothing.
    fn set_cursor(&self, cursor: Cursor, cx: &mut Cx) { cx.cursor(cursor); }
    fn point(&self, x: f64, y: f64) -> Point { let s = self.state.scale120 as f64 / 120.0; Point { x: (x * s).floor() as i32, y: (y * s).floor() as i32 } }
    /// One step of the script and what it changed on the screen: the rectangles and the area every rebuild of the step
    /// marked, whoever made it. A step that opens a dialog, presses the pointer or shows a toast rebuilds inside the act it
    /// calls, and its branch of `run_script` has no rebuild of its own to return.
    fn run_step(&mut self, action: ScriptAction, cx: &mut Cx) -> (u64, u64) {
        let seen = |s: &UiStats| (s.marks.load(Ordering::Relaxed), s.marked_area.load(Ordering::Relaxed));
        let before = seen(&self.stats);
        let _ = self.run_script(action, cx);
        let after = seen(&self.stats);
        (after.0 - before.0, after.1 - before.1)
    }
    fn run_script(&mut self, action: ScriptAction, cx: &mut Cx) -> (usize, u64) {
        match action {
            // Script numbers are positions in the lists, as the help says; row ids are hashes with real data.
            ScriptAction::SelectProject(n) => {
                let id = usize::try_from(n).ok().and_then(|n| self.model.projects.get(n)).map(|p| p.id);
                self.link.cancel_restore();
                if id.is_some_and(|id| self.select_project(id)) { self.persist_project(); self.sync_pane(false); self.rebuild(cx) } else { (0, 0) }
            }
            ScriptAction::SelectSession(n) => {
                let selected = self.state.selected_project;
                let id = usize::try_from(n).ok().and_then(|n| self.model.sessions.iter().filter(|s| s.project_id == selected).nth(n)).map(|s| s.id);
                self.link.cancel_restore();
                if id.is_some_and(|id| self.select_session(id)) { self.persist_tab(); self.sync_pane(true); self.rebuild(cx) } else { (0, 0) }
            }
            ScriptAction::OpenSession(session) => {
                self.link.cancel_restore();
                if self.open_session(&session) { self.persist_tab(); self.sync_pane(true); self.rebuild(cx) } else { (0, 0) }
            }
            ScriptAction::Fold(side) => { self.fold(side); self.rebuild(cx) }
            ScriptAction::TogglePanel => self.run_chord(Chord::TogglePanel, cx),
            ScriptAction::StepSession(delta) => self.step_session(delta, cx),
            // Press on the divider, move by `dx` (twice: the first move starts the drag), release.
            ScriptAction::DragDivider(side, dx) => {
                let key = Key::from_text(if side == Side::Projects { "project-divider" } else { "session-divider" });
                let Some(rect) = self.laid.get(key).map(|item| item.rect) else { return (0, 0) };
                let k = 120.0 / f64::from(self.state.scale120);
                let (x, y) = (f64::from(rect.x + rect.w / 2) * k, f64::from(rect.y + rect.h / 2) * k);
                let to = x + f64::from(dx);
                for ev in [InputEvent::PointerMove { x, y }, InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, InputEvent::PointerMove { x: to, y }, InputEvent::PointerMove { x: to, y }, InputEvent::PointerButton { x: to, y, button: 0x110, pressed: false }] { self.event(ev, cx); }
                (0, 0)
            }
            ScriptAction::NewSession => if self.launch(cx) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::NewDialog => { self.open_new_dialog(cx); (0, 0) }
            ScriptAction::DialogField(n, text) => if self.dialog_set_field(n, &text) || self.project_set_field(n, &text) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::NewProject => { self.open_new_project(None, cx); (0, 0) }
            ScriptAction::Quit => self.run_chord(Chord::Quit, cx),
            ScriptAction::NewProjectHere(n) => { if let Some(id) = self.model.projects.get(n).map(|p| p.id) { self.open_new_project_here(id, cx); } (0, 0) }
            ScriptAction::DialogProgram(program) => if self.dialog_set_program(program) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::DialogChoose(path) => if self.dialog_choose_answer(path) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::Icon(step) => self.script_icon(step, cx),
            ScriptAction::Move(step) => self.script_move(step, cx),
            ScriptAction::Delete(step) => self.script_delete(step, cx),
            ScriptAction::Quick(step) => self.script_quick(step, cx),
            ScriptAction::AccountItem(k) => if self.chrome_click(account::item_key(k), cx) == Some(true) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ResumeTab => if self.resume_tab(cx) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::DropTab => if self.drop_tab() { self.sync_pane(false); self.rebuild(cx) } else { (0, 0) },
            ScriptAction::Bar(act) => if self.bar_do(act) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::BarTool(tool) => if self.bar_tool(tool, cx) { self.sync_pane(false); self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ReadTab => if self.read_tab() { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ScrollProjects(dy) => {
                let Some(item) = self.laid.get(PROJECT_SCROLL) else { return (0, 0) };
                let p = Point { x: item.rect.x + 8, y: item.rect.y + 8 };
                let out = self.state.tree.wheel(&self.laid, p, 0, dy);
                self.apply(out, cx)
            }
            ScriptAction::Hover(x, y) => { let p = self.point(f64::from(x), f64::from(y)); self.tip_moved(p, cx); let out = self.state.tree.pointer_move(&self.laid, p); self.set_cursor(out.cursor, cx); self.apply(out, cx) }
            ScriptAction::Toast(text) => { self.toast(text, cx); (0, 0) }
            ScriptAction::ToastOk(text) => { self.config_problem(text, cx); (0, 0) }
            ScriptAction::ToastButton => { if self.toast_button(cx) { self.rebuild(cx); } (0, 0) }
            ScriptAction::DialogKey(keysym) => {
                for ev in dialog_key_events(keysym) { self.event(ev, cx); }
                (0, 0)
            }
            ScriptAction::DialogType(text) => {
                if self.dialog.is_some() { for ev in text.chars().flat_map(key_events) { self.event(ev, cx); } }
                (0, 0)
            }
            ScriptAction::Menu(kind, n) => self.script_menu(kind, n, cx),
            ScriptAction::MenuItem(k) => self.script_menu_item(k, cx),
            ScriptAction::MenuClose => self.script_menu_close(cx),
            ScriptAction::TermMenu(x, y) => self.script_term_menu(x, y, cx),
            ScriptAction::ReaderMenu(x, y) => self.script_reader_menu(x, y, cx),
            ScriptAction::Leave => { self.event(InputEvent::PointerLeave, cx); (0, 0) }
            ScriptAction::TermText(text) => { self.with_pane(cx, |pane, cx| pane.script_output(text.as_bytes(), cx)); (0, 0) }
            ScriptAction::ReaderSearch(text) => { let m = TextMeasure::new(cx, &self.measures); let done = self.reader.search(&text, &m, self.state.scale120); if done { self.rebuild(cx) } else { (0, 0) } }
            ScriptAction::ReaderStep(dir) => { let m = TextMeasure::new(cx, &self.measures); let done = self.reader.step(dir, &m, self.state.scale120); if done { self.rebuild(cx) } else { (0, 0) } }
            ScriptAction::ReaderTools => if self.reader.tools() { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ReaderPrevious => self.script_reader(reader::previous_key(), cx),
            ScriptAction::ReaderRefresh => self.script_reader(reader::refresh_key(), cx),
            ScriptAction::ReaderActions => self.script_reader(reader::actions_key(), cx),
            ScriptAction::ReaderZoom(dir) => if self.reader.zoom(dir) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ReaderSelect(a, b) => if self.reader_select(a, b, cx) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ReaderCopy => { self.reader_copy_script(cx); (0, 0) }
            ScriptAction::ReaderScroll(dy) => {
                let Some(item) = self.laid.get(READER_SCROLL) else { return (0, 0) };
                let p = Point { x: item.rect.x + 8, y: item.rect.y + 8 };
                let out = self.state.tree.wheel(&self.laid, p, 0, dy);
                self.apply(out, cx)
            }
            ScriptAction::Compose(text) => if self.reader.compose_type(&text) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ComposeSend => if self.reader_send(cx) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ComposeAttach(path) => if self.reader_attach(path, cx) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ComposeDrop(path) => self.script_compose_drop(path, cx),
            ScriptAction::ComposePointer(step, dx, dy) => self.script_compose_pointer(step, (dx, dy), cx),
            ScriptAction::OverviewPin => { let id = self.state.selected_project; self.toggle_pinned(id, cx); (0, 0) }
            ScriptAction::OverviewArchive => { let id = self.state.selected_project; self.toggle_archived(id, cx); (0, 0) }
            ScriptAction::OverviewTitle(text) => self.script_title(&text, cx),
            ScriptAction::OverviewSummary(text) => self.script_summary(&text, cx),
            ScriptAction::OverviewCopyPath => { self.copy_project_path(cx); (0, 0) }
            ScriptAction::OverviewRegenerate => { self.regenerate_selected(cx); (0, 0) }
            ScriptAction::OverviewReference => { self.copy_project_reference(cx); (0, 0) }
            ScriptAction::OverviewSend => { if self.send_project_reference(cx) { self.rebuild(cx) } else { (0, 0) } }
            ScriptAction::UsageOpen => if self.open_usage(cx.now()) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::UsageClose => if self.close_chrome() { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::UsageRefresh => if self.usage.refresh() { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::SettingsOpen => { self.open_settings(cx); (0, 0) }
            ScriptAction::SettingsEmpty => { self.empty_trash_now(cx); (0, 0) }
            ScriptAction::SettingsCount(entries, bytes) => { self.script_trash_count(entries, bytes, cx); (0, 0) }
            ScriptAction::AccountMenu => if self.open_account_menu() { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::Search(text) => self.script_search(&text, cx),
            ScriptAction::SearchPick(n) => self.script_search_pick(n, cx),
            ScriptAction::DelegatesToggle => { self.state.delegates_open = !self.state.delegates_open; self.rebuild(cx) }
            ScriptAction::SearchDelegates => self.script_search_delegates(cx),
            ScriptAction::DragPinned(from, to) => self.script_drag(reorder::List::Pinned, from, to, cx),
            ScriptAction::DragOpen(from, to) => self.script_drag(reorder::List::Open, from, to, cx),
            ScriptAction::SessionsToggle => { self.state.sessions_open = !self.state.sessions_open; self.rebuild(cx) }
            ScriptAction::Wait(_) => (0, 0),
            ScriptAction::Touch(phase, at) => { self.script_touch(phase, at, cx); (0, 0) }
            ScriptAction::Pointer(step, x, y) => {
                let ev = match step {
                    PointerStep::Move => InputEvent::PointerMove { x, y },
                    PointerStep::Press | PointerStep::Release => InputEvent::PointerButton { x, y, button: 0x110, pressed: step == PointerStep::Press },
                };
                self.event(ev, cx);
                (0, 0)
            }
            ScriptAction::Type(text) => {
                if self.focus_term { for ev in text.chars().flat_map(key_events) { self.with_pane(cx, |pane, cx| pane.event(ev, cx)); } }
                (0, 0)
            }
        }
    }
}
/// The key as the window's combinations read it: a key whose letter on the active layout is not ASCII is read by the
/// ASCII letter of the same key on the first layout (`base`), so Ctrl+Shift+F is the same key on a Cyrillic layout.
fn latin_for_window(ev: InputEvent) -> InputEvent {
    match ev {
        InputEvent::Key { raw, keysym, unshifted, base, keypad, text, mods, pressed, repeat } => {
            let ascii = |sym: u32| (0x20..0x7f).contains(&sym);
            let latin = if !ascii(unshifted) && ascii(base) { base } else { unshifted };
            InputEvent::Key { raw, keysym, unshifted: latin, base, keypad, text, mods, pressed, repeat }
        }
        other => other,
    }
}
impl Ui {
    fn event_inner(&mut self, ev: InputEvent, cx: &mut Cx) {
        // The window's own key combinations and the editing keys of its fields are read by the Latin letter of the key
        // on any layout (the old hub's `latin_key`): the window reads `unshifted` from `ev`, the terminal gets the
        // event as the compositor gave it (`for_pane`) — its encoder needs the real letter of the active layout.
        let for_pane = ev.clone();
        let ev = latin_for_window(ev);
        // The tooltip sees every input first and takes none (see `tooltip.rs`).
        self.tip_event(&ev, cx);
        // Any other input ends the glide of the finger on the lists.
        if matches!(ev, InputEvent::PointerButton { .. } | InputEvent::Wheel { .. } | InputEvent::Key { .. }) { self.touch.stop_glide(); }
        // An open menu takes the keyboard whole (Esc closes it) and the pointer: nothing goes through it to the terminal
        // or to the window's own key combinations. A right button outside it closes it and goes on to open the next one.
        // An open dialog takes the keyboard and the input method whole, and the pointer too (see `dialog.rs`).
        if self.dialog_event(&ev, cx) { return; }
        if self.chrome_event(&ev, cx) { return; }
        if self.icon_event(&ev, cx) { return; }
        if self.move_event(&ev, cx) { return; }
        if self.quick_event(&ev, cx) { return; }
        if self.menu.is_some() {
            match &ev {
                InputEvent::Key { keysym, pressed, .. } => {
                    if *pressed && *keysym == 0xff1b { self.close_menu(); self.rebuild(cx); }
                    else if *pressed && menu::scroll_by_key(&mut self.state.tree, &self.laid, *keysym, self.state.scale120) { self.rebuild(cx); }
                    return;
                }
                InputEvent::Pasted { .. } | InputEvent::Preedit { .. } | InputEvent::Commit(_) => return,
                InputEvent::PointerButton { x, y, button: 0x111, pressed: true } if rustam_tree::hit(&self.laid, self.point(*x, *y)).is_empty() => { self.close_menu(); self.rebuild(cx); }
                _ => {}
            }
        }
        // Window focus and modifiers always reach the node; the keyboard only when the focus is in the terminal;
        // the pointer and the wheel inside its rectangle (and a held button wherever it moves).
        // The window's own key combinations come before the terminal, whoever has the keyboard; so do their releases.
        if let InputEvent::Key { raw, keysym, unshifted, mods, pressed, repeat, .. } = &ev {
            if *pressed {
                if let Some(chord) = chord(*keysym, *unshifted, *mods) {
                    if !self.swallowed.contains(raw) { self.swallowed.push(*raw); }
                    if !*repeat || matches!(chord, Chord::Step(_)) { self.run_chord(chord, cx); }
                    return;
                }
            } else if let Some(at) = self.swallowed.iter().position(|r| r == raw) { self.swallowed.remove(at); return; }
        }
        if self.overview_event(&ev, cx) { return; }
        if self.search_event(&ev, cx) { return; }
        if self.reader_key(&ev, cx) { return; }
        if self.bar_enter(&ev, cx) { return; }
        let menu =self.menu.is_some() || self.dialog.is_some() || self.chrome_open() || self.icon_picker.is_open() || self.move_picker.is_open() || self.quick.is_open();
        let to_pane = match &ev {
            // Window focus never comes here: `event` turns it into the node's focus through `sync_pane_focus`.
            InputEvent::KeyboardFocus(_) => false,
            InputEvent::Modifiers(_) => true,
            InputEvent::Key { .. } | InputEvent::Pasted { .. } | InputEvent::Preedit { .. } | InputEvent::Commit(_) => self.focus_term,
            InputEvent::Dropped { x, y, .. } => !menu && self.in_term(*x, *y),
            InputEvent::PointerEnter { x, y } | InputEvent::PointerMove { x, y } => !menu && (self.grab || (!self.tree_grab && self.in_term(*x, *y))),
            InputEvent::PointerButton { pressed, .. } if menu => { self.tree_grab = *pressed; false }
            InputEvent::PointerButton { x, y, pressed, .. } => {
                let inside = self.in_term(*x, *y);
                if *pressed { self.focus_term = inside; self.grab = inside; self.tree_grab = !inside; inside }
                else { let held = std::mem::take(&mut self.grab); let tree = std::mem::take(&mut self.tree_grab); held || (inside && !tree) }
            }
            InputEvent::Wheel { x, y, .. } => !menu && self.in_term(*x, *y),
            InputEvent::PointerLeave => std::mem::take(&mut self.over_term),
            // A finger belongs to the terminal from its touch-down inside the terminal until it lifts, wherever it moves.
            InputEvent::Touch { id, phase, x, y, .. } => match phase {
                crate::wl::input::TouchPhase::Down => {
                    let inside = !menu && self.in_term(*x, *y);
                    if inside { if !self.touch_term.contains(id) { self.touch_term.push(*id); } self.focus_term = true; }
                    inside
                }
                crate::wl::input::TouchPhase::Move => self.touch_term.contains(id),
                crate::wl::input::TouchPhase::Up | crate::wl::input::TouchPhase::Cancel => {
                    let owned = self.touch_term.contains(id);
                    self.touch_term.retain(|t| t != id);
                    owned
                }
            },
        };
        if to_pane && self.pane.is_some() {
            let pointer = matches!(ev, InputEvent::PointerEnter { .. } | InputEvent::PointerMove { .. });
            let entering = pointer && !std::mem::replace(&mut self.over_term, true);
            // over the terminal the text bar, as over VTE's view in the old hub
            if pointer { self.set_cursor(Cursor::Text, cx); }
            self.with_pane(cx, |pane, cx| pane.event(for_pane, cx));
            if entering { let out = self.state.tree.pointer_leave(&self.laid); self.apply(out, cx); }
            // Leaving the window also clears the tree's hover.
            if !matches!(ev, InputEvent::PointerLeave) { return; }
        }
        // The pointer went from the terminal to the window's own nodes (or under a menu or a dialog): the node is told it
        // left, as when the pointer leaves the window, so what it shows under the pointer (the slider's highlight) goes.
        if matches!(ev, InputEvent::PointerEnter { .. } | InputEvent::PointerMove { .. }) && std::mem::take(&mut self.over_term) {
            self.with_pane(cx, |pane, cx| pane.event(InputEvent::PointerLeave, cx));
        }
        // The events whose outcome the tree computes at the pointer's place, and so names its shape.
        let pointer = matches!(ev, InputEvent::PointerEnter { .. } | InputEvent::PointerMove { .. } | InputEvent::PointerLeave | InputEvent::Wheel { .. } | InputEvent::PointerButton { button: 0x110 | 0x111, .. });
        let out = match ev {
            InputEvent::PointerEnter { x, y } | InputEvent::PointerMove { x, y } => self.state.tree.pointer_move(&self.laid, self.point(x, y)),
            // The pointer left the window (the gestures held were let go in `event`): the tree forgets its hover and capture.
            InputEvent::PointerLeave => self.state.tree.pointer_leave(&self.laid),
            InputEvent::PointerButton { x, y, button, pressed } if button == 0x110 || button == 0x111 => self.state.tree.button(&self.laid, pressed, self.point(x, y), if button == 0x110 { Button::Primary } else { Button::Secondary }, cx.now().saturating_duration_since(self.started)),
            InputEvent::Wheel { x, y, horizontal_steps, vertical_steps, horizontal_pixels, vertical_pixels } => {
                let dx = if horizontal_pixels != 0.0 { horizontal_pixels as i32 } else { (horizontal_steps * 40.0) as i32 };
                let dy = if vertical_pixels != 0.0 { vertical_pixels as i32 } else { (vertical_steps * 40.0) as i32 };
                self.state.tree.wheel(&self.laid, self.point(x, y), dx, dy)
            }
            // A finger of the terminal is the node's; any other is the window's own (`touch.rs`).
            InputEvent::Touch { .. } if to_pane => Outcome::default(),
            InputEvent::Touch { id, phase, x, y, time_ms } => { self.finger_event(touch::Sample { id, phase, x, y, time_ms }, cx.now(), cx); return; }
            InputEvent::Key { keysym, pressed: true, .. } => {
                // Escape folds the open list first, then clears a query that is there. It never quits (the old hub's Esc
                // does not close it either; Ctrl+Q does).
                if keysym == 0xff1b && (self.bar_fold() || self.search_clear()) { self.rebuild(cx); }
                self.state.tree.key(&self.laid, match keysym { 0xff09 => KeyInput::Tab, 0xfe20 => KeyInput::BackTab, 0xff1b => KeyInput::Escape, _ => KeyInput::Other(keysym) })
            }
            _ => Outcome::default(),
        };
        if pointer { self.set_cursor(out.cursor, cx); }
        self.apply(out, cx);
    }
    /// The terminal has the keyboard only when the window has it AND the focus inside the window is in the terminal.
    /// `Ui` owns the focus inside the window, so it tells the node the product of the two, and only when it changes:
    /// the program then gets its focus-lost report and the input method is released when the owner clicks a list.
    fn sync_pane_focus(&mut self, cx: &mut Cx) {
        let focused = self.win_focus && self.focus_term && self.pane.is_some() && self.dialog.is_none();
        if focused == self.pane_focus_told { return; }
        self.pane_focus_told = focused;
        self.with_pane(cx, |pane, cx| pane.event(InputEvent::KeyboardFocus(focused), cx));
    }
}
impl Content for Ui {
    fn accepts_drop(&self, x: f64, y: f64) -> bool { self.in_term(x, y) || self.over_composer(x, y) }
    fn resize(&mut self, logical: Size, scale120: u32, cx: &mut Cx) {
        self.state.viewport = SizePx { w: crate::app::device_size(logical, scale120).w as i32, h: crate::app::device_size(logical, scale120).h as i32 };
        self.state.scale120 = scale120;
        self.rebuild(cx);
    }
    fn event(&mut self, ev: InputEvent, cx: &mut Cx) {
        // The pointer left the window or the window lost the keyboard: a button held over the window is no longer its own (a
        // compositor that breaks the grab, as the overview, Alt+Tab or the lock screen, sends the leave without the release).
        // Every gesture the window holds is let go here, in one place, before anything takes the event: the drag on the
        // reader's text with its scroll past the edge, the press in its search field, the row in the hand; and, on the leave,
        // which side a held button belongs to (the tree forgets its capture, the terminal node is told the leave below).
        if matches!(ev, InputEvent::PointerLeave | InputEvent::KeyboardFocus(false)) && (self.reader_let_go(cx) | self.reorder_cancel()) { self.rebuild(cx); }
        if matches!(ev, InputEvent::PointerLeave) { self.grab = false; self.tree_grab = false; }
        if let InputEvent::KeyboardFocus(focused) = ev {
            self.win_focus = focused;
            if !focused && (self.close_menu() | self.close_chrome() | self.icon_close(cx) | self.move_close(cx) | self.quick_close(cx) | self.end_edit(true, cx) | self.search_blur(cx)) { self.rebuild(cx); }
        } else { self.event_inner(ev, cx); }
        self.overview_leave(cx);
        self.sync_pane_focus(cx);
        self.ask_save_time(cx);
    }
    fn initial_size(&self) -> Option<Size> { self.saved_window_size().map(|(w, h)| Size { w, h }) }
    fn floating_size(&mut self, logical: Size, cx: &mut Cx) {
        self.window_size(logical.w, logical.h);
        self.ask_save_time(cx);
    }
    /// The window is leaving (`wl::window::leave`, whichever door was taken). In order:
    /// 1. what is not written yet is written now (`flush_state`), not at its 500 ms time;
    /// 2. the sessions are let go, never ended: the terminal view (`pane`) and the observer connections with the unit
    ///    watcher, the file watch and the load channel (`data`) are closed and no message is sent — each session lives
    ///    on in its own process and the next window finds it;
    /// 3. the tray item leaves the bus (`tray`).
    fn close(&mut self) {
        self.flush_state();
        self.pane = None;
        self.data = None;
        self.tray = None;
    }
    fn attach(&mut self, handle: &LoopHandle<'static, Win>, cx: &mut Cx) {
        self.handle = Some(handle.clone());
        self.reader.attach(handle);
        self.overview.summaries.attach(handle);
        self.account.attach(handle); self.usage.attach(handle); self.trash.attach(handle);
        self.picker.attach(handle);
        self.deleting.stops.attach(handle);
        self.registry.attach(handle);
        if self.data.is_some() {
            if let Some(why) = self.account.ask() { self.toast_error(format!("Could not read the account: {why}"), cx); }
            self.usage.startup(cx.now());
        }
        if let Some(data) = &mut self.data { data.attach(handle); }
        self.start_tray(handle);
        self.link.trusts.attach(handle);
        // The sessions' bus opens off the loop: what the window is attached to comes as `SessionEvent::UnitsReady`
        // (`launch.rs`). Without them (the sample, a channel that could not join the loop) nothing is judged dead.
        if self.data.as_ref().and_then(Data::sessions).is_none() { self.sessions_up(None); }
    }
    fn wake(&mut self, cx: &mut Cx) {
        let model = self.data.as_mut().and_then(Data::pump);
        let events = self.data.as_mut().map(Data::take_events).unwrap_or_default();
        if let Some(config) = self.data.as_mut().and_then(Data::take_config) { self.settings = settings::Settings::from_config(&config); }
        if let Some(problem) = self.data.as_mut().and_then(Data::take_config_problem) { self.config_problem(problem, cx); }
        self.take_inbox();
        self.reader_wake(cx);
        if self.account.take() | self.usage.take(cx.now()) { self.rebuild(cx); }
        self.take_trash(cx);
        self.take_picks(cx);
        self.take_summaries(cx);
        self.take_stops(cx);
        self.take_trusts(cx);
        self.session_news(model, events, cx);
        self.take_registry(cx);
        self.run_commands(cx);
        self.overview_leave(cx);
        self.sync_pane_focus(cx);
        self.with_pane(cx, |pane, cx| pane.wake(cx));
        self.ask_save_time(cx);
    }
    fn take_activation(&mut self) -> Option<String> { self.activation.take() }
    fn exported(&mut self, handle: &str) { self.picker.exported(handle); }
    fn tick(&mut self, now: Instant, cx: &mut Cx) {
        self.players.tick(now, cx);
        self.touch_tick(now, cx);
        self.with_pane(cx, |pane, cx| pane.tick(now, cx));
    }
    /// The loop's one exact-time slot may be the script's, the node's or the toasts': whoever's time has come is served,
    /// and the later time of the other is asked for again.
    fn timer(&mut self, now: Instant, cx: &mut Cx) {
        if let Some(action) = self.schedule.take_due(now) {
            let (count, area) = self.run_step(action.clone(), cx);
            eprintln!("script {:?}: marks={} area={}", action, count, area);
            self.sync_pane_focus(cx);
        }
        if self.pane_due.is_some_and(|due| due <= now) {
            self.pane_due = None;
            self.with_pane(cx, |pane, cx| pane.timer(now, cx));
        }
        if self.toasts.expire(now) { self.rebuild(cx); }
        self.touch_timer(now, cx);
        if self.tip.expire(now, &self.laid) { self.rebuild(cx); }
        if self.usage.ring_timer(now) { self.rebuild(cx); }
        self.reader_edge(now, cx);
        if self.save_timer(now) { self.rebuild(cx); }
        self.overview_leave(cx);
        self.sync_pane_focus(cx);
        self.ask_save_time(cx);
    }
    fn dues(&self) -> crate::app::Dues { crate::app::Dues::Full(self.due()) }
    fn draw(&mut self, canvas: &mut Canvas<'_>, damage: &[Rect]) {
        let rects: Vec<RectPx> = damage.iter().copied().map(tree_rect).collect();
        let pane = self.pane.as_mut().map(|open| (open.tree_id, &mut open.pane));
        let mut painter = CanvasPainter::new(canvas, &mut self.players, pane, Some(&mut self.usage.picture)).with_icons(&mut self.icons).with_thumbs(self.reader.thumbs());
        paint(&self.laid, &self.root, &rects, &mut painter);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::view::view;
    use rustam_tree::{Color, ImageSpec, Measure, Painter, Stroke, TermSpec, TextSpec};
    struct MockMeasure;
    impl Measure for MockMeasure {
        fn text(&self, spec: &TextSpec, width: Option<i32>, scale: u32) -> SizePx {
            let w = spec.spans.iter().map(|s| s.text.chars().count() as i32 * 7 * scale as i32 / 120).sum();
            SizePx { w: width.map_or(w, |limit| w.min(limit)), h: (16 * scale / 120) as i32 }
        }
        fn image(&self, _: &ImageSpec, scale: u32) -> SizePx { SizePx { w: (32 * scale / 120) as i32, h: (32 * scale / 120) as i32 } }
    }
    #[derive(Default)]
    struct CountPainter { fills: usize, texts: usize, anims: usize }
    impl Painter for CountPainter {
        fn push_clip(&mut self, _: RectPx, _: Option<f32>) {}
        fn pop_clip(&mut self) {}
        fn fill(&mut self, _: RectPx, _: Color, _: f32, _: f32) { self.fills += 1; }
        fn stroke(&mut self, _: RectPx, _: &Stroke, _: f32, _: f32) {}
        fn text(&mut self, _: RectPx, _: &TextSpec, _: f32) { self.texts += 1; }
        fn image(&mut self, _: RectPx, _: &ImageSpec, _: f32) {}
        fn anim(&mut self, _: RectPx, _: &rustam_tree::AnimSpec, _: Key, _: f32) { self.anims += 1; }
        fn term(&mut self, _: RectPx, _: &TermSpec, _: RectPx) {}
    }
    fn lay(model: &Model, state: &ViewState) -> (Node, Laid) {
        let root = view(model, state);
        let laid = layout_with_state(&root, state.viewport, state.scale120, &MockMeasure, &state.tree);
        (root, laid)
    }
    fn intersects(a: RectPx, b: RectPx) -> bool { a.intersect(b).w > 0 && a.intersect(b).h > 0 }
    #[test]
    fn three_panels_visible_rows_and_painter() {
        let model = Model::sample();
        for scale in [120, 168] {
            let state = ViewState { viewport: SizePx { w: (1405 * scale / 120) as i32, h: (942 * scale / 120) as i32 }, scale120: scale, ..ViewState::default() };
            let (root, laid) = lay(&model, &state);
            let p = laid.get(Key::from_text("projects-panel")).unwrap().rect;
            let s = laid.get(Key::from_text("sessions-panel")).unwrap().rect;
            let w = laid.get(Key::from_text("work-panel")).unwrap().rect;
            assert_eq!(p.x, 0); assert_eq!(p.y, 0); assert_eq!(p.h, state.viewport.h);
            assert_eq!(w.right(), state.viewport.w); assert_eq!(s.h, state.viewport.h);
            assert_eq!(p.right() + laid.get(Key::from_text("project-divider")).unwrap().rect.w, s.x);
            assert_eq!(s.right() + laid.get(Key::from_text("session-divider")).unwrap().rect.w, w.x);
            assert!(laid.get(project_key(0)).is_some());
            assert!(laid.get(session_key(0)).is_some());
            assert_eq!(anim_rects(&laid).len(), 3);
            assert!(anim_rects(&laid).iter().all(|(_, asset, _, fps)| *asset == 1 && *fps == widgets::FILM_FPS));
            let mut painter = CountPainter::default();
            paint(&laid, &root, &[RectPx { x: 0, y: 0, w: state.viewport.w, h: state.viewport.h }], &mut painter);
            assert!(painter.fills > 0 && painter.texts > 0 && painter.anims == 3);
        }
    }
    #[test]
    fn selection_hover_scroll_and_noop_damage() {
        let model = Model::sample(); let mut state = ViewState::default();
        let (_, old) = lay(&model, &state);
        state.selected_project = 1;
        let (_, selected) = lay(&model, &state);
        let dirty = diff(&old, &selected);
        let old_row = old.get(project_key(0)).unwrap().rect;
        let new_row = old.get(project_key(1)).unwrap().rect;
        assert!(dirty.iter().any(|d| intersects(*d, old_row)));
        assert!(dirty.iter().any(|d| intersects(*d, new_row)));
        assert!(dirty.iter().all(|d| d.w < state.viewport.w));
        let p = Point { x: new_row.x + 3, y: new_row.y + 3 };
        state.selected_project = 0;
        let outcome = state.tree.pointer_move(&old, p);
        assert!(outcome.changed);
        let (_, hovered) = lay(&model, &state);
        let hover_dirty = diff(&old, &hovered);
        assert!(hover_dirty.iter().all(|d| d.h <= new_row.h * 2));
        let scroll = old.get(PROJECT_SCROLL).unwrap().rect;
        let outcome = state.tree.wheel(&old, Point { x: scroll.x + 8, y: scroll.y + 8 }, 0, 180);
        assert!(outcome.changed);
        let (_, scrolled) = lay(&model, &state);
        assert!(diff(&old, &scrolled).iter().all(|d| d.x < scroll.right() && d.right() <= scroll.right()));
        let stats = Arc::new(UiStats::default());
        let mut ui = Ui::new(model, stats.clone(), Arc::default(), Vec::new());
        let mut cx = Cx::default(); ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let before = stats.counts(); cx.take_marks(Rect::new(0, 0, 1405, 942));
        ui.event(InputEvent::KeyboardFocus(true), &mut cx);
        assert_eq!(stats.counts(), before);
        assert!(cx.take_marks(Rect::new(0, 0, 1405, 942)).is_empty());
    }
    fn inside(inner: RectPx, outer: RectPx) -> bool { inner.x >= outer.x && inner.y >= outer.y && inner.right() <= outer.right() && inner.bottom() <= outer.bottom() }
    #[test]
    fn visible_part_of_project_list_has_no_gaps() {
        let model = Model::sample();
        for scale in [120, 168] {
            let state = ViewState { viewport: SizePx { w: (1405 * scale / 120) as i32, h: (942 * scale / 120) as i32 }, scale120: scale, ..ViewState::default() };
            let (_, laid) = lay(&model, &state);
            let list = laid.get(PROJECT_SCROLL).unwrap().rect;
            let mut keys: Vec<Key> = model.projects.iter().map(|p| project_key(p.id)).collect();
            keys.extend((0..3).map(|i| Key::from_text("section").child_number(i)));
            let mut rects: Vec<RectPx> = keys.iter().filter_map(|k| laid.get(*k)).map(|i| i.rect).collect();
            rects.sort_by_key(|r| r.y);
            assert_eq!(rects[0].y, list.y, "scale {scale}");
            for pair in rects.windows(2) { assert!((0..=1).contains(&(pair[1].y - pair[0].bottom())), "gap at scale {scale}: {pair:?}"); }
            assert!(rects.last().unwrap().bottom() >= list.bottom(), "list not filled at scale {scale}");
            assert!(rects.len() < model.projects.len() + 3, "only the visible part is built");
        }
    }
    #[test]
    fn selecting_a_project_marks_sessions_work_and_two_rows_only() {
        let model = Model::sample(); let mut state = ViewState::default();
        let (_, old) = lay(&model, &state);
        state.selected_project = 1;
        let (_, new) = lay(&model, &state);
        let dirty = diff(&old, &new);
        let sessions = old.get(Key::from_text("sessions-panel")).unwrap().rect;
        let (a, b) = (old.get(project_key(0)).unwrap().rect, old.get(project_key(1)).unwrap().rect);
        let rows = RectPx { x: a.x, y: a.y.min(b.y), w: a.w, h: a.bottom().max(b.bottom()) - a.y.min(b.y) };
        assert!(!dirty.is_empty());
        for d in &dirty { assert!(d.x >= sessions.x || inside(*d, rows), "stray mark {d:?}"); }
        let area: i64 = dirty.iter().map(|d| i64::from(d.w) * i64::from(d.h)).sum();
        assert!(area < i64::from(state.viewport.w) * i64::from(state.viewport.h) * 3 / 4, "marked {area}");
    }
    fn fresh() -> (Ui, Arc<UiStats>, Cx) {
        let stats = Arc::new(UiStats::default());
        let mut ui = Ui::new(Model::sample(), stats.clone(), Arc::default(), Vec::new());
        let mut cx = Cx::default(); ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_marks(Rect::new(0, 0, 1405, 942));
        (ui, stats, cx)
    }
    /// The shape the window is told on each pointer event: the text bar over a field, GTK's col-resize over a divider,
    /// the arrow over the empty page; a key says nothing (the shape under a resting pointer stays).
    #[test]
    fn a_pointer_event_names_the_shape_under_the_pointer_and_a_key_names_none() {
        let (mut ui, _, mut cx) = fresh();
        let over = |ui: &mut Ui, key: Key, cx: &mut Cx| {
            let r = ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} laid")).rect;
            ui.event(InputEvent::PointerMove { x: f64::from(r.x + r.w / 2), y: f64::from(r.y + r.h / 2) }, cx);
            cx.take_cursor()
        };
        assert_eq!(over(&mut ui, search::field_key(), &mut cx), Some(Cursor::Text));
        assert_eq!(over(&mut ui, overview::summary_key(), &mut cx), Some(Cursor::Text));
        assert_eq!(over(&mut ui, Key::from_text("project-divider"), &mut cx), Some(Cursor::ResizeHorizontal));
        ui.event(InputEvent::Key { raw: 38, keysym: 0x61, unshifted: 0x61, base: 0x61, keypad: false, text: Some("a".into()), mods: Default::default(), pressed: true, repeat: false }, &mut cx);
        assert_eq!(cx.take_cursor(), None, "a key says nothing about the pointer");
        let page = ui.laid.get(overview::summary_key()).unwrap().rect;
        ui.event(InputEvent::PointerMove { x: f64::from(page.x + page.w / 2), y: f64::from(page.bottom() + 300) }, &mut cx);
        assert_eq!(cx.take_cursor(), Some(Cursor::Arrow), "the empty page: the arrow");
        ui.event(InputEvent::PointerLeave, &mut cx);
        assert_eq!(cx.take_cursor(), Some(Cursor::Arrow));
    }
    #[test]
    fn event_flow_hover_click_wheel() {
        let full = Rect::new(0, 0, 1405, 942);
        let (mut ui, stats, mut cx) = fresh();
        let row = ui.laid.get(project_key(1)).unwrap().rect;
        let (x, y) = (f64::from(row.x + 20), f64::from(row.y + 10));
        let before = stats.counts().0;
        ui.event(InputEvent::PointerMove { x, y }, &mut cx);
        let marks = cx.take_marks(full);
        assert_eq!(stats.counts().0, before + 1);
        assert!(!marks.is_empty() && marks.len() <= 2 && marks.iter().all(|m| m.height() <= row.h * 2), "{marks:?}");
        ui.event(InputEvent::PointerMove { x, y: y + 1.0 }, &mut cx);
        assert_eq!(stats.counts().0, before + 1, "same row: no rebuild");
        assert!(cx.take_marks(full).is_empty());
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, &mut cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, &mut cx);
        assert_eq!(ui.state.selected_project, 1);
        let marks = cx.take_marks(full);
        let sessions = ui.laid.get(Key::from_text("sessions-panel")).unwrap().rect;
        assert!(marks.iter().any(|m| m.x0 >= sessions.x), "sessions column rebuilt");
        assert!(marks.iter().map(|m| m.area()).sum::<u64>() < full.area() * 3 / 4);
        let list = ui.laid.get(PROJECT_SCROLL).unwrap().rect;
        ui.event(InputEvent::Wheel { x: f64::from(list.x + 8), y: f64::from(list.y + 8), horizontal_steps: 0.0, vertical_steps: 1.0, horizontal_pixels: 0.0, vertical_pixels: 0.0 }, &mut cx);
        let marks = cx.take_marks(full);
        assert!(!marks.is_empty() && marks.iter().all(|m| m.x1 <= list.right()), "{marks:?}");
        assert!(ui.state.tree.scroll.get(&PROJECT_SCROLL).is_some_and(|o| o.y > 0));
    }
    /// The window reads the time only from the pass (`Cx::now`): two rebuilds at one "now" mark the same, however much
    /// wall time goes between them (the status dots of the three working sessions turn a frame every 66 ms); moved by
    /// one frame, the same rebuild marks the three dots.
    #[test]
    fn two_rebuilds_at_one_now_mark_the_same_and_only_the_pass_time_turns_the_dots() {
        let (mut ui, _, mut cx) = fresh();
        let full = Rect::new(0, 0, 1405, 942);
        ui.rebuild(&mut cx);
        let first = cx.take_marks(full);
        std::thread::sleep(Duration::from_millis(80));
        ui.rebuild(&mut cx);
        let second = cx.take_marks(full);
        assert_eq!(first, second, "the wall clock moved, the pass's time did not: nothing new is marked");
        // The dot's next key is tick 2 (133 ms): tick 1 differs from tick 0 by less than a step of the film.
        cx.set_now(cx.now() + Duration::from_millis(70));
        ui.rebuild(&mut cx);
        assert_eq!(cx.take_marks(full), first, "tick 1 is not a key of the dot: nothing new is marked");
        cx.set_now(cx.now() + Duration::from_millis(70));
        ui.rebuild(&mut cx);
        let dots = cx.take_marks(full);
        assert_eq!(dots.len(), 3, "at the next key the three status dots turn: {dots:?}");
        assert!(dots.iter().all(|d| d.area() <= 20 * 20), "only the dots: {dots:?}");
    }
    #[test]
    fn three_working_sessions_make_three_players_with_one_asset() {
        let (ui, _, _) = fresh();
        let rects = anim_rects(&ui.laid);
        assert_eq!(rects.len(), 3);
        assert!(rects.iter().all(|(_, asset, _, fps)| *asset == 1 && *fps == widgets::FILM_FPS && widgets::FILM_FPS == 15));
    }
    #[test]
    fn schedule_times_are_independent_of_the_exit_time() {
        let ms = Duration::from_millis;
        let mut s = Schedule::new(parse_script("wait 1000;hover 1,1;wait 500;select-project 1;wait 800;select-project 0").unwrap());
        let t0 = Instant::now();
        assert_eq!(s.start(t0), Some(t0));
        assert!(matches!(s.take_due(t0), Some(ScriptAction::Wait(1000))));
        assert_eq!(s.due(), Some(t0 + ms(1000)));
        assert!(s.take_due(t0 + ms(999)).is_none(), "not before its time");
        assert!(matches!(s.take_due(t0 + ms(1000)), Some(ScriptAction::Hover(1, 1))));
        assert!(matches!(s.take_due(t0 + ms(1000)), Some(ScriptAction::Wait(500))));
        assert_eq!(s.due(), Some(t0 + ms(1500)));
        assert!(s.take_due(t0 + ms(1499)).is_none());
        assert!(matches!(s.take_due(t0 + ms(1600)), Some(ScriptAction::SelectProject(1))));
        assert!(matches!(s.take_due(t0 + ms(1600)), Some(ScriptAction::Wait(800))));
        assert!(matches!(s.take_due(t0 + ms(2400)), Some(ScriptAction::SelectProject(0))));
        assert_eq!((s.done(), s.due()), (6, None), "the schedule ends by itself and asks for no more time");
        assert!(s.take_due(t0 + ms(60_000)).is_none());
        assert_eq!(Schedule::new(Vec::new()).start(t0), None);
    }
    #[test]
    fn script_timer_is_separate_from_the_frame_gated_tick() {
        let mut cx = Cx::default();
        let t0 = Instant::now();
        cx.request_timer_at(t0 + Duration::from_millis(500));
        assert!(cx.take_deadline().is_none(), "a script time does not borrow the animation tick");
        cx.request_tick_at(t0 + Duration::from_millis(100));
        assert_eq!(cx.take_timer(), Some(t0 + Duration::from_millis(500)));
        assert_eq!(cx.take_deadline(), Some(t0 + Duration::from_millis(100)));
        let stats = Arc::new(UiStats::default());
        let mut ui = Ui::new(Model::sample(), stats, Arc::default(), parse_script("wait 300;select-project 1").unwrap());
        let mut cx = Cx::default(); ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        cx.take_deadline();
        ui.initial(&mut cx);
        assert!(ui.due().is_some() && cx.take_deadline().is_none());
        ui.timer(Instant::now(), &mut cx);
        assert!(ui.due().is_some_and(|due| due > t0 + Duration::from_millis(250)), "next action told to the timer, after the wait");
        assert!(cx.take_deadline().is_none());
    }
    #[test]
    fn script_hover_marks_an_unselected_row_and_not_the_selected_one() {
        let stats = Arc::new(UiStats::default());
        let mut ui = Ui::new(Model::sample(), stats, Arc::default(), parse_script("hover 120,100;hover 120,150").unwrap());
        let mut cx = Cx::default(); ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        let full = Rect::new(0, 0, 1405, 942);
        cx.take_marks(full);
        let (first, second) = (ui.laid.get(project_key(0)).unwrap().rect, ui.laid.get(project_key(1)).unwrap().rect);
        assert!(first.y <= 100 && 100 < first.bottom() && second.y <= 150 && 150 < second.bottom(), "rows under the script points: {first:?} {second:?}");
        ui.initial(&mut cx);
        ui.timer(Instant::now(), &mut cx);
        assert!(cx.take_marks(full).is_empty(), "row 0 is selected: its fill is the same hovered or not, nothing to repaint");
        ui.timer(Instant::now(), &mut cx);
        let marks = cx.take_marks(full);
        assert!(!marks.is_empty() && marks.iter().all(|m| m.y0 >= first.y && m.y1 <= second.bottom()), "{marks:?}");
    }
    #[test]
    fn script_parses_and_runs_one_action_per_due_tick() {
        assert!(parse_script("select-project 1;wait 10;hover 5,6;scroll-projects 40;select-session 2").is_ok());
        assert!(parse_script("select-project x").is_err());
        assert!(parse_script("jump 3").is_err());
        let stats = Arc::new(UiStats::default());
        let script = parse_script("select-project 1;wait 0;select-session 99;hover 20,100").unwrap();
        let mut ui = Ui::new(Model::sample(), stats, Arc::default(), script);
        let mut cx = Cx::default(); ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.initial(&mut cx);
        for _ in 0..5 { ui.timer(Instant::now(), &mut cx); }
        assert_eq!(ui.state.selected_project, 1);
        assert_eq!(ui.schedule.done(), 4);
    }
    /// `open-session ID` on the sample (no data behind the window): the tab of the live session ID comes in the selected
    /// project and is selected, so the work area holds its terminal node; a second `open-session` of it selects the same row.
    /// A session id the session would refuse is refused by the parser.
    #[test]
    fn script_open_session_shows_the_terminal_of_a_live_session_on_the_sample() {
        assert!(parse_script("open-session sample-tab").is_err() && parse_script("open-session").is_err());
        let stats = Arc::new(UiStats::default());
        let mut ui = Ui::new(Model::sample(), stats, Arc::default(), Vec::new());
        let mut cx = Cx::default(); ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.initial(&mut cx);
        let rows = ui.model.sessions.len();
        let Some(ScriptAction::OpenSession(id)) = parse_script("open-session abc123def456").unwrap().pop() else { panic!("not open-session") };
        ui.run_script(ScriptAction::OpenSession(id), &mut cx);
        assert_eq!(view::selected_screen(&ui.model, &ui.state), Some("abc123def456"));
        assert_eq!(ui.pane.as_ref().map(|o| o.session.as_str()), Some("abc123def456"));
        assert!(ui.focus_term, "opened as by the owner: the terminal has the keyboard");
        ui.run_script(ScriptAction::SelectSession(0), &mut cx);
        ui.run_script(ScriptAction::OpenSession("abc123def456".into()), &mut cx);
        assert_eq!(ui.model.sessions.len(), rows + 1, "one row for the session");
        assert_eq!(view::selected_screen(&ui.model, &ui.state), Some("abc123def456"));
    }

    // ---- the columns: fold, rail, divider, F9, window keys ----
    /// The state file `window.json` in a folder of the test, removed with the returned guard.
    fn state_path(name: &str) -> super::test_dir::TestDir { super::test_dir::TestDir::new("t21", name).file("window.json") }
    /// The file as the next start reads it, once the window's save time has come (the window writes it then).
    fn saved(ui: &mut Ui, path: &std::path::Path) -> rustam_state::WindowState { ui.flush_state(); rustam_state::Store::open(path.to_path_buf()).0.state().clone() }
    fn with_state(name: &str) -> (Ui, Cx, super::test_dir::TestDir) {
        let (mut ui, _, mut cx) = fresh();
        let path = state_path(name);
        ui.open_state(path.clone());
        ui.rebuild(&mut cx);
        (ui, cx, path)
    }
    fn width_of(ui: &Ui, name: &str) -> i32 { ui.laid.get(Key::from_text(name)).unwrap().rect.w }
    fn click_at(ui: &mut Ui, cx: &mut Cx, x: f64, y: f64) {
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, cx);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, cx);
    }
    fn click_key(ui: &mut Ui, cx: &mut Cx, key: Key) {
        let r = ui.laid.get(key).unwrap().rect;
        click_at(ui, cx, f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
    }
    /// Press on the divider strip, move (twice: the first move starts the drag), and release unless `hold`.
    fn drag(ui: &mut Ui, cx: &mut Cx, divider: &str, dx: f64, hold: bool) {
        let r = ui.laid.get(Key::from_text(divider)).unwrap().rect;
        let (x, y) = (f64::from(r.x + 2), 400.0);
        ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, cx);
        ui.event(InputEvent::PointerMove { x: x + dx, y }, cx);
        ui.event(InputEvent::PointerMove { x: x + dx, y }, cx);
        if !hold { ui.event(InputEvent::PointerButton { x: x + dx, y, button: 0x110, pressed: false }, cx); }
    }
    fn key(raw: u32, keysym: u32, ctrl: bool, shift: bool, pressed: bool) -> InputEvent {
        InputEvent::Key { raw, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods: Modifiers { ctrl, shift, ..Modifiers::default() }, pressed, repeat: false }
    }
    fn tap(ui: &mut Ui, cx: &mut Cx, raw: u32, keysym: u32, ctrl: bool, shift: bool) {
        ui.event(key(raw, keysym, ctrl, shift, true), cx);
        ui.event(key(raw, keysym, ctrl, shift, false), cx);
    }
    #[test]
    fn divider_drag_changes_the_width_and_writes_the_file_only_on_release() {
        let (mut ui, mut cx, path) = with_state("drag");
        assert_eq!(ui.laid.get(Key::from_text("project-divider")).unwrap().rect.x, 234);
        drag(&mut ui, &mut cx, "project-divider", 60.0, true);
        assert_eq!(ui.state.project_width, 294.0);
        assert_eq!(width_of(&ui, "projects-panel"), 294);
        assert!(!path.exists(), "nothing is written while the pointer holds the divider");
        ui.event(InputEvent::PointerButton { x: 296.0, y: 400.0, button: 0x110, pressed: false }, &mut cx);
        assert_eq!(saved(&mut ui, &path).project_width, 294.0);
        assert!(ui.drag.is_none());
        // Below 57: the rail, the full width is kept; from the rail past 62: full again.
        drag(&mut ui, &mut cx, "project-divider", -250.0, false);
        assert!(ui.state.project_folded && ui.state.project_width == 294.0);
        assert_eq!(width_of(&ui, "projects-panel"), 52);
        let file = saved(&mut ui, &path);
        assert!(file.project_folded && file.project_width == 294.0);
        drag(&mut ui, &mut cx, "project-divider", 30.0, false);
        assert!(!ui.state.project_folded && ui.state.project_width == 82.0, "{:?}", ui.state.projects_column());
        drag(&mut ui, &mut cx, "project-divider", -22.0, false);
        assert_eq!(ui.state.project_width, 62.0, "the narrowest full column");
        drag(&mut ui, &mut cx, "project-divider", -3.0, false);
        assert_eq!(ui.state.project_width, 62.0);
    }
    #[test]
    fn a_column_never_eats_the_work_area_and_a_drag_marks_only_what_moves() {
        let (mut ui, mut cx, path) = with_state("max");
        drag(&mut ui, &mut cx, "session-divider", 5000.0, true);
        assert_eq!(ui.state.session_width, 961.0);
        assert!(width_of(&ui, "work-panel") >= 200);
        ui.event(InputEvent::PointerButton { x: 1000.0, y: 400.0, button: 0x110, pressed: false }, &mut cx);
        assert_eq!(saved(&mut ui, &path).session_width, 961.0);
        let (mut ui, mut cx, _state) = with_state("marks");
        let full = Rect::new(0, 0, 1405, 942);
        cx.take_marks(full);
        drag(&mut ui, &mut cx, "session-divider", 40.0, false);
        let marks = cx.take_marks(full);
        assert_eq!(ui.state.session_width, 213.0);
        assert!(!marks.is_empty() && marks.iter().all(|m| m.x0 >= 234), "the project column is not repainted: {marks:?}");
        // The script's drag is the same thing.
        let before = ui.state.session_width;
        ui.run_script(ScriptAction::DragDivider(Side::Sessions, 30.0), &mut cx);
        assert_eq!(ui.state.session_width, before + 30.0);
        assert!(parse_script("fold-projects;fold-sessions;toggle-projects;next-session;prev-session;drag-divider sessions 40;drag-divider projects -12.5").is_ok());
        assert!(parse_script("drag-divider middle 3").is_err() && parse_script("drag-divider sessions x").is_err());
    }
    #[test]
    fn the_button_folds_and_brings_back_the_old_width() {
        let (mut ui, mut cx, path) = with_state("button");
        drag(&mut ui, &mut cx, "project-divider", 20.0, false);
        click_key(&mut ui, &mut cx, Key::from_text("fold-projects"));
        assert!(ui.state.project_folded && ui.state.project_width == 254.0);
        assert_eq!(width_of(&ui, "projects-panel"), 52);
        assert!(saved(&mut ui, &path).project_folded);
        click_key(&mut ui, &mut cx, Key::from_text("fold-projects"));
        assert!(!ui.state.project_folded);
        assert_eq!(width_of(&ui, "projects-panel"), 254);
        click_key(&mut ui, &mut cx, Key::from_text("fold-sessions"));
        assert_eq!(width_of(&ui, "sessions-panel"), 52);
        assert!(saved(&mut ui, &path).session_folded && !saved(&mut ui, &path).project_folded);
    }
    #[test]
    fn the_rail_has_a_row_per_project_and_a_click_selects() {
        let (mut ui, mut cx, _state) = with_state("rail");
        click_key(&mut ui, &mut cx, Key::from_text("fold-projects"));
        let entries = view::project_rail_entries(&ui.model, &ui.state);
        assert_eq!(ui.model.projects.iter().filter(|p| entries.iter().any(|(_, n)| n.key == project_key(p.id))).count(), ui.model.projects.len());
        assert!(entries.iter().filter(|(h, _)| *h == 40.0).count() == ui.model.projects.len());
        let row = ui.laid.get(project_key(1)).unwrap().rect;
        assert!(row.h == 40 && row.w == 52, "{row:?}");
        click_key(&mut ui, &mut cx, project_key(1));
        assert_eq!(ui.state.selected_project, 1);
    }
    #[test]
    fn f9_hides_and_shows_the_project_panel() {
        let (mut ui, mut cx, path) = with_state("f9");
        tap(&mut ui, &mut cx, 67, 0xffc6, false, false);
        assert!(ui.state.projects_hidden && ui.laid.get(Key::from_text("projects-panel")).is_none());
        assert_eq!(ui.laid.get(Key::from_text("sessions-panel")).unwrap().rect.x, 0);
        assert!(saved(&mut ui, &path).projects_hidden);
        tap(&mut ui, &mut cx, 67, 0xffc6, false, false);
        assert!(!ui.state.projects_hidden && width_of(&ui, "projects-panel") == 234);
        assert!(ui.swallowed.is_empty());
    }
    #[test]
    fn ctrl_tab_goes_round_and_ctrl_number_picks_even_with_the_terminal_focused() {
        let (mut ui, mut cx, _state) = with_state("keys");
        // "Sessions" open: the saved rows are in the ring (u-s2).
        ui.state.sessions_open = true;
        let ring = view::session_ring(&ui.model, &ui.state);
        assert_eq!(ring.len(), 16, "the sample's 13 rows and its three tabs (u-t3)");
        tap(&mut ui, &mut cx, 23, 0xff09, true, false);
        assert_eq!(ui.state.selected_session, Some(ring[0]));
        tap(&mut ui, &mut cx, 23, 0xff09, true, false);
        assert_eq!(ui.state.selected_session, Some(ring[1]));
        tap(&mut ui, &mut cx, 23, 0xfe20, true, true);
        tap(&mut ui, &mut cx, 23, 0xff09, true, true);
        assert_eq!(ui.state.selected_session, ring.last().copied(), "backwards from the first goes to the last");
        tap(&mut ui, &mut cx, 23, 0xff09, true, false);
        assert_eq!(ui.state.selected_session, Some(ring[0]), "forwards from the last goes to the first");
        ui.focus_term = true;
        ui.event(key(4, 0x33, true, false, true), &mut cx);
        assert_eq!(ui.state.selected_session, Some(ring[2]));
        assert_eq!(ui.swallowed, vec![4], "the key is the window's, so is its release");
        ui.event(key(4, 0x33, true, false, false), &mut cx);
        assert!(ui.swallowed.is_empty());
        assert_eq!(chord(0x78, 0x78, Modifiers { ctrl: true, ..Modifiers::default() }), None, "other keys go to the terminal");
        assert_eq!(chord(0x39, 0x39, Modifiers { ctrl: true, ..Modifiers::default() }), Some(Chord::Number(8)));
        assert_eq!(chord(0x33, 0x33, Modifiers::default()), None, "a digit without Ctrl is typing");
    }
    #[test]
    fn a_file_with_a_folded_column_starts_as_a_rail() {
        let path = state_path("start");
        let (mut store, _) = rustam_state::Store::open(path.clone());
        store.update(|w| { w.project_width = 300.0; w.project_folded = true; w.session_width = 150.0; w.projects_hidden = false; }).unwrap();
        let (mut ui, _, mut cx) = fresh();
        ui.open_state(path.clone());
        ui.rebuild(&mut cx);
        assert_eq!(width_of(&ui, "projects-panel"), 52);
        assert_eq!(width_of(&ui, "sessions-panel"), 150);
        assert_eq!(ui.state.project_width, 300.0);
        store.update(|w| w.projects_hidden = true).unwrap();
        let (mut ui, _, mut cx) = fresh();
        ui.open_state(path.to_path_buf());
        ui.rebuild(&mut cx);
        assert!(ui.laid.get(Key::from_text("projects-panel")).is_none());
    }
    /// Widths saved on a wide window, opened in a narrow one: the columns are shown narrowed (the sessions column gives
    /// first) so the work area keeps its 200, the saved widths stay, and the window made wide shows them whole again.
    #[test]
    fn wide_saved_columns_in_a_narrow_window_leave_the_work_area_its_share() {
        let path = state_path("narrow");
        let (mut store, _) = rustam_state::Store::open(path.clone());
        store.update(|w| { w.project_width = 400.0; w.project_folded = false; w.session_width = 300.0; w.session_folded = false; w.projects_hidden = false; }).unwrap();
        let (mut ui, _, mut cx) = fresh();
        ui.open_state(path.to_path_buf());
        ui.resize(Size { w: 640, h: 400 }, 120, &mut cx);
        ui.rebuild(&mut cx);
        assert_eq!((width_of(&ui, "projects-panel"), width_of(&ui, "sessions-panel")), (368, 62), "sessions down to 62 first, then projects");
        assert!(width_of(&ui, "work-panel") >= 200, "the work area keeps its share: {}", width_of(&ui, "work-panel"));
        assert_eq!(ui.state.work_width_px(), width_of(&ui, "work-panel"), "the readers' width is the laid one");
        assert_eq!((ui.state.project_width, ui.state.session_width), (400.0, 300.0), "the saved widths are not touched");
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        ui.rebuild(&mut cx);
        assert_eq!((width_of(&ui, "projects-panel"), width_of(&ui, "sessions-panel")), (400, 300), "a wide window shows them whole");
    }
    #[test]
    fn the_session_rail_has_letters_and_a_click_chooses() {
        let (mut ui, mut cx, _state) = with_state("sessions-rail");
        click_key(&mut ui, &mut cx, Key::from_text("fold-sessions"));
        assert_eq!(width_of(&ui, "sessions-panel"), 52);
        click_key(&mut ui, &mut cx, session_key(1));
        assert_eq!(ui.state.selected_session, Some(1));
        assert_eq!(widgets::abbreviation("Session 2"), "S2");
        assert_eq!(widgets::abbreviation("rustam"), "RU");
    }
    /// Cyrillic layout, the key that is F on the first layout: the window reads F, the event itself is not changed for others.
    #[test]
    fn window_combinations_read_the_latin_letter_of_the_key_on_any_layout() {
        let cyrillic_a = 0x6c1; // the letter on the F key of the Russian layout
        let key = |unshifted: u32, base: u32| InputEvent::Key { raw: 33, keysym: unshifted, unshifted, base, keypad: false, text: None,
            mods: crate::wl::input::Modifiers { ctrl: true, shift: true, ..Default::default() }, pressed: true, repeat: false };
        let read = |ev: InputEvent| match latin_for_window(ev) { InputEvent::Key { unshifted, .. } => unshifted, _ => 0 };
        assert_eq!(read(key(cyrillic_a, 0x66)), 0x66, "a Cyrillic letter is read as the Latin letter of the same key");
        assert_eq!(read(key(0x66, 0x66)), 0x66);
        assert_eq!(read(key(0x31, 0x31)), 0x31, "digits stay");
        assert_eq!(read(key(0xff0d, 0xff0d)), 0xff0d, "a key with no letter stays as it is");
        assert_eq!(read(key(cyrillic_a, cyrillic_a)), cyrillic_a, "no Latin layout at all: nothing to read");
        assert!(matches!(chord(cyrillic_a, read(key(cyrillic_a, 0x66)), crate::wl::input::Modifiers { ctrl: true, shift: true, ..Default::default() }), Some(Chord::FocusSearch)));
    }

    // ---- Ctrl+W, Ctrl+Q, Esc and leaving the window ----
    type Sent = std::rc::Rc<std::cell::RefCell<Vec<rustam_proto::frame::Message>>>;
    /// A window with one open session of rustam (`s1`, row 5) and a recorder in place of the messages to sessions.
    fn with_session() -> (Ui, Cx, Sent) {
        use model::{OwnState, ProjectRow, SessionRow, Status};
        let project = ProjectRow { id: 0, name: "p".into(), path: "/p".into(), dir: "/p".into(), subtitle: String::new(), summary: String::new(), key_files: Vec::new(), pinned: false, archived: false, status: Status::Idle, time: String::new(), icon: None };
        let mut rows = vec![SessionRow { id: 5, project_id: 0, name: "work".into(), subtitle: String::new(), live: true, status: Status::Idle, time: String::new(), terminal: Some("s1".into()), card: None,
            own: Some(OwnState { state: Some(rustam_proto::ProgramState::Running), agents: 0, tasks: 0 }), transcript: None, claude: None, foreign_pid: None }];
        rows.push(SessionRow { id: 6, terminal: None, own: None, live: false, name: "old conversation".into(), ..rows[0].clone() });
        let mut ui = Ui::new(Model { projects: vec![project], sessions: rows, ..Model::default() }, Arc::new(UiStats::default()), Arc::default(), Vec::new());
        ui.state.selected_session = Some(5);
        let sent: Sent = Default::default();
        let log = sent.clone();
        ui.link.hooks.send = Some(Box::new(move |_, message| { log.borrow_mut().push(message); Ok(()) }));
        let mut cx = Cx::default();
        ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
        (ui, cx, sent)
    }
    #[test]
    fn ctrl_w_closes_the_selected_open_session_as_the_bar_does_and_nothing_else() {
        let (mut ui, mut cx, sent) = with_session();
        ui.focus_term = true;
        ui.event(key(25, 0x77, true, false, true), &mut cx);
        assert!(matches!(sent.borrow().as_slice(), [rustam_proto::frame::Message::WhoIsAlive]), "the bar's close asks who is alive first");
        assert_eq!(ui.swallowed, vec![25], "the key is the window's, not the terminal's");
        ui.event(key(25, 0x77, true, false, false), &mut cx);
        assert!(ui.swallowed.is_empty());
        // A saved conversation (the reader) and the overview of the project are not sessions: nothing is asked.
        let (mut ui, mut cx, sent) = with_session();
        ui.state.selected_session = Some(6);
        tap(&mut ui, &mut cx, 25, 0x77, true, false);
        ui.state.selected_session = None;
        tap(&mut ui, &mut cx, 25, 0x77, true, false);
        assert!(sent.borrow().is_empty() && !cx.take_quit());
        assert_eq!(chord(0x77, 0x77, Modifiers { ctrl: true, shift: true, ..Modifiers::default() }), None, "Ctrl+Shift+W is not the window's");
    }
    #[test]
    fn ctrl_q_quits_and_esc_never_does() {
        let (mut ui, mut cx, _state) = with_state("quit");
        tap(&mut ui, &mut cx, 26, 0x71, true, false);
        assert!(cx.take_quit());
        // Esc with nothing open: no quit. It still closes a menu and empties the search.
        tap(&mut ui, &mut cx, 9, 0xff1b, false, false);
        assert!(!cx.take_quit());
        ui.run_script(ScriptAction::Search("alpha".into()), &mut cx);
        tap(&mut ui, &mut cx, 9, 0xff1b, false, false);
        tap(&mut ui, &mut cx, 9, 0xff1b, false, false);
        assert!(ui.search.editor.text().is_empty() && !ui.search.focused && !cx.take_quit());
        ui.run_script(ScriptAction::Menu(RowKind::Project, 0), &mut cx);
        assert!(ui.menu.is_some());
        tap(&mut ui, &mut cx, 9, 0xff1b, false, false);
        assert!(ui.menu.is_none() && !cx.take_quit());
        assert!(matches!(parse_script("quit").as_deref(), Ok([ScriptAction::Quit])));
        ui.run_script(ScriptAction::Quit, &mut cx);
        assert!(cx.take_quit());
    }
    #[test]
    fn leaving_writes_the_state_and_lets_the_sessions_go_without_a_word() {
        let (mut ui, mut cx, sent) = with_session();
        let path = state_path("leave");
        ui.open_state(path.clone());
        ui.floating_size(Size { w: 1405, h: 942 }, &mut cx);
        ui.floating_size(Size { w: 1000, h: 700 }, &mut cx);
        assert!(!path.exists(), "the change waits for its time");
        let dir = super::test_dir::TestDir::new("u-k1", "leave");
        ui.data = Some(Data::new(rustam_data::load::Paths { config: dir.join("config"), cache: dir.join("cache"), claude: dir.join("claude") }, Arc::new(UiStats::default())));
        ui.close();
        let file = rustam_state::Store::open(path.to_path_buf()).0.state().clone();
        assert_eq!(file.window_size, Some([1000, 700]), "written at once, not at its time");
        assert!(sent.borrow().is_empty(), "no End, no Remove: the sessions live on");
        assert!(ui.data.is_none() && ui.pane.is_none() && ui.tray.is_none(), "the connections, the watch and the load channel are closed");
    }
    #[test]
    fn a_step_that_opens_a_dialog_reports_what_its_rebuild_marked() {
        let (mut ui, _, mut cx) = fresh();
        let (marks, area) = ui.run_step(ScriptAction::NewProject, &mut cx);
        assert!(ui.dialog.is_some() && marks > 0 && area > 0, "the dialog is open and the step says so: {marks} {area}");
        assert_eq!(ui.run_step(ScriptAction::Wait(1), &mut cx), (0, 0), "a step that changes nothing: nothing");
    }
    #[test]
    fn the_terminal_is_told_the_pointer_went_to_the_columns_and_its_slider_goes_dark() {
        let (mut ui, mut cx, _) = with_session();
        ui.sync_pane(false);
        ui.rebuild(&mut cx);
        let term = ui.laid.get(TERM_VIEW).expect("the terminal is laid out").rect;
        let strip = |m: &Rect| m.x1 > term.right() - 15 && m.x0 < term.right();
        let full = Rect::new(0, 0, 1405, 942);
        let _ = cx.take_marks(full);
        ui.event(InputEvent::PointerMove { x: f64::from(term.right() - 6), y: f64::from(term.y + term.h / 2) }, &mut cx);
        assert!(cx.take_marks(full).iter().any(strip), "over the slider: it lights up");
        ui.event(InputEvent::PointerMove { x: 100.0, y: 300.0 }, &mut cx);
        assert!(cx.take_marks(full).iter().any(strip), "on the column: the node was told and its slider goes dark");
        ui.event(InputEvent::PointerMove { x: 110.0, y: 300.0 }, &mut cx);
        assert!(!cx.take_marks(full).iter().any(strip), "told once");
    }

}
