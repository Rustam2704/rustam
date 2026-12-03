use std::time::Instant;

use super::*;

/// Height = 20 × the number of text lines at the width.
fn lines(item: &Item, width: i32) -> i32 {
    let chars = item.text.chars().count() as i32;
    20 * ((chars + width - 1) / width).max(1)
}

fn mk(n: usize) -> Vec<Item> {
    (0..n)
        .map(|i| Item {
            id: i as u64,
            kind: 0,
            text: "x".repeat(10 + (i % 5) * 30).into(),
        })
        .collect()
}

fn pager(n: usize) -> Pager {
    let mut p = Pager::new(100, 4);
    p.set_width(50);
    p.set_items(mk(n));
    p
}

fn win(p: &mut Pager, viewport: i32, margin: i32) -> (Window, usize) {
    let mut calls = 0;
    let w = p.window(viewport, margin, &mut |it: &Item, w: i32| {
        calls += 1;
        lines(it, w)
    });
    (w, calls)
}

fn text_item(id: u64, text: &str) -> Item {
    Item {
        id,
        kind: 0,
        text: text.into(),
    }
}

fn contiguous(w: &Window, gap: i64) {
    for pair in w.items.windows(2) {
        assert_eq!(pair[1].index, pair[0].index + 1);
        assert_eq!(pair[1].y, pair[0].y + i64::from(pair[0].height) + gap);
    }
}

#[test]
fn window_at_start() {
    let mut p = pager(1000);
    let (w, calls) = win(&mut p, 400, 100);
    assert_eq!(w.offset, 0);
    assert_eq!(w.items[0].index, 0);
    assert_eq!(w.items[0].y, 0);
    assert_eq!(calls, w.items.len());
    assert!(w.items.last().unwrap().y < 500);
    contiguous(&w, 4);
    let measured: i64 = (0..calls).map(|i| i64::from(lines(p.item(i), 50))).sum();
    assert_eq!(w.total, measured + (1000 - calls as i64) * 100 + 999 * 4);
    assert_eq!(p.total(), w.total);
}

#[test]
fn window_in_middle_measures_only_window() {
    let mut p = pager(1000);
    p.scroll_by(20_000, 400);
    let (w, calls) = win(&mut p, 400, 100);
    assert!(calls >= w.items.len() && calls < 50, "calls = {calls}");
    contiguous(&w, 4);
    let (lo, hi) = (w.offset - 100, w.offset + 500);
    let first = w.items[0];
    let last = *w.items.last().unwrap();
    assert!(first.y + i64::from(first.height) > lo);
    assert!(last.y < hi);
    assert!(p.y_of(last.index + 1) >= hi);
}

#[test]
fn window_at_end() {
    let mut p = pager(1000);
    p.scroll_to_end(400);
    assert!(p.at_end(400));
    let (w, _) = win(&mut p, 400, 100);
    assert_eq!(w.items.last().unwrap().index, 999);
    assert_eq!(w.offset + 400, w.total);
    assert!(p.at_end(400));
}

#[test]
fn second_window_measures_nothing() {
    let mut p = pager(1000);
    p.scroll_by(5000, 400);
    let (first, _) = win(&mut p, 400, 100);
    let (second, calls) = win(&mut p, 400, 100);
    assert_eq!(calls, 0);
    assert_eq!(first, second);
}

#[test]
fn refining_above_anchor_does_not_move_visible_text() {
    let mut p = pager(1000);
    p.scroll_by(20_000, 400);
    let before = p.offset();
    let anchor = p.index_at(before).unwrap();
    let screen = p.y_of(anchor) - before;
    let (w, _) = win(&mut p, 400, 300);
    assert_ne!(w.offset, before, "the heights above the anchor should have shifted the offset");
    assert_eq!(p.y_of(anchor) - p.offset(), screen);
    assert!(w.items.iter().any(|it| it.index == anchor));
}

#[test]
fn set_width_remeasures_and_keeps_anchor() {
    let mut p = pager(1000);
    p.scroll_by(20_000, 400);
    let (wide, _) = win(&mut p, 400, 100);
    let anchor = p.index_at(p.offset()).unwrap();
    let screen = p.y_of(anchor) - p.offset();
    let old_height = wide.items.iter().find(|it| it.index == anchor).unwrap().height;

    p.set_width(25);
    let (narrow, calls) = win(&mut p, 400, 100);
    assert!(calls > 0);
    let new_height = narrow.items.iter().find(|it| it.index == anchor).unwrap().height;
    assert_eq!(new_height, lines(p.item(anchor), 25));
    assert!(new_height >= old_height);
    // The same fraction of the paragraph is above the view (its text is wrapped otherwise: px are not kept, the place in it is).
    assert_eq!(p.index_at(p.offset()), Some(anchor));
    assert!((p.offset() - p.y_of(anchor) - (-screen) * i64::from(new_height) / i64::from(old_height)).abs() <= 1);

    p.set_width(25);
    let (_, again) = win(&mut p, 400, 100);
    assert_eq!(again, 0);
}

