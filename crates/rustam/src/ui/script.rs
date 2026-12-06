//! The steps of `--script`: what each one is (`ScriptAction`), how a line of them is read (`parse_script`), when each
//! is due (`Schedule`) and what it does in the window (`Ui::run_script`). The window only asks the schedule for the due
//! step and runs it (`Ui::timer`).
use std::time::{Duration, Instant};
use crate::app::{Content, Cx};
use crate::wl::input::{InputEvent, Modifiers, TouchPhase};
use rustam_tree::{Key, Point};
use super::{Chord, Side, Ui, account, ask, bar, delete, icon_picker, move_picker, new_session, quick_ref, reader, reorder, report};
use super::menu::RowKind;
use super::text::TextMeasure;
use super::view::{PROJECT_SCROLL, READER_SCROLL};

#[derive(Clone, Debug)]
pub enum ScriptAction { /** A step of the folders of projects (`folders.rs`). */ Folder(super::folders::Step), SelectProject(u64), SelectSession(u64), OpenSession(String), ScrollProjects(i32), Wheel(f64, f64, f64), Hover(i32, i32), Wait(u64), Type(String), Pointer(PointerStep, f64, f64), NewSession, ResumeTab, DropTab, ReadTab, Bar(bar::Act), BarStop(usize), BarTool(bar::Tool),Fold(Side), TogglePanel, StepSession(i32), DragDivider(Side, f32), Menu(RowKind, usize), MenuItem(usize), MenuClose, ReaderSearch(String), ReaderStep(i32), ReaderTools, ReaderFindClear, ReaderScroll(i32), ReaderWheel(i32), ReaderPrevious, ReaderRefresh, ReaderActions, ReaderZoom(i32), ReaderSelect(usize, usize), ReaderCopy, Compose(String), ComposeSend, ComposeAttach(std::path::PathBuf),Toast(String), DialogKey(u32), DialogType(String), OverviewPin, OverviewArchive, OverviewTitle(String), OverviewSummary(String), OverviewCopyPath, OverviewRegenerate, OverviewReference, OverviewSend,UsageOpen, UsageClose, UsageRefresh, UsageReading(u8), AccountMenu, SettingsOpen, SettingsEmpty, SettingsPrompt(usize), RegistryAside, RegistryAsideConfirm, SettingsRestore, SettingsRestorePick(usize), SettingsRestoreConfirm, Search(String), SearchPick(usize), DelegatesToggle, SearchDelegates, DragPinned(usize, usize), DragOpen(usize, usize), SessionsToggle, OpenToggle,NewDialog, DialogField(usize, String), DialogProgram(new_session::Program), NewProject, NewProjectHere(usize), Touch(TouchPhase, Option<(f64, f64)>), DialogChoose(std::path::PathBuf), Icon(icon_picker::Step), ToastOk(String), ToastButton, Move(move_picker::Step), Quit, CloseTab(String), Quick(quick_ref::Step), Ask(ask::Step), Report(report::Step), Chat(super::chat::Step), Memory(super::memory::Step), SettingsMemory(String), Language(String), Style(String), StyleNew(String), StylePalette(String), StyleColor(String, String), StyleReset(String), AccountItem(usize), SettingsCount(usize, u64), ComposeDrop(std::path::PathBuf), ComposePointer(PointerStep, f64, f64), Delete(delete::Step), TermMenu(f64, f64), TermText(String), ReaderMenu(f64, f64), /** The right button on the search field (`None`) or a dialog's field `k`. */ FieldMenu(Option<usize>), Leave, Key(KeyStep), Mods(Modifiers), TermPicture(std::path::PathBuf), Gallery(super::gallery::Step), Permission(super::permission::Step), Draft(super::draft::Step), /** A click on the row N of the session column with the modifier of the pick held (`multisel.rs`). */ ClickSession(usize, super::selection::Pick),
    /** `resize W H`: the window sizes itself, as a drag of its edge (logical points). */ Resize(u32, u32),
    /** `columns-handle`: the handle of the hidden columns (`fold.rs`); `bar-more`: «⋯» of the narrowest bar. */ FoldClick(Key),
    /** `selection-exit`, `selection-close`, `selection-delete`: a button of the bar of the mode of selection (`selbar.rs`). */ SelBar(super::selbar::Button) }
