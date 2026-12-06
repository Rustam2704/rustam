//! The account bar and the usage window, without a window on the screen, a network or a thread: a reading is
//! replaced by recording the request and feeding the result straight in.
use std::sync::Arc;
use std::time::{Duration, Instant};
use rustam_data::store::usage::{CLAUDE_WEEK, Pool};
use rustam_tree::{Key, Kind, Leaf, Node};
use crate::app::{Content, Cx, Size};
use crate::wl::input::{InputEvent, Modifiers};
use super::account::{self, Info};
use super::model::Model;
use super::usage::{self, Source};
use super::{ScriptAction, Ui, UiStats, parse_script};

fn pool(name: &str, short: &str, percent: f64, share: Option<f64>) -> Pool {
    Pool { name: name.into(), short: short.into(), used_percent: Some(percent), detail: format!("resets {short}"), resets_at: None, week_share: share }
}
/// A window that reads the real sources (so it asks for them), with nothing started: the requests are recorded.
fn rig() -> (Ui, Cx) {
    let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
    ui.usage.go_live(ui.places().clone());
    ui.account = account::Strip::default();
    let mut cx = Cx::default();
    ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
    (ui, cx)
}
fn texts(node: &Node, out: &mut Vec<String>) {
    if let Kind::Leaf(Leaf::Text(spec)) = &node.kind { out.push(spec.spans.iter().map(|s| s.text.as_str()).collect()); }
    for child in &node.children { texts(child, out); }
}
fn shown(ui: &Ui) -> Vec<String> { let mut out = Vec::new(); texts(&ui.root, &mut out); out }
fn has(ui: &Ui, what: &str) -> bool { shown(ui).iter().any(|t| t == what) }
fn find(node: &Node, key: Key) -> Option<&Node> { if node.key == key { Some(node) } else { node.children.iter().find_map(|c| find(c, key)) } }
fn click_at(ui: &mut Ui, cx: &mut Cx, x: f64, y: f64) {
    ui.event(InputEvent::PointerMove { x, y }, cx);
    ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: true }, cx);
    ui.event(InputEvent::PointerButton { x, y, button: 0x110, pressed: false }, cx);
}
fn click(ui: &mut Ui, cx: &mut Cx, key: Key) {
    let r = ui.laid.get(key).unwrap_or_else(|| panic!("{key:?} is not laid out")).rect;
    click_at(ui, cx, f64::from(r.x + r.w / 2), f64::from(r.y + r.h / 2));
}
fn key(keysym: u32, pressed: bool) -> InputEvent { InputEvent::Key { raw: keysym, keysym, unshifted: keysym, base: keysym, keypad: false, text: None, mods: Modifiers::default(), pressed, repeat: false } }
fn info() -> Info { Info { name: "Zed".into(), email: "zed@example.com".into(), plan: "Pro".into() } }
/// Every reading that was asked for comes back, at `at`.
fn settle(ui: &mut Ui, at: Instant) -> Vec<Source> {
    let asked = std::mem::take(&mut ui.usage.asked);
    for source in &asked { ui.usage.finish(*source, Ok(Vec::new()), at); }
    asked
}