#[test]
fn forget_heights_remeasures_at_the_same_width_and_keeps_anchor() {
    let mut p = pager(1000);
    p.scroll_by(20_000, 400);
    win(&mut p, 400, 100);
    let anchor = p.index_at(p.offset()).unwrap();
    let screen = p.y_of(anchor) - p.offset();

    p.forget_heights();
    let (_, calls) = win(&mut p, 400, 100);
    assert!(calls > 0);
    assert_eq!(p.y_of(anchor) - p.offset(), screen);

    let (_, again) = win(&mut p, 400, 100);
    assert_eq!(again, 0);
}

#[test]
fn new_metrics_keep_the_first_visible_paragraph_and_the_current_hit() {
    let mut p = pager(1000);
    p.search("x", false);
    p.scroll_by(20_000, 400);
    win(&mut p, 400, 100);
    let (anchor, _) = p.first_visible().unwrap();
    assert!(anchor > 0 && p.set_current_hit(7) && !p.set_current_hit(p.hits().len()));

    p.set_metrics(140, 6);
    assert_eq!(p.first_visible().map(|f| f.0), Some(anchor), "the same paragraph at the top");
    let (_, calls) = win(&mut p, 400, 100);
    assert!(calls > 0, "the heights are measured again");
    assert_eq!(p.first_visible().map(|f| f.0), Some(anchor));
    assert_eq!(p.current_hit(), Some(7), "the search and its hit stay");
}

#[test]
fn set_items_with_insert_at_front_keeps_anchor_and_heights() {
    let mut p = pager(1000);
    p.scroll_by(20_000, 400);
    win(&mut p, 400, 300);
    let anchor = p.index_at(p.offset()).unwrap();
    let id = p.item(anchor).id;
    let screen = p.y_of(anchor) - p.offset();

    let mut items: Vec<Item> = (0..10)
        .map(|i| text_item(100_000 + i, &"y".repeat(60)))
        .collect();
    items.extend(mk(1000));
    p.set_items(items);
    assert_eq!(p.item(anchor + 10).id, id);
    assert_eq!(p.y_of(anchor + 10) - p.offset(), screen);
    let (_, calls) = win(&mut p, 400, 300);
    assert_eq!(calls, 0, "the heights of the surviving paragraphs should be kept");
}

#[test]
fn set_items_without_anchor_uses_next_survivor() {
    let mut p = pager(1000);
    p.scroll_by(20_000, 400);
    win(&mut p, 400, 300);
    let anchor = p.index_at(p.offset()).unwrap();
    let next_screen = p.y_of(anchor + 1) - p.offset();
    let next_id = p.item(anchor + 1).id;

    let mut items = mk(1000);
    items.remove(anchor);
    p.set_items(items);
    assert_eq!(p.item(anchor).id, next_id);
    assert_eq!(p.y_of(anchor) - p.offset(), next_screen);
}

#[test]
fn append_sticks_to_end_only_when_at_end() {
    let mut p = pager(100);
    p.scroll_to_end(400);
    p.append(mk(20));
    assert_eq!(p.len(), 120);
    assert!(p.at_end(400));
    assert_eq!(p.offset(), p.total() - 400);

    let mut q = pager(100);
    q.scroll_by(1000, 400);
    let before = q.offset();
    q.append(mk(20));
    assert_eq!(q.offset(), before);
    assert!(!q.at_end(400));
}

#[test]
fn scroll_by_clamps() {
    let mut p = pager(100);
    p.scroll_by(-500, 400);
    assert_eq!(p.offset(), 0);
    p.scroll_by(i64::MAX / 2, 400);
    assert_eq!(p.offset(), p.total() - 400);
    p.scroll_by(-100, 400);
    assert_eq!(p.offset(), p.total() - 500);
    p.scroll_by(0, 1_000_000);
    assert_eq!(p.offset(), 0);
}