/// A scripted left-button step in logical window coordinates; it goes through the same input route as the real pointer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum PointerStep { Press, Move, Release }
/// The steps of a script line: the parts between `;`. `\;` is a semicolon inside a step (`type echo a\; echo b\n`).
fn split_steps(raw: &str) -> Vec<String> {
    let (mut parts, mut part, mut chars) = (Vec::new(), String::new(), raw.chars().peekable());
    while let Some(c) = chars.next() {
        match c {
            '\\' if chars.peek() == Some(&';') => { chars.next(); part.push(';'); }
            ';' => parts.push(std::mem::take(&mut part)),
            c => part.push(c),
        }
    }
    parts.push(part);
    parts
}
/// The script's `term-picture PATH`: the file's bytes as a picture on the board, its type by the file's extension.
pub(super) fn picture_paste(path: &std::path::Path) -> Option<crate::app::Pasted> {
    let bytes = std::fs::read(path).map_err(|e| eprintln!("script term-picture {}: {e}", path.display())).ok()?;
    let ext = path.extension().and_then(|e| e.to_str()).map(str::to_ascii_lowercase);
    let mime = match ext.as_deref() { Some("jpg" | "jpeg") => "image/jpeg", Some("gif") => "image/gif", Some("webp") => "image/webp", Some("bmp") => "image/bmp", _ => "image/png" };
    Some(crate::app::Pasted::Picture { mime: mime.into(), bytes })
}
pub fn parse_script(raw: &str) -> Result<Vec<ScriptAction>, String> {
    split_steps(raw).iter().filter(|part| !part.trim().is_empty()).map(|part| {
        // `type TEXT`: the rest of the part is typed as it is; `\n` is the Enter key.
        if let Some(text) = part.trim().strip_prefix("type ") { return Ok(ScriptAction::Type(text.replace("\\n", "\n"))); }
        // `term-text TEXT`: the terminal node shows TEXT as if its session had printed it (`\n` is a new line): the stand
        // has no session behind the node.
        if let Some(text) = part.trim().strip_prefix("term-text ") { return Ok(ScriptAction::TermText(text.replace("\\n", "\r\n"))); }
        // `term-picture PATH`: the picture file's bytes are the board's answer to a paste in the terminal (a picture and no text).
        if let Some(path) = part.trim().strip_prefix("term-picture ") { return Ok(ScriptAction::TermPicture(path.trim().into())); }
        // `icon-open N`, `icon-search TEXT`, `icon-page icons|emoji`, `icon-pick K`, `icon-emoji TEXT`, `icon-reset`,
        // `icon-file PATH`, `icon-close`: the icon chooser (see `icon_picker.rs`).
        if let Some(step) = icon_picker::parse_step(part) { return step.map(ScriptAction::Icon); }
        // `move-open N`, `move-search TEXT`, `move-pick K`: the chooser of "Move to project…" (see `move_picker.rs`).
        if let Some(step) = move_picker::parse_step(part) { return step.map(ScriptAction::Move); }
        // `overview-delete`, `delete-open project`, `delete-open session N`: deleting (see `delete.rs`).
        if let Some(step) = delete::parse_step(part) { return step.map(ScriptAction::Delete); }
        // `folder all|N`, `folder-menu all|N`, `folder-new NAME`, `folder-new-with P NAME`, `folder-rename N NAME`,
        // `folder-delete N`, `folder-move N left|right`, `folder-put N P`, `folder-take N P`: the folders of projects (see `folders.rs`).
        if let Some(step) = super::folders::parse_step(part) { return step.map(ScriptAction::Folder); }
        // `quick-open`, `quick-search TEXT`, `quick-pick K`: the "Quick reference" popup (see `quick_ref.rs`).
        if let Some(step) = quick_ref::parse_step(part) { return step.map(ScriptAction::Quick); }
        if let Some(step) = ask::parse_step(part) { return step.map(ScriptAction::Ask); }
        // `report-toggle`, `report-show PATH`, `report-section R S`, …: the reports panel (see `report.rs`).
        if let Some(step) = report::parse_step(part) { return step.map(ScriptAction::Report); }
        // `chat-toggle`, `chat-kind K`, `chat-click N`, `chat-more N|last`, `chat-scroll DY`: the chat panel (see `chat.rs`).
        if let Some(step) = super::chat::parse_step(part) { return step.map(ScriptAction::Chat); }
        // `budget-state CUR HIGH [SWAP] [STALL] [kills=N]`, `budget-raise|list|dismiss`, `budget-pause N`, `budget-stop N`: the memory strip and list (see `memory.rs`).
        if let Some(step) = super::memory::parse_step(part) { return step.map(ScriptAction::Memory); }
        // `perm-ask ID TEXT`, `perm-clear ID`, `perm-show`: a session asks for permission (see `permission.rs`).
        if let Some(step) = super::permission::parse_step(part) { return step.map(ScriptAction::Permission); }
        if let Some(step) = super::draft::parse_step(part) { return step.map(ScriptAction::Draft); }
        // `selection-exit`, `selection-close`, `selection-delete`: the bar of the mode of selection (see `selbar.rs`).
        if let Some(button) = super::selbar::parse_step(part) { return Ok(ScriptAction::SelBar(button)); }
        // `gallery-open PATH… [@N]`, `gallery-next`, `gallery-prev`, `gallery-close`: the picture viewer; `gallery-menu`: the
        // right button on its picture; `image-copy`: "Copy image" of the open picture menu (see `gallery.rs`).
        if let Some(step) = super::gallery::parse_step(part) { return step.map(ScriptAction::Gallery); }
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
        // `style-new NAME`: "New style…" answered with NAME (the rest of the part).
        if let Some(name) = part.trim().strip_prefix("style-new ") { return Ok(ScriptAction::StyleNew(name.trim().to_string())); }
        let words: Vec<_> = part.split_whitespace().collect();
        match words.as_slice() {
            // `style-palette KEY` opens the palette of a base colour of the style in force (`accent`, `terminal.background`),
            // `style-color KEY #RRGGBB` sets it by the path the palette's pointer takes, `style-reset KEY` is its "Reset".
            ["style-palette", key] => Ok(ScriptAction::StylePalette((*key).to_owned())),
            ["style-color", key, value] => Ok(ScriptAction::StyleColor((*key).to_owned(), (*value).to_owned())),
            ["style-reset", key] => Ok(ScriptAction::StyleReset((*key).to_owned())),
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
            ["usage-reading", n] => n.parse().map(ScriptAction::UsageReading).map_err(|_| format!("invalid percent: {n}")),
            ["settings-open"] => Ok(ScriptAction::SettingsOpen),
            ["settings-empty"] => Ok(ScriptAction::SettingsEmpty),
            ["settings-prompt", n] => n.parse().map(ScriptAction::SettingsPrompt).map_err(|_| format!("invalid prompt number: {n}")),
            // `language en|ru|uk`: the window switches to that language as if its choice on the settings page was clicked.
            ["language", code] => Ok(ScriptAction::Language((*code).to_owned())),
            // `style ID|default`: the window takes that style as if it was chosen in the settings.
            ["style", id] => Ok(ScriptAction::Style((*id).to_owned())),
            ["settings-memory", gb] => Ok(ScriptAction::SettingsMemory((*gb).to_owned())),
            ["registry-aside"] => Ok(ScriptAction::RegistryAside),
            ["registry-aside-confirm"] => Ok(ScriptAction::RegistryAsideConfirm),
            ["settings-restore"] => Ok(ScriptAction::SettingsRestore),
            ["settings-restore-pick", n] => n.parse().map(ScriptAction::SettingsRestorePick).map_err(|_| format!("invalid trash row number: {n}")),
            ["settings-restore-confirm"] => Ok(ScriptAction::SettingsRestoreConfirm),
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
            ["open-toggle"] => Ok(ScriptAction::OpenToggle),
            ["search-pick", n] => n.parse().map(ScriptAction::SearchPick).map_err(|_| format!("invalid result number: {n}")),
            ["select-project", n] => n.parse().map(ScriptAction::SelectProject).map_err(|_| format!("invalid project number: {n}")),
            ["select-session", n] => n.parse().map(ScriptAction::SelectSession).map_err(|_| format!("invalid session number: {n}")),
            // `open-session ID`: the tab of the live rustam session ID is selected as by the owner (see `open_session`).
            ["open-session", id] if rustam_proto::names::valid_id(id) => Ok(ScriptAction::OpenSession(id.to_string())),
            ["open-session", id] => Err(format!("invalid session id: {id}")),
            ["scroll-projects", n] => n.parse().map(ScriptAction::ScrollProjects).map_err(|_| format!("invalid scroll amount: {n}")),
            // `wheel X,Y,DY`: the wheel at X, Y (logical points) moves DY pixels, as a touchpad's scroll there.
            ["wheel", xyd] => {
                let mut parts = xyd.split(',').map(str::parse::<f64>);
                match (parts.next(), parts.next(), parts.next(), parts.next()) {
                    (Some(Ok(x)), Some(Ok(y)), Some(Ok(dy)), None) => Ok(ScriptAction::Wheel(x, y, dy)),
                    _ => Err(format!("wheel requires X,Y,DY: {xyd}")),
                }
            }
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
            ["resize", w, h] => match (w.parse(), h.parse()) { (Ok(w), Ok(h)) => Ok(ScriptAction::Resize(w, h)), _ => Err(format!("invalid size: {w} {h}")) },
            ["columns-handle"] => Ok(ScriptAction::FoldClick(super::fold::handle_key())),
            ["bar-more"] => Ok(ScriptAction::FoldClick(bar::more_key())),
            ["new-session"] => Ok(ScriptAction::NewSession),
            ["new-dialog"] => Ok(ScriptAction::NewDialog),
            // `new-project`: the dialog of a new project; `new-project-here N`: the same from the menu of project N.
            ["new-project"] => Ok(ScriptAction::NewProject),
            ["new-project-here", n] => n.parse().map(ScriptAction::NewProjectHere).map_err(|_| format!("invalid project number: {n}")),
            ["dialog-program", "codex"] => Ok(ScriptAction::DialogProgram(new_session::Program::Codex)),
            ["dialog-program", "claude"] => Ok(ScriptAction::DialogProgram(new_session::Program::Claude)),
            ["resume-tab"] => Ok(ScriptAction::ResumeTab),
            ["drop-tab"] => Ok(ScriptAction::DropTab),
            // `stop-process N`: "Stop" of the N-th process (from 1) of the list under the bar.
            ["stop-process", n] => n.parse().map(ScriptAction::BarStop).map_err(|_| format!("invalid process number: {n}")),
            ["close-session"] => Ok(ScriptAction::Bar(bar::Act::Close)),
            // `quit`: Ctrl+Q — the window leaves as by its close button.
            ["quit"] => Ok(ScriptAction::Quit),
            // `close-tab ID`: what `rustam --close-tab ID` asks of the window (a session id or a conversation id).
            ["close-tab", id] => Ok(ScriptAction::CloseTab((*id).to_string())),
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
            // `click-session N` / `ctrl-click-session N` / `shift-click-session N`: the left button on the row N of the shown
            // project, plain or with Ctrl or Shift held (the ticks of `multisel.rs`); the right button is `menu session N`.
            [name @ ("click-session" | "ctrl-click-session" | "shift-click-session"), n] => {
                let pick = match *name { "ctrl-click-session" => super::selection::Pick::Toggle, "shift-click-session" => super::selection::Pick::Range, _ => super::selection::Pick::Show };
                n.parse().map(|n| ScriptAction::ClickSession(n, pick)).map_err(|_| format!("invalid row number: {n}"))
            }
            ["menu-item", k] => k.parse().map(ScriptAction::MenuItem).map_err(|_| format!("invalid item number: {k}")),
            ["menu-close"] => Ok(ScriptAction::MenuClose),
            ["term-menu", x, y] => Ok(ScriptAction::TermMenu(x.parse().map_err(|_| format!("invalid term-menu X: {x}"))?, y.parse().map_err(|_| format!("invalid term-menu Y: {y}"))?)),
            // `field-menu search` / `field-menu dialog K`: the right button in the middle of that field's text (its menu).
            ["field-menu", "search"] => Ok(ScriptAction::FieldMenu(None)),
            ["field-menu", "dialog", k] => k.parse().map(|k| ScriptAction::FieldMenu(Some(k))).map_err(|_| format!("invalid dialog field number: {k}")),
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
            // `key COMBO`: one press and release of a key with its modifiers (`ctrl+a`, `shift+left`, `ctrl+shift+end`, `a`),
            // to whatever has the keyboard, as the compositor would bring it.
            ["key", combo] => parse_key(combo).map(ScriptAction::Key),
            // `mods ctrl+shift` / `mods none`: the modifiers go down and stay held (a Ctrl+click is `mods ctrl;press X,Y;
            // release X,Y;mods none`), as the compositor's `wl_keyboard.modifiers` says it.
            ["mods", "none"] => Ok(ScriptAction::Mods(Modifiers::default())),
            ["mods", combo] => parse_key(&format!("{combo}+a")).map(|step| ScriptAction::Mods(step.mods)),
            ["reader-next"] => Ok(ScriptAction::ReaderStep(1)),
            ["reader-prev"] => Ok(ScriptAction::ReaderStep(-1)),
            ["reader-tools"] => Ok(ScriptAction::ReaderTools),
            // `reader-find-clear`: the click on the search field's clear icon.
            ["reader-find-clear"] => Ok(ScriptAction::ReaderFindClear),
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
            // detents of the wheel over the reader, as the compositor gives them (steps, no pixels): the window's own route
            ["reader-wheel", n] => n.parse().map(ScriptAction::ReaderWheel).map_err(|_| format!("invalid wheel detents: {n}")),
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
    pub(super) fn done(&self) -> usize { self.index }
    /// The action that is due at `now`; the next one is due after this one's `wait` (for `wait` actions).
    pub fn take_due(&mut self, now: Instant) -> Option<ScriptAction> {
        if !self.due.is_some_and(|due| now >= due) || self.index >= self.actions.len() { return None; }
        let action = self.actions[self.index].clone(); self.index += 1;
        let wait = if let ScriptAction::Wait(ms) = action { ms } else { 0 };
        self.due = (self.index < self.actions.len()).then(|| now + Duration::from_millis(wait));
        Some(action)
    }
}

/// One key press and release, as the keyboard adapter would deliver it.
pub(super) fn key_events(ch: char) -> [InputEvent; 2] {
    let (keysym, text) = match ch { '\n' => (0xff0d, None), '\t' => (0xff09, None), c => (c as u32, Some(c.to_string())) };
    let unshifted = ch.to_lowercase().next().map_or(keysym, |c| if ch == '\n' || ch == '\t' { keysym } else { c as u32 });
    let key = |pressed| InputEvent::Key { raw: 0, keysym, unshifted, base: unshifted, keypad: false, text: if pressed { text.clone() } else { None }, mods: Modifiers::default(), pressed, repeat: false };
    [key(true), key(false)]
}

/// The script's `key COMBO`: the key's symbol as the layout gives it with the modifiers held, the symbol without them, the
/// modifiers and the text the key types (none with Ctrl or Alt held).
#[derive(Clone, Debug)]
pub struct KeyStep { keysym: u32, unshifted: u32, base: u32, mods: Modifiers, text: Option<String> }
/// The Latin letter of the same physical key for a letter of the Russian layout: what the keyboard adapter gives as
/// `base` (`wl/keys.rs`), so `key ctrl+с` (the Cyrillic letter) is the chord the owner presses on that layout.
fn latin_of_russian(c: char) -> Option<char> {
    const RU: &str = "йцукенгшщзхъфывапролджэячсмитьбю";
    const EN: &str = "qwertyuiop[]asdfghjkl;'zxcvbnm,.";
    RU.chars().zip(EN.chars()).find(|(r, _)| *r == c).map(|(_, e)| e)
}
/// `ctrl+shift+left`: the modifiers (`ctrl`, `shift`, `alt`, `super`) and one key — a named one (`enter`, `esc`, `tab`,
/// `space`, `backspace`, `delete`, `left`, `right`, `up`, `down`, `home`, `end`, `pageup`, `pagedown`) or one character.
fn parse_key(combo: &str) -> Result<KeyStep, String> {
    let mut parts: Vec<&str> = combo.split('+').collect();
    let name = parts.pop().filter(|n| !n.is_empty()).ok_or_else(|| format!("invalid key: {combo}"))?;
    let mut mods = Modifiers::default();
    for m in parts {
        match m.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => mods.ctrl = true,
            "shift" => mods.shift = true,
            "alt" => mods.alt = true,
            "super" | "logo" => mods.logo = true,
            _ => return Err(format!("invalid modifier: {m}")),
        }
    }
    let named = match name.to_ascii_lowercase().as_str() {
        "enter" => Some(0xff0d), "esc" | "escape" => Some(0xff1b), "tab" => Some(0xff09), "space" => Some(0x20),
        "backspace" => Some(0xff08), "delete" => Some(0xffff), "left" => Some(0xff51), "right" => Some(0xff53),
        "up" => Some(0xff52), "down" => Some(0xff54), "home" => Some(0xff50), "end" => Some(0xff57),
        "pageup" => Some(0xff55), "pagedown" => Some(0xff56), "menu" => Some(0xff67), "f10" => Some(0xffc7), _ => None,
    };
    let mut chars = name.chars();
    let (keysym, unshifted, ch) = match (named, chars.next(), chars.next()) {
        // Shift+Tab is ISO_Left_Tab, as xkb gives it.
        (Some(0xff09), ..) if mods.shift => (0xfe20, 0xff09, None),
        (Some(0x20), ..) => (0x20, 0x20, Some(' ')),
        (Some(sym), ..) => (sym, sym, None),
        (None, Some(c), None) => {
            let lower = c.to_lowercase().next().unwrap_or(c);
            let shown = if mods.shift { c.to_uppercase().next().unwrap_or(c) } else { lower };
            (shown as u32, lower as u32, Some(shown))
        }
        _ => return Err(format!("invalid key: {name}")),
    };
    let text = ch.filter(|_| !mods.ctrl && !mods.alt).map(String::from);
    let base = char::from_u32(unshifted).and_then(latin_of_russian).map_or(unshifted, u32::from);
    Ok(KeyStep { keysym, unshifted, base, mods, text })
}
impl KeyStep {
    /// The modifiers going down, the key's press and release with them held, the modifiers going up (as a compositor sends
    /// them: `wl_keyboard.modifiers` around the key).
    fn events(&self) -> [InputEvent; 4] {
        let key = |pressed| InputEvent::Key { raw: 0, keysym: self.keysym, unshifted: self.unshifted, base: self.base, keypad: false, text: if pressed { self.text.clone() } else { None }, mods: self.mods, pressed, repeat: false };
        [InputEvent::Modifiers(self.mods), key(true), key(false), InputEvent::Modifiers(Modifiers::default())]
    }
}

/// One press and release of a key that has no text.
fn dialog_key_events(keysym: u32) -> [InputEvent; 2] {
    let key = |pressed| InputEvent::Key { raw: 0, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods: Modifiers::default(), pressed, repeat: false };
    [key(true), key(false)]
}

impl Ui {
    /// One step of the script and what it changed on the screen: the rectangles and the area every mark of the step put
    /// into the pass, whoever made it (a rebuild, the terminal node's repaint). A step that opens a dialog, presses the
    /// pointer or shows a toast marks inside the act it calls, and its branch of `run_script` has no rebuild of its own to
    /// return.
    pub(super) fn run_step(&mut self, action: ScriptAction, cx: &mut Cx) -> (u64, u64) {
        super::node_host::step_marks(cx, |cx| { let _ = self.run_script(action, cx); })
    }
    pub(super) fn run_script(&mut self, action: ScriptAction, cx: &mut Cx) -> (usize, u64) {
        match action {
            // Script numbers are positions in the lists, as the help says; row ids are hashes with real data.
            ScriptAction::SelectProject(n) => {
                let id = usize::try_from(n).ok().and_then(|n| self.model.projects.get(n)).map(|p| p.id);
                self.owner_chose();
                match id.and_then(|id| self.open_project(id, cx)) {
                    Some(on_row) => { self.persist_project(); self.persist_tab(); self.sync_pane(on_row); self.rebuild(cx) }
                    None => (0, 0),
                }
            }
            ScriptAction::SelectSession(n) => {
                let selected = self.state.selected_project;
                let id = usize::try_from(n).ok().and_then(|n| self.model.sessions.iter().filter(|s| s.project_id == selected).nth(n)).map(|s| s.id);
                self.owner_chose();
                if id.is_some_and(|id| self.select_session(id, cx)) { self.persist_tab(); self.sync_pane(true); self.rebuild(cx) } else { (0, 0) }
            }
            ScriptAction::OpenSession(session) => {
                self.owner_chose();
                if self.open_session(&session, cx) { self.persist_tab(); self.sync_pane(true); self.rebuild(cx) } else { (0, 0) }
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
            ScriptAction::CloseTab(id) => if self.close_tab(&id, cx) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::NewProjectHere(n) => { if let Some(id) = self.model.projects.get(n).map(|p| p.id) { self.open_new_project_here(id, cx); } (0, 0) }
            ScriptAction::DialogProgram(program) => if self.dialog_set_program(program) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::DialogChoose(path) => if self.dialog_choose_answer(path) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::Icon(step) => self.script_icon(step, cx),
            ScriptAction::Move(step) => self.script_move(step, cx),
            ScriptAction::Delete(step) => self.script_delete(step, cx),
            ScriptAction::Folder(step) => self.script_folder(step, cx),
            ScriptAction::Quick(step) => self.script_quick(step, cx),
            ScriptAction::Ask(step) => self.script_ask(step, cx),
            ScriptAction::Report(step) => self.script_report(step, cx),
            ScriptAction::Chat(step) => self.script_chat(step, cx),
            ScriptAction::Memory(step) => self.script_memory(step, cx),
            ScriptAction::Permission(step) => self.script_permission(step, cx),
            ScriptAction::Draft(step) => self.script_draft(step, cx),
            ScriptAction::Gallery(step) => self.script_gallery(step, cx),
            ScriptAction::AccountItem(k) => if self.chrome_click(account::item_key(k), cx) == Some(true) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ResumeTab => if self.resume_tab(cx) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::DropTab => if self.drop_tab(cx) { self.sync_pane(false); self.rebuild(cx) } else { (0, 0) },
            ScriptAction::Bar(act) => if self.bar_do(act, cx) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::BarStop(n) => if self.bar_stop_nth(n, cx) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::BarTool(tool) => if self.bar_tool(tool, cx) { self.sync_pane(false); self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ReadTab => if self.read_tab(cx) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ScrollProjects(dy) => {
                let Some(item) = self.laid.get(PROJECT_SCROLL) else { return (0, 0) };
                let p = Point { x: item.rect.x + 8, y: item.rect.y + 8 };
                let out = self.state.tree.wheel(&self.laid, p, 0, dy);
                self.apply(out, cx)
            }
            ScriptAction::Wheel(x, y, dy) => {
                // a touchpad's move: its steps as the window makes them (`wl::window::wheel_steps`)
                self.event(InputEvent::Wheel { x, y, horizontal_steps: 0.0, vertical_steps: dy / crate::wl::input::TOUCHPAD_PX_PER_STEP, horizontal_pixels: 0.0, vertical_pixels: dy }, cx);
                (0, 0)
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
            ScriptAction::ClickSession(n, pick) => self.script_click_session(n, pick, cx),
            ScriptAction::MenuItem(k) => self.script_menu_item(k, cx),
            ScriptAction::MenuClose => self.script_menu_close(cx),
            ScriptAction::TermMenu(x, y) => self.script_term_menu(x, y, cx),
            ScriptAction::ReaderMenu(x, y) => self.script_reader_menu(x, y, cx),
            ScriptAction::FieldMenu(k) => self.script_field_menu(k, cx),
            ScriptAction::Leave => { self.event(InputEvent::PointerLeave, cx); (0, 0) }
            ScriptAction::Resize(w, h) => { cx.resize(crate::app::Size { w, h }); (0, 0) }
            ScriptAction::FoldClick(key) => if self.fold_click(key).or_else(|| self.bar_click(key, cx)).unwrap_or(false) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::SelBar(button) => self.script_selbar(button, cx),
            ScriptAction::Key(step) => {
                for ev in step.events() { self.event(ev, cx); }
                (0, 0)
            }
            ScriptAction::Mods(mods) => { self.event(InputEvent::Modifiers(mods), cx); (0, 0) }
            ScriptAction::TermText(text) => { self.with_pane(cx, |pane, cx| pane.script_output(text.as_bytes(), cx)); (0, 0) }
            ScriptAction::TermPicture(path) => {
                let Some(content) = picture_paste(&path) else { return (0, 0) };
                self.with_pane(cx, |pane, cx| pane.event(InputEvent::Pasted { board: crate::app::Board::Clipboard, content }, cx));
                (0, 0)
            }
            ScriptAction::ReaderSearch(text) => { let m = TextMeasure::new(cx, &self.measures); let done = self.reader.search(&text, &m, self.state.scale120); if done { self.rebuild(cx) } else { (0, 0) } }
            ScriptAction::ReaderStep(dir) => { let m = TextMeasure::new(cx, &self.measures); let done = self.reader.step(dir, &m, self.state.scale120); if done { self.rebuild(cx) } else { (0, 0) } }
            ScriptAction::ReaderTools => if self.reader.tools() { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ReaderPrevious => self.script_reader(reader::previous_key(), cx),
            ScriptAction::ReaderRefresh => self.script_reader(reader::refresh_key(), cx),
            ScriptAction::ReaderActions => self.script_reader(reader::actions_key(), cx),
            ScriptAction::ReaderFindClear => self.script_reader(reader::find_clear_key(), cx),
            ScriptAction::ReaderZoom(dir) => if self.reader.zoom(dir) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ReaderSelect(a, b) => if self.reader_select(a, b, cx) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::ReaderCopy => { self.reader_copy_script(cx); (0, 0) }
            ScriptAction::ReaderScroll(dy) => {
                let Some(item) = self.laid.get(READER_SCROLL) else { return (0, 0) };
                let p = Point { x: item.rect.x + 8, y: item.rect.y + 8 };
                let out = self.state.tree.wheel(&self.laid, p, 0, dy);
                self.apply(out, cx)
            }
            ScriptAction::ReaderWheel(n) => {
                let Some(item) = self.laid.get(READER_SCROLL) else { return (0, 0) };
                let s = f64::from(self.state.scale120.max(1)) / 120.0;
                let (x, y) = (f64::from(item.rect.x + item.rect.w / 2) / s, f64::from(item.rect.y + item.rect.h / 2) / s);
                let before = cx.marked();
                self.event(InputEvent::Wheel { x, y, horizontal_steps: 0.0, vertical_steps: f64::from(n), horizontal_pixels: 0.0, vertical_pixels: 0.0 }, cx);
                let after = cx.marked();
                (usize::try_from(after.0 - before.0).unwrap_or(usize::MAX), after.1 - before.1)
            }
            ScriptAction::Compose(text) => if self.reader_compose_type(&text) { self.rebuild(cx) } else { (0, 0) },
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
            // the reading comes later through the workers' channel (`Ui::wake`), which marks what it changes
            ScriptAction::UsageReading(percent) => { self.usage.play_reading(f64::from(percent)); (0, 0) }
            ScriptAction::SettingsOpen => { self.open_settings(cx); (0, 0) }
            ScriptAction::SettingsEmpty => { self.empty_trash_now(cx); (0, 0) }
            ScriptAction::SettingsPrompt(k) => { self.script_settings_prompt(k, cx); (0, 0) }
            ScriptAction::Style(id) => { let before = cx.marked(); self.set_style(&id, cx); let after = cx.marked(); (usize::try_from(after.0 - before.0).unwrap_or(usize::MAX), after.1 - before.1) }
            ScriptAction::StyleNew(name) => { self.script_style_new(&name, cx); (0, 0) }
            ScriptAction::StylePalette(key) => { self.script_style_palette(&key, cx); (0, 0) }
            ScriptAction::StyleColor(key, value) => { self.script_style_color(&key, &value, cx); (0, 0) }
            ScriptAction::StyleReset(key) => { self.script_style_reset(&key, cx); (0, 0) }
            ScriptAction::Language(code) => { match crate::i18n::Lang::from_code(&code) { Some(lang) => self.set_language(lang, cx), None => eprintln!("script: no such language: {code}") } (0, 0) }
            ScriptAction::SettingsMemory(gb) => { self.script_settings_memory(gb, cx); (0, 0) }
            ScriptAction::RegistryAside => { self.ask_set_aside(cx); (0, 0) }
            // The question's second button: the question closes, the work starts (as `dialog_reacted` does for a click).
            ScriptAction::RegistryAsideConfirm => { if self.close_dialog(cx) { self.set_aside_now(cx); self.held_due(cx); } self.rebuild(cx) }
            ScriptAction::SettingsRestore => { self.list_trash_now(cx); (0, 0) }
            ScriptAction::SettingsRestorePick(n) => { self.restore_pick(n, cx); (0, 0) }
            ScriptAction::SettingsRestoreConfirm => { self.restore_trash_now(cx); (0, 0) }
            ScriptAction::SettingsCount(entries, bytes) => { self.script_trash_count(entries, bytes, cx); (0, 0) }
            ScriptAction::AccountMenu => if self.open_account_menu(cx.now()) { self.rebuild(cx) } else { (0, 0) },
            ScriptAction::Search(text) => self.script_search(&text, cx),
            ScriptAction::SearchPick(n) => self.script_search_pick(n, cx),
            ScriptAction::DelegatesToggle => { self.state.delegates_open = !self.state.delegates_open; self.marks_follow_model(); self.rebuild(cx) }
            ScriptAction::SearchDelegates => self.script_search_delegates(cx),
            ScriptAction::DragPinned(from, to) => self.script_drag(reorder::List::Pinned, from, to, cx),
            ScriptAction::DragOpen(from, to) => self.script_drag(reorder::List::Open, from, to, cx),
            ScriptAction::SessionsToggle => { self.state.sessions_open = !self.state.sessions_open; self.marks_follow_model(); self.rebuild(cx) }
            ScriptAction::OpenToggle => { self.state.open_folded = !self.state.open_folded; self.marks_follow_model(); self.rebuild(cx) }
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
                if self.term_keys() { for ev in text.chars().flat_map(key_events) { self.with_pane(cx, |pane, cx| pane.event(ev, cx)); } }
                (0, 0)
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use crate::app::{Content, Cx, Size};
    use super::super::{Ui, UiStats, model::Model};
    use super::{Schedule, ScriptAction, parse_script};
    #[test]
    fn an_escaped_semicolon_stays_inside_its_step() {
        let steps = parse_script(r"wait 5;type echo a\; echo b\n;wait 7").unwrap();
        assert_eq!(steps.len(), 3, "{steps:?}");
        assert!(matches!(&steps[1], ScriptAction::Type(text) if text == "echo a; echo b\n"), "{steps:?}");
        assert!(matches!(steps[2], ScriptAction::Wait(7)));
        assert!(matches!(parse_script(r"toast a\\;wait 1").unwrap().as_slice(), [ScriptAction::Toast(text)] if text == r"a\;wait 1"), "a backslash before the semicolon is the only escape");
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
    fn a_key_of_the_russian_layout_carries_the_latin_letter_of_its_physical_key() {
        let step = |combo: &str| match parse_script(&format!("key {combo}")).unwrap().remove(0) { ScriptAction::Key(step) => step, other => panic!("{other:?}") };
        let ru = step("ctrl+с");
        assert_eq!((ru.keysym, ru.base, ru.mods.ctrl, ru.text.clone()), ('с' as u32, 'c' as u32, true, None), "Cyrillic es is the key of Latin c");
        let en = step("ctrl+c");
        assert_eq!((en.keysym, en.base), ('c' as u32, 'c' as u32));
        assert_eq!(step("left").base, 0xff51, "a named key is its own base");
        // `mods`: the held modifiers alone, for a click with Ctrl down.
        let held = |text: &str| match parse_script(text).unwrap().remove(0) { ScriptAction::Mods(mods) => mods, other => panic!("{other:?}") };
        assert!(held("mods ctrl").ctrl && !held("mods ctrl").shift && held("mods ctrl+shift").shift);
        let none = held("mods none");
        assert!(!none.ctrl && !none.shift && !none.alt && !none.logo);
        assert!(parse_script("mods hyper").is_err());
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
}