#[test]
fn the_bar_says_account_until_the_read_comes_and_then_the_name_the_letter_and_the_plan() {
    let (mut ui, mut cx) = rig();
    assert!(!ui.account.asked, "nothing was asked yet: the window is not attached to a loop");
    assert_eq!(ui.laid.get(account::bar_key()).unwrap().rect.h, 48);
    assert!(has(&ui, "Account") && has(&ui, "A") && !has(&ui, "Pro"));
    assert!(ui.account.finish(Some(info())));
    ui.rebuild(&mut cx);
    assert!(has(&ui, "Zed") && has(&ui, "Z") && has(&ui, "Pro") && !has(&ui, "Account"));
    assert!(!ui.account.finish(None), "an account that was not found changes nothing");
    let mut plain = info(); plain.plan.clear();
    ui.account.finish(Some(plain));
    ui.rebuild(&mut cx);
    assert!(has(&ui, "Zed") && !has(&ui, "Pro"), "no plan, no plan line");
}
#[test]
fn the_account_is_asked_for_once() {
    let mut strip = account::Strip::default();
    assert!(!strip.asked);
    let places = std::sync::Arc::new(rustam_data::load::Places::under(std::path::Path::new("/nonexistent/rustam-test")));
    strip.ask(&places); strip.ask(&places);
    assert!(strip.asked);
    assert!(account::Strip::sample().asked, "the sample reads nothing");
}
#[test]
fn the_rail_keeps_only_the_plate() {
    let (mut ui, mut cx) = rig();
    ui.account.finish(Some(info()));
    ui.state.project_folded = true;
    ui.rebuild(&mut cx);
    let plate = ui.laid.get(account::bar_key()).unwrap().rect;
    assert_eq!((plate.w, plate.h), (40, 40));
    assert!(has(&ui, "Z") && !has(&ui, "Zed") && !has(&ui, "Pro"));
}
/// The rail's account area is one row as high as the full column's bar, at the bottom; the list has the rest of the
/// column, with a long list and with every section folded (a short one).
#[test]
fn the_rail_account_area_is_one_bar_high() {
    let (mut ui, mut cx) = rig();
    ui.account.finish(Some(info()));
    ui.state.project_folded = true;
    // The owner's window: 1,4 times, about 1000 by 720 points.
    for (collapsed, size, scale) in [([false; 4], (1405, 942), 120), ([true; 4], (1405, 942), 120), ([false; 4], (1400, 1008), 168), ([true; 4], (1400, 1008), 168)] {
        ui.state.collapsed = collapsed;
        ui.resize(Size { w: size.0, h: size.1 }, scale, &mut cx);
        ui.rebuild(&mut cx);
        let area = ui.laid.get(account::rail_key()).unwrap().rect;
        let list = ui.laid.get(super::view::PROJECT_SCROLL).unwrap().rect;
        let panel = ui.laid.get(Key::from_text("projects-panel")).unwrap().rect;
        assert_eq!(area.h, rustam_tree::logical_px(account::BAR, scale), "{collapsed:?} at {scale}");
        assert_eq!(area.bottom(), panel.bottom(), "the area is at the bottom");
        assert_eq!(list.bottom(), area.y, "the list goes down to it");
    }
}
/// The full bar's menu is a drop-up panel as wide as the bar: it stands on the bar with its head (the name, the e-mail,
/// the plan) at the top and "Quit" last; the bar is lit and its chevron turns while it is open.
#[test]
fn the_account_menu_is_a_drop_up_panel_as_wide_as_the_bar() {
    let (mut ui, mut cx) = rig();
    ui.account.finish(Some(info()));
    ui.rebuild(&mut cx);
    let chevron = |ui: &Ui| match &find(&ui.root, account::chevron_key()).expect("the chevron").kind {
        Kind::Leaf(Leaf::Image(spec)) => format!("{:?}", spec.source),
        other => panic!("{other:?}"),
    };
    assert!(chevron(&ui).contains("pan-up"), "closed: the chevron points up");
    click(&mut ui, &mut cx, account::bar_key());
    let bar = ui.laid.get(account::bar_key()).unwrap().rect;
    let (menu, panel) = (ui.laid.get(account::menu_key()).unwrap().rect, ui.laid.get(account::panel_key()).unwrap().rect);
    assert_eq!((menu.x, menu.bottom()), (bar.x, bar.y), "standing on the bar: {menu:?} {bar:?}");
    assert!(menu.w >= bar.w && menu.w <= bar.w + 30, "as wide as the bar or a little wider: {menu:?} {bar:?}");
    assert!(panel.x > bar.x && panel.bottom() < bar.y && panel.y >= 0, "the panel inside, a gap above the bar: {panel:?}");
    // In a wider column the menu is exactly as wide as the bar.
    ui.state.set_projects_column(super::columns::Column { width: 320.0, folded: false });
    ui.rebuild(&mut cx);
    let (bar, menu) = (ui.laid.get(account::bar_key()).unwrap().rect, ui.laid.get(account::menu_key()).unwrap().rect);
    assert_eq!((menu.x, menu.w), (bar.x, bar.w));
    let head = ui.laid.get(account::menu_key().child_text("head")).unwrap().rect;
    let (settings, quit) = (ui.laid.get(account::item_key(0)).unwrap().rect, ui.laid.get(account::item_key(2)).unwrap().rect);
    assert!(head.y < settings.y && settings.y < quit.y && quit.bottom() <= panel.bottom(), "the head at the top, Quit last");
    assert!(ui.laid.get(account::item_key(2).child_text("icon")).is_some(), "every item has its icon");
    assert!(chevron(&ui).contains("pan-down"), "open: the chevron points down");
    let lit = find(&ui.root, account::bar_key()).unwrap().style.fill.as_ref().unwrap().normal;
    assert_ne!(lit.a, 0, "the bar of the open menu is lit");
}
/// From the rail the same menu grows up from the rail's row, wider than the rail (over the column beside it), and stays
/// inside a short window.
#[test]
fn the_rail_menu_grows_up_from_its_row_and_stays_in_the_window() {
    let (mut ui, mut cx) = rig();
    ui.account.finish(Some(info()));
    ui.state.project_folded = true;
    ui.rebuild(&mut cx);
    click(&mut ui, &mut cx, account::bar_key());
    assert!(ui.account.open);
    let (row, menu) = (ui.laid.get(account::rail_key()).unwrap().rect, ui.laid.get(account::menu_key()).unwrap().rect);
    assert_eq!((menu.x, menu.bottom()), (row.x, row.y), "on the rail's row: {menu:?} {row:?}");
    assert!(menu.w > row.w, "wider than the rail");
    assert!(has(&ui, "zed@example.com") && ui.laid.get(account::item_key(2)).is_some(), "the same menu");
    click_at(&mut ui, &mut cx, 1300.0, 100.0);
    assert!(!ui.account.open, "a click outside closes it");
    click(&mut ui, &mut cx, account::bar_key());
    // A window lower than the bar's top and the menu together: the menu is moved down into it.
    ui.resize(Size { w: 900, h: 260 }, 120, &mut cx);
    let menu = ui.laid.get(account::menu_key()).unwrap().rect;
    assert!(menu.y >= 0 && menu.bottom() <= 260, "inside the window: {menu:?}");
    // Esc closes it (the click outside and the chosen item: `the_account_menu_opens_upward_and_only_quit_works`,
    // `header_menu.rs` tests).
    ui.event(key(0xff1b, true), &mut cx);
    assert!(!ui.account.open && ui.laid.get(account::menu_key()).is_none());
}
#[test]
fn opening_asks_for_the_sources_that_are_due_and_never_twice_at_once() {
    let (mut ui, _) = rig();
    let t0 = Instant::now();
    let after = |s: u64| t0 + Duration::from_secs(s);
    ui.usage.startup(t0);
    assert_eq!(std::mem::take(&mut ui.usage.asked), vec![Source::Codex, Source::Claude], "at the start the local file and the ring's Claude (the old hub's ring_refresh)");
    ui.usage.finish(Source::Codex, Ok(Vec::new()), t0);
    assert!(ui.usage.open_window(t0));
    assert_eq!(std::mem::take(&mut ui.usage.asked), Source::ALL.iter().copied().filter(|s| *s != Source::Claude).collect::<Vec<_>>(), "never read: every source; Claude's start reading still goes");
    ui.usage.close();
    assert!(ui.usage.open_window(t0));
    assert!(ui.usage.asked.is_empty(), "the first readings are still going: none goes twice");
    ui.usage.close();
    for source in Source::ALL { ui.usage.finish(source, Ok(Vec::new()), t0); }
    ui.usage.open_window(after(60));
    assert_eq!(settle(&mut ui, after(60)), vec![Source::Codex, Source::AgySecond, Source::AgyMain], "Claude is 60 s old, Flow too: not asked");
    ui.usage.close();
    ui.usage.open_window(after(121));
    assert_eq!(settle(&mut ui, after(121)), vec![Source::Claude, Source::Codex, Source::AgySecond, Source::AgyMain], "Claude is older than 120 s, Flow is not older than 600 s");
    ui.usage.close();
    ui.usage.open_window(after(601));
    assert_eq!(settle(&mut ui, after(601)), Source::ALL.to_vec(), "Flow is older than 600 s");
    assert!(!ui.usage.open_window(after(602)), "an open window is not opened again");
}
#[test]
fn a_source_has_a_section_once_it_answered_and_a_failed_source_shows_its_text() {
    let (mut ui, mut cx) = rig();
    ui.run_script(ScriptAction::UsageOpen, &mut cx);
    assert!(ui.usage.open && ui.laid.get(usage::popup_key()).is_some());
    // The old hub's `render`: no source has answered — one line, no sections, nothing "loading" (the footer says it).
    for title in ["Claude", "Codex", "Antigravity · second", "Antigravity · main", "Flow · second", "Flow · main"] { assert!(!has(&ui, title), "{title}"); }
    assert!(has(&ui, "Open to load usage") && has(&ui, "Refreshing…") && !has(&ui, "Loading…") && !has(&ui, "Not read yet"));
    let now = Instant::now();
    ui.usage.finish(Source::AgyMain, Err("agy: not signed in".into()), now);
    ui.usage.finish(Source::Claude, Ok(vec![pool("Claude — 5 hours", "5h", 30.0, None), pool(CLAUDE_WEEK, "Week", 41.0, None)]), now);
    ui.rebuild(&mut cx);
    assert!(has(&ui, "Claude") && has(&ui, "Antigravity · main") && !has(&ui, "Codex") && !has(&ui, "Open to load usage"), "the sources that answered");
    assert!(has(&ui, "agy: not signed in"), "the error text stands instead of rows");
    assert!(has(&ui, "5h") && has(&ui, "Week") && has(&ui, "41%") && !has(&ui, "resets Week"), "the reset column is not the detail");
    ui.usage.finish(Source::Claude, Err("429".into()), now);
    ui.rebuild(&mut cx);
    assert!(has(&ui, "Not updated — the last read failed: 429") && has(&ui, "Week"), "old rows stay, the failure is a line");
}
#[test]
fn the_ring_is_made_again_only_when_the_data_changes() {
    let (mut ui, _) = rig();
    let t0 = Instant::now();
    let week = |n: f64| vec![pool(CLAUDE_WEEK, "Week", n, None)];
    assert_eq!(ui.usage.picture.renders, 0, "no data: nothing is made until the ring is drawn");
    ui.usage.picture.pixmap(28); ui.usage.picture.pixmap(28);
    assert_eq!(ui.usage.picture.renders, 1);
    ui.usage.finish(Source::Claude, Ok(week(40.0)), t0);
    ui.usage.picture.pixmap(28); ui.usage.picture.pixmap(28);
    assert_eq!(ui.usage.picture.renders, 2, "new data: made once");
    ui.usage.finish(Source::Claude, Ok(week(40.0)), t0);
    ui.usage.finish(Source::Codex, Ok(vec![pool("Codex", "5h", 10.0, None)]), t0);
    ui.usage.picture.pixmap(28);
    assert_eq!(ui.usage.picture.renders, 2, "the same arcs, or another source: not made again");
    ui.usage.finish(Source::Claude, Ok(week(80.0)), t0);
    ui.usage.picture.pixmap(28);
    assert_eq!(ui.usage.picture.renders, 3);
    ui.usage.picture.pixmap(56);
    assert_eq!(ui.usage.picture.renders, 4, "another size on the screen");
}
/// RU-107 (the owner, 26.11: "the limit is sometimes grey and is updated only on hover"): a Claude reading that comes
/// with the pointer away from the ring (the first one at the start, the 5-minute one, the one of the window of limits)
/// marks the ring's rectangle in the rebuild that takes it, and the frame of those marks draws the ring from the new
/// arcs. Before, the leaf named the same asset whatever the arcs, the diff saw no change and nothing was marked.
#[test]
fn a_ring_reading_without_hover_marks_the_ring_and_its_frame_draws_the_new_arcs() {
    #[derive(Default)]
    struct Images(Vec<(rustam_tree::RectPx, rustam_tree::ImageSource)>);
    impl rustam_tree::Painter for Images {
        fn push_clip(&mut self, _: rustam_tree::RectPx, _: Option<f32>) {}
        fn pop_clip(&mut self) {}
        fn fill(&mut self, _: rustam_tree::RectPx, _: rustam_tree::Color, _: f32, _: f32) {}
        fn stroke(&mut self, _: rustam_tree::RectPx, _: &rustam_tree::Stroke, _: f32, _: f32) {}
        fn text(&mut self, _: rustam_tree::RectPx, _: &rustam_tree::TextSpec, _: f32) {}
        fn image(&mut self, rect: rustam_tree::RectPx, spec: &rustam_tree::ImageSpec, _: f32) { self.0.push((rect, spec.source.clone())); }
        fn anim(&mut self, _: rustam_tree::RectPx, _: &rustam_tree::AnimSpec, _: Key, _: f32) {}
        fn term(&mut self, _: rustam_tree::RectPx, _: &rustam_tree::TermSpec, _: rustam_tree::RectPx) {}
    }
    let (mut ui, mut cx) = rig();
    let bounds = crate::app::Rect::new(0, 0, 1405, 942);
    let ring = ui.laid.get(usage::ring_key().child_text("ring")).expect("the ring is laid out").rect;
    let red = |ui: &mut Ui| {
        let pixmap = ui.usage.picture.pixmap(ring.w as u32).unwrap();
        pixmap.pixels().iter().filter(|p| (p.red(), p.green(), p.blue(), p.alpha()) == (229, 72, 77, 255)).count()
    };
    assert_eq!(red(&mut ui), 0, "no reading yet: the track alone");
    cx.take_marks(bounds);
    let week = |n: f64| vec![pool(CLAUDE_WEEK, "Week", n, None)];
    for (n, percent) in [(1, 77.0), (2, 90.0)] {
        // what `Ui::wake` does with the reading the worker sent: `Usage::take` (here `finish`), then a rebuild
        assert!(ui.usage.finish(Source::Claude, Ok(week(percent)), cx.now()));
        ui.rebuild(&mut cx);
        assert_ne!(ui.state.tree.hover, Some(usage::ring_key()), "the pointer is not on the ring");
        let marks = cx.take_marks(bounds);
        let marked = marks.iter().any(|m| m.intersect(super::painter::app_rect(ring)) == super::painter::app_rect(ring));
        assert!(marked, "reading {n}: the ring's rectangle {ring:?} is marked ({marks:?})");
        let mut images = Images::default();
        let damage: Vec<_> = marks.into_iter().map(super::painter::tree_rect).collect();
        rustam_tree::paint(&ui.laid, &ui.root, &damage, &mut images);
        assert!(images.0.iter().any(|(rect, source)| *rect == ring && usage::is_ring(source) && *source == ui.usage.picture.source()), "reading {n}: the frame draws the ring of this reading");
        assert!(red(&mut ui) > 20, "reading {n}: the picture it draws has the red arc of the week");
    }
}
#[test]
fn the_arcs_run_clockwise_from_the_top_in_the_colour_of_their_level() {
    let pools = [pool(CLAUDE_WEEK, "Week", 60.0, None), pool("Claude — Fable", "Fable", 70.0, Some(20.0))];
    let arcs = usage::arcs_of(&pools);
    assert_eq!(arcs.len(), 2);
    assert_eq!(usage::arcs_of(&pools[..1]).len(), 1, "no model: one arc");
    assert!(usage::arcs_of(&[]).is_empty());
    let mut picture = usage::Picture::default();
    picture.set(arcs);
    let pixmap = picture.pixmap(28).unwrap();
    let at = |x, y| { let p = pixmap.pixel(x, y).unwrap(); (p.red(), p.green(), p.blue(), p.alpha()) };
    assert_eq!(at(16, 2), (242, 223, 153, 255), "just right of the top: the model's share, light yellow (70%: yellow lightened 45% towards white)");
    assert_eq!(at(2, 14), (42, 42, 42, 255), "left of the centre: the track");
    assert_eq!(at(14, 14).3, 0, "the middle is clear");
}
#[test]
fn esc_and_a_click_outside_close_the_window_and_no_key_reaches_the_terminal() {
    let (mut ui, mut cx) = rig();
    ui.give_keys(crate::ui::Holder::Terminal);
    click(&mut ui, &mut cx, usage::ring_key());
    assert!(ui.usage.open);
    let (ring, popup) = (ui.laid.get(usage::ring_key()).unwrap().rect, ui.laid.get(usage::popup_key()).unwrap().rect);
    assert!(popup.y >= ring.bottom() && popup.right() <= 1405, "the window is under the ring and inside the window");
    // A window combination goes through it and closes it, as the old hub's accelerators went through its popovers.
    ui.event(key(0xffc6, true), &mut cx); ui.event(key(0xffc6, false), &mut cx);
    assert!(ui.state.projects_hidden && !ui.usage.open && ui.swallowed.is_empty(), "F9 folds the panel and closes the window");
    ui.event(key(0xffc6, true), &mut cx); ui.event(key(0xffc6, false), &mut cx);
    click(&mut ui, &mut cx, usage::ring_key());
    assert!(ui.usage.open);
    ui.event(key(0x78, true), &mut cx); ui.event(key(0x78, false), &mut cx);
    ui.event(key(0xff1b, true), &mut cx);
    assert!(!ui.usage.open && ui.laid.get(usage::popup_key()).is_none());
    assert!(!cx.take_quit(), "Esc closed the window and did not quit");
    click(&mut ui, &mut cx, usage::ring_key());
    assert!(ui.usage.open);
    click_at(&mut ui, &mut cx, 1300.0, 900.0);
    assert!(!ui.usage.open && ui.laid.get(usage::popup_key()).is_none());
    ui.event(key(0xff1b, true), &mut cx);
    assert!(!cx.take_quit(), "with nothing open Esc does not close the hub (as in the old hub; Ctrl+Q does)");
}
#[test]
fn the_account_menu_opens_upward_and_only_quit_works() {
    let (mut ui, mut cx) = rig();
    ui.account.finish(Some(info()));
    ui.rebuild(&mut cx);
    click(&mut ui, &mut cx, account::bar_key());
    assert!(ui.account.open);
    let (bar, menu) = (ui.laid.get(account::bar_key()).unwrap().rect, ui.laid.get(account::menu_key()).unwrap().rect);
    assert!(menu.bottom() <= bar.y + 1 && menu.x == bar.x, "{menu:?} over {bar:?}");
    assert!(has(&ui, "Zed") && has(&ui, "zed@example.com") && has(&ui, "Pro") && has(&ui, "Settings…") && has(&ui, "Quit"));
    // "Quit" is the last item: Settings…, the separator, the line of the summaries and Quit (`header_menu.rs`).
    click(&mut ui, &mut cx, account::item_key(2));
    assert!(!ui.account.open && cx.take_quit());
}
#[test]
fn the_sample_window_asks_for_nothing_and_shows_a_made_up_account_and_two_limits() {
    let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
    let mut cx = Cx::default();
    ui.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
    assert!(has(&ui, "Sample User") && has(&ui, "Max") && has(&ui, "S"));
    ui.run_script(ScriptAction::UsageOpen, &mut cx);
    assert!(ui.usage.asked.is_empty());
    // "5h" is looked for in the popup only: the project list shows a project's time ("5h" ago).
    let mut popup = Vec::new();
    texts(find(&ui.root, usage::popup_key()).expect("the usage popup"), &mut popup);
    assert!(has(&ui, "Week") && has(&ui, "Fable") && has(&ui, "77%") && has(&ui, "89%") && !popup.iter().any(|t| t == "5h"), "Claude's week and Fable, no 5-hour window");
    assert!(has(&ui, "Antigravity · main") && has(&ui, "Claude+GPT Week") && has(&ui, "0%"));
    let places = ui.places().clone();
    ui.account.ask(&places);
    assert!(ui.account.asked);
}
#[test]
fn the_script_words_open_and_close_the_windows() {
    let list = parse_script("usage-open;usage-close;account-menu").unwrap();
    assert!(matches!(list[..], [ScriptAction::UsageOpen, ScriptAction::UsageClose, ScriptAction::AccountMenu]));
    let (mut ui, mut cx) = rig();
    ui.run_script(ScriptAction::UsageOpen, &mut cx);
    assert!(ui.usage.open && !ui.account.open);
    ui.run_script(ScriptAction::AccountMenu, &mut cx);
    assert!(!ui.usage.open && ui.account.open, "one at a time");
    ui.run_script(ScriptAction::UsageClose, &mut cx);
    assert!(!ui.account.open);
}
#[test]
fn refresh_reads_every_source_even_fresh_ones_once_at_a_time_and_a_failure_keeps_the_numbers() {
    use chrono::{Local, TimeZone};
    assert!(matches!(parse_script("usage-refresh").unwrap()[..], [ScriptAction::UsageRefresh]));
    assert!(matches!(parse_script("usage-reading 30").unwrap()[..], [ScriptAction::UsageReading(30)]));
    let (mut ui, mut cx) = rig();
    let t0 = Instant::now();
    ui.usage.set_clock(t0, Local.with_ymd_and_hms(2026, 11, 18, 14, 5, 0).unwrap());
    ui.run_script(ScriptAction::UsageOpen, &mut cx);
    assert!(has(&ui, "Refreshing…") && has(&ui, "Refresh"), "the footer while the first readings go");
    for source in std::mem::take(&mut ui.usage.asked) {
        let pools = if source == Source::Claude { vec![pool(CLAUDE_WEEK, "Week", 41.0, None)] } else { Vec::new() };
        ui.usage.finish(source, Ok(pools), t0);
    }
    ui.rebuild(&mut cx);
    assert!(has(&ui, "Updated 14:05") && !has(&ui, "Refreshing…"), "the time the last reading came back");
    // every reading is a few seconds old: opening would read none of Claude and Flow, Refresh reads them all
    click(&mut ui, &mut cx, usage::refresh_key());
    assert_eq!(std::mem::take(&mut ui.usage.asked), Source::ALL.to_vec(), "Refresh does not look at the age");
    assert!(has(&ui, "Refreshing…") && has(&ui, "41%"), "the old numbers stay while the new ones are read");
    click(&mut ui, &mut cx, usage::refresh_key());
    ui.run_script(ScriptAction::UsageRefresh, &mut cx);
    assert!(ui.usage.asked.is_empty(), "a second click while reading starts nothing");
    let later = t0 + Duration::from_secs(150);
    ui.usage.finish(Source::Claude, Err("HTTP 429".into()), later);
    for source in &Source::ALL[1..] { ui.usage.finish(*source, Ok(Vec::new()), later); }
    ui.rebuild(&mut cx);
    assert!(has(&ui, "41%") && has(&ui, "Not updated — the last read failed: HTTP 429"), "the failure under the old numbers");
    assert!(has(&ui, "Updated 14:07"));
    click(&mut ui, &mut cx, usage::refresh_key());
    assert_eq!(std::mem::take(&mut ui.usage.asked), Source::ALL.to_vec(), "all came back: Refresh works again");
}
#[test]
fn a_disabled_limit_says_off_and_flow_is_one_line_and_the_sample_reads_nothing() {
    let (mut ui, mut cx) = rig();
    ui.run_script(ScriptAction::UsageOpen, &mut cx);
    let t0 = Instant::now();
    let bare = |name: &str, short: &str, detail: &str| Pool { name: name.into(), short: short.into(), used_percent: None, detail: detail.into(), resets_at: None, week_share: None };
    ui.usage.finish(Source::Codex, Ok(vec![pool("Codex — 5 hours", "5h", 10.0, None), bare("Codex — week", "Week", "disabled")]), t0);
    ui.usage.finish(Source::FlowMain, Ok(vec![bare("Flow — credits", "1,250 credits", "")]), t0);
    ui.rebuild(&mut cx);
    assert!(has(&ui, "10%") && has(&ui, "off"), "a disabled limit has no bar, it says off");
    let flow = Key::from_text("usage-section").child_number(5);
    let (title, credits) = (ui.laid.get(flow.child_text("title")).unwrap().rect, ui.laid.get(flow.child_text("credits")).unwrap().rect);
    assert!(has(&ui, "1,250 credits") && credits.y == title.y && credits.x > title.x, "the credits stand right in the title line");
    assert!(ui.laid.get(flow.child_number(0)).is_none(), "Flow has no rows");
    let mut sample = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
    sample.resize(Size { w: 1405, h: 942 }, 120, &mut cx);
    sample.run_script(ScriptAction::UsageOpen, &mut cx);
    assert!(has(&sample, "Not updated yet"));
    click(&mut sample, &mut cx, usage::refresh_key());
    assert!(sample.usage.asked.is_empty(), "the sample reads nothing");
}
#[test]
fn a_failed_reading_does_not_count_as_fresh_and_claude_is_asked_again_at_the_next_opening() {
    let (mut ui, _) = rig();
    let t0 = Instant::now();
    let after = |s: u64| t0 + Duration::from_secs(s);
    let claude_asked = |ui: &mut Ui| std::mem::take(&mut ui.usage.asked).contains(&Source::Claude);
    ui.usage.open_window(t0);
    for source in Source::ALL { ui.usage.finish(source, if source == Source::Claude { Err("HTTP 429".into()) } else { Ok(Vec::new()) }, t0); }
    ui.usage.asked.clear();
    ui.usage.close();
    ui.usage.open_window(after(10));
    assert!(claude_asked(&mut ui), "a 429 is no reading: the next opening asks again, as the old hub's `claude_at`");
    ui.usage.finish(Source::Claude, Ok(vec![pool(CLAUDE_WEEK, "Week", 40.0, None)]), after(20));
    for source in [Source::Codex, Source::AgySecond, Source::AgyMain] { ui.usage.finish(source, Ok(Vec::new()), after(20)); }
    ui.usage.close();
    ui.usage.open_window(after(30));
    assert!(!claude_asked(&mut ui), "a good reading 10 s old is kept");
    for source in [Source::Codex, Source::AgySecond, Source::AgyMain] { ui.usage.finish(source, Ok(Vec::new()), after(30)); }
    ui.usage.close();
    ui.usage.open_window(after(200));
    assert!(claude_asked(&mut ui));
    ui.usage.finish(Source::Claude, Err("HTTP 429".into()), after(201));
    for source in [Source::Codex, Source::AgySecond, Source::AgyMain] { ui.usage.finish(source, Ok(Vec::new()), after(201)); }
    ui.usage.close();
    ui.usage.open_window(after(210));
    assert!(claude_asked(&mut ui), "the failure at 201 s left the good reading of 20 s as the last one");
}
#[test]
fn the_reset_column_is_the_time_of_the_reset_and_a_sections_line_stands_under_its_title() {
    let (mut ui, mut cx) = rig();
    ui.run_script(ScriptAction::UsageOpen, &mut cx);
    let now = chrono::Local::now();
    let soon = now + chrono::Duration::minutes(90);
    let later = now + chrono::Duration::days(3);
    let mut five = pool("Claude — 5 hours", "5h", 20.0, None);
    five.resets_at = Some(soon);
    let mut week = pool(CLAUDE_WEEK, "Week", 40.0, None);
    week.resets_at = Some(later);
    ui.usage.finish(Source::Claude, Ok(vec![five, week]), Instant::now());
    ui.usage.finish(Source::Codex, Err("codex: no session file".into()), Instant::now());
    ui.rebuild(&mut cx);
    assert!(has(&ui, &soon.format("%H:%M").to_string()) && has(&ui, &later.format("%a").to_string()), "HH:MM within a day, else the day: {:?}", shown(&ui));
    assert!(!has(&ui, "resets 5h") && !has(&ui, "resets Week"), "not the detail");
    let codex = Key::from_text("usage-section").child_number(1);
    let title = ui.laid.get(codex.child_text("title")).unwrap().rect;
    // The text of the line is drawn in its content box (inside its own padding).
    let line = ui.laid.get(codex.child_text("note")).unwrap().inner;
    assert_eq!(line.x, title.x, "the error line begins where the title of its section does");
    assert!(line.y > title.y);
}
#[test]
fn the_open_window_rewrites_a_reset_label_at_the_exact_moment_it_reads_otherwise() {
    let (mut ui, mut cx) = rig();
    let t0 = Instant::now();
    let wall = chrono::Local::now();
    ui.usage.set_clock(t0, wall);
    let mut week = pool(CLAUDE_WEEK, "Week", 40.0, None);
    // a day and ten minutes away: the weekday now, `HH:MM` from ten minutes on
    let at = wall + chrono::Duration::hours(24) + chrono::Duration::minutes(10);
    week.resets_at = Some(at);
    ui.usage.finish(Source::Claude, Ok(vec![week]), t0);
    assert!(ui.usage.due().is_none(), "a closed window holds no time");
    assert!(ui.usage.open_window(t0));
    ui.rebuild(&mut cx);
    let (day, time) = (at.format("%a").to_string(), at.format("%H:%M").to_string());
    assert!(has(&ui, &day) && !has(&ui, &time), "{:?}", shown(&ui));
    let due = t0 + Duration::from_secs(600) + Duration::from_nanos(1);
    assert_eq!((ui.usage.due(), ui.due()), (Some(due), Some(due)), "the one exact moment, handed to the loop's slot");
    ui.timer(due - Duration::from_nanos(1), &mut cx);
    assert!(has(&ui, &day), "nothing before its time");
    ui.timer(due, &mut cx);
    assert!(has(&ui, &time) && !has(&ui, &day), "the label changed while the window is open: {:?}", shown(&ui));
    // RU-105 (2): the next moment is the reset itself; when it passes the window reads Claude again instead of keeping
    // a reset that is over.
    let reset = t0 + Duration::from_secs(24 * 3600 + 600);
    assert_eq!(ui.usage.due(), Some(reset), "the reset is the next exact moment");
    let asked = ui.usage.asked.len();
    ui.timer(reset - Duration::from_nanos(1), &mut cx);
    assert_eq!(ui.usage.asked.len(), asked, "nothing read before the reset");
    ui.timer(reset, &mut cx);
    assert_eq!(ui.usage.asked[asked..], [Source::Claude], "the reset passed: Claude is read again at once");
    ui.usage.finish(Source::Claude, Ok(vec![pool(CLAUDE_WEEK, "Week", 0.0, None)]), reset);
    assert!(ui.usage.due().is_none_or(|due| due > reset), "a passed reset asks no time again");
    ui.usage.close();
    let mut week = pool(CLAUDE_WEEK, "Week", 40.0, None);
    week.resets_at = Some(at);
    ui.usage.finish(Source::Claude, Ok(vec![week]), t0);
    ui.usage.open_window(t0);
    assert_eq!(ui.usage.due(), Some(due), "opened again: the time is taken from what is shown");
    ui.usage.close();
    assert!(ui.usage.due().is_none());
}
#[test]
fn the_ring_reads_claude_every_five_minutes_on_one_time_of_its_own() {
    let (mut ui, mut cx) = rig();
    let five = Duration::from_secs(300);
    ui.initial(&mut cx);
    let due = ui.usage.due().expect("set when the window starts");
    assert_eq!(due, cx.now() + five, "counted from the start's pass");
    assert_eq!(ui.due(), Some(due), "handed to the loop's one slot");
    ui.timer(due - Duration::from_millis(1), &mut cx);
    assert!(ui.usage.asked.is_empty(), "nothing before its time");
    assert_eq!(ui.due(), Some(due), "asked for again");
    ui.timer(due, &mut cx);
    assert_eq!(ui.usage.asked, [Source::Claude], "the time came: Claude is read, nothing else");
    assert_eq!((ui.usage.due(), ui.due()), (Some(due + five), Some(due + five)), "and the time is set again");
    // Its reading still goes: the next time does not ask a second one, and is set again.
    ui.timer(due + five, &mut cx);
    assert_eq!(ui.usage.asked, [Source::Claude]);
    assert_eq!(ui.usage.due(), Some(due + 2 * five));
    ui.usage.finish(Source::Claude, Ok(vec![pool(CLAUDE_WEEK, "Week", 40.0, None)]), due + five);
    ui.timer(due + 2 * five, &mut cx);
    assert_eq!(ui.usage.asked, [Source::Claude, Source::Claude], "a fresh reading does not hold it back (the old hub's tick ignores the age)");
}
#[test]
fn the_sample_window_sets_no_ring_time() {
    let mut ui = Ui::new(Model::sample(), Arc::new(UiStats::default()), Arc::default(), Vec::new());
    let mut cx = Cx::default();
    ui.initial(&mut cx);
    assert!(ui.usage.due().is_none() && ui.due().is_none());
}
#[test]
fn every_row_of_a_limit_carries_its_tooltip() {
    let (mut ui, mut cx) = rig();
    ui.run_script(ScriptAction::UsageOpen, &mut cx);
    let mut off = pool("Codex — week", "Week", 0.0, None);
    (off.used_percent, off.detail) = (None, "disabled".into());
    ui.usage.finish(Source::Codex, Ok(vec![pool("Codex — 5 hours", "5h", 40.0, None), off]), Instant::now());
    ui.rebuild(&mut cx);
    let rows = Key::from_text("usage-section").child_number(Source::ALL.iter().position(|s| *s == Source::Codex).unwrap() as u64);
    for (k, part, tip) in [(0, "percent", "Codex — 5 hours\nresets 5h · 60% remaining"), (0, "short", "Codex — 5 hours\nresets 5h · 60% remaining"), (1, "off", "Codex — week\ndisabled")] {
        let r = ui.laid.get(rows.child_number(k).child_text(part)).unwrap_or_else(|| panic!("{part} is laid out")).rect;
        let under = rustam_tree::tooltip_at(&ui.laid, rustam_tree::Point { x: r.x + r.w / 2, y: r.y + r.h / 2 }).map(|(_, t)| t);
        assert_eq!(under.as_deref(), Some(tip), "row {k}, {part}");
    }
}