#[test]
fn fenwick_matches_naive_after_updates_and_pushes() {
    let mut p = pager(50);
    p.append(mk(37));
    win(&mut p, 300, 50);
    p.scroll_by(900, 300);
    win(&mut p, 300, 50);
    let mut y = 0;
    for i in 0..p.len() {
        assert_eq!(p.y_of(i), y);
        assert_eq!(p.index_at(y), Some(i));
        y += i64::from(p.height_of(i)) + 4;
    }
    assert_eq!(p.total(), y - 4);
}

#[test]
fn search_case_cyrillic_and_boundaries() {
    let mut p = Pager::new(50, 0);
    p.set_items(vec![
        text_item(1, "Привет Мир"),
        text_item(2, "привет привет ПРИВЕТ"),
        text_item(3, "naïve café Cafe"),
        text_item(4, "ничего"),
        text_item(5, "日本語 日本"),
        text_item(6, "İstanbul"),
    ]);
    assert_eq!(p.search("привет", false), 4);
    assert_eq!(p.hits_in(0).len(), 1);
    assert_eq!(p.hits_in(1).len(), 3);
    assert!(p.hits_in(3).is_empty());
    for h in p.hits() {
        let slice = p.item(h.item).text.get(h.start..h.end).expect("character boundaries");
        assert_eq!(slice.chars().count(), 6);
    }

    assert_eq!(p.search("привет", true), 2);
    assert!(p.hits().iter().all(|h| h.item == 1));
    assert_eq!(p.search("ПРИВЕТ", true), 1);

    assert_eq!(p.search("caf", false), 2);
    let texts: Vec<&str> = p
        .hits()
        .iter()
        .map(|h| &p.item(h.item).text[h.start..h.end])
        .collect();
    assert_eq!(texts, ["caf", "Caf"]);

    assert_eq!(p.search("日本", false), 2);
    assert_eq!((p.hits()[0].start, p.hits()[0].end), (0, 6));
    assert_eq!((p.hits()[1].start, p.hits()[1].end), (10, 16));

    assert_eq!(p.search("i", false), 1);
    let last = p.hits().last().unwrap();
    assert_eq!(&p.item(last.item).text[last.start..last.end], "İ");

    assert_eq!(p.search("", false), 0);
    assert!(p.hits().is_empty());
    assert_eq!(p.current_hit(), None);
}

fn needle_pager() -> Pager {
    let mut p = Pager::new(100, 10);
    let texts = ["a needle", "b", "c needle", "d", "e needle"];
    p.set_items(
        texts
            .iter()
            .enumerate()
            .map(|(i, t)| text_item(i as u64, t))
            .collect(),
    );
    p
}

#[test]
fn next_and_prev_hit_wrap_and_start_from_offset() {
    let mut p = needle_pager();
    assert_eq!(p.search("needle", false), 3);
    p.scroll_by(150, 100);
    assert_eq!(p.next_hit().unwrap().item, 2);
    assert_eq!(p.current_hit(), Some(1));
    assert_eq!(p.next_hit().unwrap().item, 4);
    assert_eq!(p.next_hit().unwrap().item, 0);
    assert_eq!(p.prev_hit().unwrap().item, 4);
    assert_eq!(p.prev_hit().unwrap().item, 2);

    p.search("needle", false);
    assert_eq!(p.prev_hit().unwrap().item, 0);

    p.search("needle", false);
    p.scroll_by(1000, 10);
    assert_eq!(p.next_hit().unwrap().item, 0, "below everything, wrapping around to the first");
    p.search("zzz", false);
    assert!(p.next_hit().is_none() && p.prev_hit().is_none());
}

#[test]
fn reveal_hit_makes_item_visible() {
    let mut p = pager(1000);
    let mut items = mk(1000);
    items[700].text = format!("{} needle", items[700].text).into();
    p.set_items(items);
    assert_eq!(p.search("needle", false), 1);
    let mut calls = 0;
    p.reveal_hit(0, 400, &mut |it: &Item, w: i32| {
        calls += 1;
        lines(it, w)
    });
    assert!(calls < 60, "calls = {calls}");
    assert_eq!(p.current_hit(), Some(0));
    let (w, _) = win(&mut p, 400, 100);
    let placed = w.items.iter().find(|it| it.index == 700).expect("the paragraph is visible");
    assert_eq!(placed.y - w.offset, 400 / 3);
}

#[test]
fn hits_recomputed_after_append_and_set_items() {
    let mut p = needle_pager();
    assert_eq!(p.search("needle", false), 3);
    p.next_hit();
    p.append(vec![text_item(10, "needle needle"), text_item(11, "none")]);
    assert_eq!(p.hits().len(), 5);
    assert_eq!(p.hits_in(5).len(), 2);
    assert_eq!(p.current_hit(), Some(0));

    p.set_items(vec![text_item(20, "needle"), text_item(21, "x")]);
    assert_eq!(p.hits().len(), 1);
    assert_eq!(p.current_hit(), None);
}

#[test]
fn empty_pager_is_all_zero() {
    let mut p = Pager::new(100, 4);
    assert!(p.is_empty());
    assert_eq!((p.len(), p.total(), p.offset()), (0, 0, 0));
    assert!(p.at_end(400));
    p.scroll_by(100, 400);
    p.scroll_to_end(400);
    let (w, calls) = win(&mut p, 400, 100);
    assert!(w.items.is_empty());
    assert_eq!((w.offset, w.total, calls), (0, 0, 0));
    assert_eq!(p.index_at(10), None);
    assert_eq!(p.search("x", false), 0);
    assert!(p.next_hit().is_none() && p.prev_hit().is_none());
    assert!(p.hits_in(3).is_empty());
    p.set_items(Vec::new());
    p.append(Vec::new());
    p.set_width(10);
}

#[test]
fn measure_100k() {
    let mut items = Vec::with_capacity(100_000);
    for i in 0..100_000usize {
        let mut text = format!("paragraph {i} ");
        while text.len() < 200 {
            text.push_str("lorem ipsum ");
        }
        text.truncate(200);
        if i % 10_000 == 7 {
            text.replace_range(20..27, "zyzzyva");
        }
        items.push(Item {
            id: i as u64,
            kind: 0,
            text: text.into(),
        });
    }
    let mut p = Pager::new(60, 8);
    p.set_width(80);

    let t = Instant::now();
    p.set_items(items);
    let set_items = t.elapsed();

    let t = Instant::now();
    let mut measured = 0usize;
    for _ in 0..1000 {
        p.scroll_by(3000, 900);
        let w = p.window(900, 300, &mut |it: &Item, w: i32| {
            measured += 1;
            lines(it, w)
        });
        assert!(!w.items.is_empty());
    }
    let windows = t.elapsed();

    let t = Instant::now();
    let found = p.search("zyzzyva", false);
    let search = t.elapsed();
    assert_eq!(found, 10);

    eprintln!(
        "pager 100k: set_items {set_items:?}; 1000 window {windows:?} ({measured} measurements); \
         search {search:?} ({found} hits)"
    );
}

/// Forty tall paragraphs (200 lines each): their estimates (100) are far below their heights, so a place deep inside one of them
/// is past the estimated end of the whole text until it is measured.
fn tall(n: usize) -> Pager {
    let mut p = Pager::new(100, 4);
    p.set_width(50);
    p.set_items((0..n).map(|i| text_item(i as u64, &"x".repeat(10_000 + i))).collect());
    p
}

#[test]
fn a_place_deep_inside_a_tall_paragraph_survives_forgotten_heights() {
    let mut p = tall(40);
    p.scroll_to_end(400);
    win(&mut p, 400, 100);
    p.scroll_by(-15_000, 400);
    win(&mut p, 400, 100);
    let (anchor, screen) = p.first_visible().unwrap();
    let before = p.y_of(anchor) - p.offset();
    assert!(anchor < 39 && screen < -500, "deep inside a paragraph: {anchor} {screen}");

    for width in [30, 80, 50] {
        p.set_width(width);
        win(&mut p, 400, 100);
        assert_eq!(p.first_visible().map(|f| f.0), Some(anchor), "width {width}: the same paragraph at the top");
        assert!(!p.at_end(400), "width {width}: not sent to the end");
    }
    // Back at the first width the same place, to a line.
    assert!((p.y_of(anchor) - p.offset() - before).abs() <= 20, "{} {before}", p.y_of(anchor) - p.offset());
    p.forget_heights();
    p.forget_heights();
    win(&mut p, 400, 100);
    assert_eq!(p.first_visible().map(|f| f.0), Some(anchor), "forgotten twice before the window");
}

#[test]
fn forgotten_heights_at_the_end_stay_at_the_end() {
    let mut p = tall(40);
    p.scroll_to_end(400);
    win(&mut p, 400, 100);
    p.set_width(30);
    win(&mut p, 400, 100);
    assert!(p.at_end(400));
    assert_eq!(p.offset(), p.total() - 400, "the last line is at the bottom of the view");
}

/// A few tall paragraphs (RU-82): their estimates add up to less than the view, so the end computed from the estimates is the start.
fn few_tall_at_end(viewport: i32) -> Pager {
    let mut p = Pager::new(20, 4);
    p.set_width(50);
    p.set_items((0..8).map(|i| text_item(i, "tall")).collect());
    p.window(viewport, 100, &mut |_: &Item, _: i32| 400);
    p.scroll_to_end(viewport);
    p.window(viewport, 100, &mut |_: &Item, _: i32| 400);
    assert!(p.at_end(viewport) && p.offset() > 0, "at the end before the change");
    p
}

/// A text that fits the view by its estimates (the end placed is 0) but not by its measures: the view sent to the end goes
/// to the measured end, and so does a view at the end that a paragraph is appended under.
#[test]
fn the_end_placed_by_estimates_is_the_measured_end_after_the_window() {
    let mut p = Pager::new(20, 4);
    p.set_width(50);
    p.set_items((0..5).map(|i| text_item(i, "tall")).collect());
    p.scroll_to_end(600);
    assert_eq!(p.offset(), 0, "five estimates fit the view");
    let w = p.window(600, 100, &mut |_: &Item, _: i32| 400);
    assert_eq!(w.offset, w.total - 600, "the measured end");
    assert_eq!(w.items.last().map(|it| it.index), Some(4));
    let mut short = Pager::new(20, 4);
    short.set_width(50);
    short.set_items(vec![text_item(0, "one")]);
    short.window(600, 100, &mut |_: &Item, _: i32| 100);
    short.append((1..4).map(|i| text_item(i, "tall")).collect());
    let w = short.window(600, 100, &mut |_: &Item, _: i32| 400);
    assert_eq!(w.offset, w.total - 600, "the appended paragraphs' measured end");
}

/// The paragraph at the top of the view gets a longer text (a folded message unfolded): the view stays as far into it as
/// it was, and does not jump to the start because the paragraph had only its estimate until the window measured it.
#[test]
fn a_paragraph_at_the_top_that_grows_keeps_the_view_inside_it() {
    let height = |it: &Item, _: i32| if it.text.len() > 10 { 2000 } else { 400 };
    let mut p = Pager::new(20, 4);
    p.set_width(50);
    let items = |last: &str| (0..4).map(|i| text_item(i, if i == 3 { last } else { "tall" })).collect::<Vec<_>>();
    p.set_items(items("folded"));
    p.scroll_to_end(600);
    p.window(600, 100, &mut |it: &Item, w: i32| height(it, w));
    let (top, inner) = p.first_visible().expect("a paragraph at the top");
    assert_eq!(top, 2, "the view at the end shows the end of paragraph 2 and paragraph 3");
    let into = -inner;
    p.set_items(items("unfolded, a much longer text"));
    let w = p.window(600, 100, &mut |it: &Item, w: i32| height(it, w));
    assert_eq!(w.offset, p.y_of(2) + into, "as far into paragraph 2 as before");
}

#[test]
fn a_short_conversation_at_its_end_stays_at_the_end_after_another_width() {
    let mut p = few_tall_at_end(600);
    p.set_width(70);
    let w = p.window(600, 100, &mut |_: &Item, _: i32| 400);
    assert!(p.at_end(600), "offset {} total {}", p.offset(), p.total());
    assert_eq!(w.offset, w.total - 600);
    assert_eq!(w.items.last().map(|it| it.index), Some(7), "the last paragraph is shown");
    assert!(w.items.iter().all(|it| it.height == 400), "what is shown is measured, not estimated");
}

#[test]
fn a_short_conversation_at_its_end_stays_at_the_end_after_another_scale() {
    let mut p = few_tall_at_end(600);
    p.set_metrics(26, 5);
    let w = p.window(600, 100, &mut |_: &Item, _: i32| 400);
    assert!(p.at_end(600), "offset {} total {}", p.offset(), p.total());
    assert_eq!(w.offset, w.total - 600);
    // A scroll after the change is the reader's: the end is not kept against it.
    p.set_width(90);
    p.scroll_by(i64::MIN / 2, 600);
    p.window(600, 100, &mut |_: &Item, _: i32| 400);
    assert_eq!(p.offset(), 0, "the scroll to the top was not undone by the kept end");
}

#[test]
fn a_view_at_the_end_stays_at_the_end_when_the_viewport_gets_lower_or_higher() {
    let mut p = pager(200);
    p.scroll_to_end(600);
    p.window(600, 100, &mut lines);
    assert!(p.at_end(600));
    // The composer grew by four lines: the text area is 100 px lower, and the last line is still at its bottom.
    let w = p.window(500, 100, &mut lines);
    assert!(p.at_end(500), "offset {} total {}", p.offset(), p.total());
    assert_eq!(w.offset, w.total - 500);
    assert_eq!(w.items.last().map(|it| it.index), Some(199), "the last paragraph is shown");
    // It shrank back: the end stays the end.
    p.window(600, 100, &mut lines);
    assert!(p.at_end(600));
    // A view the reader scrolled up stays where it is when the viewport changes.
    p.scroll_by(-1000, 600);
    p.window(600, 100, &mut lines);
    let before = p.offset();
    p.window(500, 100, &mut lines);
    assert_eq!(p.offset(), before, "a view off the end is not sent to the end");
}

#[test]
fn another_placing_of_the_view_takes_the_kept_place_away() {
    let mut p = tall(40);
    p.scroll_to_end(400);
    win(&mut p, 400, 100);
    p.scroll_by(-15_000, 400);
    win(&mut p, 400, 100);
    p.forget_heights();
    p.scroll_by(i64::MIN / 2, 400);
    assert_eq!(p.offset(), 0);
    win(&mut p, 400, 100);
    assert_eq!(p.offset(), 0, "the scroll to the top was not undone by the old place");
}

/// A height that comes late (a paragraph laid out off the window's thread, placed by an estimate until then) moves no text in
/// the view: a paragraph that starts above the view keeps its end and what follows in place, one that starts in the view keeps
/// its top and what is before it.
#[test]
fn a_height_refined_later_moves_no_text_in_the_view() {
    let mut p = pager(200);
    win(&mut p, 400, 100);
    p.scroll_by(5_000, 400);
    let (w, _) = win(&mut p, 400, 100);
    let shown: Vec<usize> = w.items.iter().map(|it| it.index).collect();
    let screen = |p: &Pager, i: usize| p.y_of(i) - p.offset();
    let (top, at) = p.first_visible().unwrap();
    assert!(at < 0, "the view begins inside paragraph {top}");
    // The paragraph that starts above the view is 300 px taller: its end and the paragraph after it stay on the screen.
    let after = screen(&p, top + 1);
    let end = screen(&p, top) + i64::from(p.heights[top].unwrap());
    p.refine(top, p.heights[top].unwrap() + 300);
    assert_eq!(screen(&p, top + 1), after);
    assert_eq!(screen(&p, top) + i64::from(p.heights[top].unwrap()), end);
    // One in the view is 200 px taller: what is before it stays, what follows it goes down.
    let inside = shown[shown.len() / 2];
    let (first, below) = (screen(&p, top + 1), screen(&p, inside + 1));
    p.refine(inside, p.heights[inside].unwrap() + 200);
    assert_eq!((screen(&p, top + 1), screen(&p, inside + 1)), (first, below + 200));
}

/// The top of the view in the gap under a short paragraph: a new list and forgotten heights keep it there. The place was
/// clamped to the end of the paragraph's text, and the text below jumped down by what of the gap was above the view.
#[test]
fn a_view_whose_top_is_in_the_gap_under_a_paragraph_stays_there() {
    let short = |_: &Item, _: i32| 13;
    let mut p = Pager::new(48, 14);
    p.set_width(50);
    p.set_items((0..40).map(|i| text_item(i, "short")).collect());
    p.window(100, 20, &mut |it: &Item, w: i32| short(it, w));
    // Paragraph 10's slot is 13 of text and 14 of gap: the top of the view 20 px into it is 7 px into the gap.
    p.scroll_by(p.y_of(10) + 20 - p.offset(), 100);
    let at = p.window(100, 20, &mut |it: &Item, w: i32| short(it, w)).offset;
    assert_eq!(at, p.y_of(10) + 20);
    p.set_items((0..50).map(|i| text_item(i, "short")).collect());
    let w = p.window(100, 20, &mut |it: &Item, w: i32| short(it, w));
    assert_eq!(w.offset, at, "a new list with more paragraphs at the end keeps the view");
    p.forget_heights();
    let w = p.window(100, 20, &mut |it: &Item, w: i32| short(it, w));
    assert_eq!(w.offset, p.y_of(10) + 20, "the heights measured again keep the view as far into the gap");
}
