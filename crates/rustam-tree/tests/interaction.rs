use rustam_tree::*;
use std::time::{Duration, Instant};

struct MeasureStub;
impl Measure for MeasureStub {
    fn text(&self, _: &TextSpec, _: Option<i32>, _: u32) -> SizePx {
        SizePx { w: 100, h: 10 }
    }
    fn image(&self, _: &ImageSpec, _: u32) -> SizePx {
        SizePx { w: 10, h: 10 }
    }
}
fn fixed(node: &mut Node, w: f32, h: f32) {
    node.size.w.rule = SizeRule::Fixed(w);
    node.size.h.rule = SizeRule::Fixed(h);
}
fn row(key: u64, text: &str) -> Node {
    let mut node = Node::new(
        Key::from_number(key),
        Kind::Leaf(Leaf::Text(TextSpec {
            spans: vec![Span {
                text: text.into(),
                color: Color::default(),
                size: 12.0,
                weight: 400,
                italic: false,
                image: None,
            }],
            ..TextSpec::default()
        })),
    );
    fixed(&mut node, 100.0, 10.0);
    node
}
fn list(count: u64) -> Node {
    let mut root = Node::new(Key::from_number(99999), Kind::Col);
    root.children = (0..count).map(|i| row(i, &i.to_string())).collect();
    root
}
fn laid(root: &Node) -> Laid {
    layout(
        root,
        SizePx { w: 100, h: 2000 },
        120,
        &MeasureStub,
        &ScrollOffsets::default(),
    )
}
#[test]
fn same_tree_has_no_damage_and_one_text_change_is_one_row() {
    let old = list(200);
    let a = laid(&old);
    assert!(diff(&a, &laid(&old)).is_empty());
    let mut new = old;
    new.children[100] = row(100, "changed");
    assert_eq!(
        diff(&a, &laid(&new)),
        vec![RectPx {
            x: 0,
            y: 1000,
            w: 100,
            h: 10
        }]
    );
}
#[test]
fn inserted_row_damages_tail() {
    let old = list(200);
    let a = laid(&old);
    let mut new = old;
    new.children.insert(100, row(200, "inserted"));
    let dirty = diff(&a, &laid(&new));
    assert_eq!(
        dirty,
        vec![RectPx {
            x: 0,
            y: 1000,
            w: 100,
            h: 1000
        }]
    );
}
#[test]
fn hover_without_distinct_fill_has_no_damage() {
    let mut root = row(1, "a");
    root.behave.hover = true;
    root.style.fill = Some(Fills {
        normal: Color {
            r: 1,
            ..Color::default()
        },
        hover: None,
        pressed: None,
        disabled: None,
        selected: None,
    });
    let mut state = TreeState::default();
    let a = layout_with_state(&root, SizePx { w: 100, h: 10 }, 120, &MeasureStub, &state);
    let out = state.pointer_move(&a, Point { x: 1, y: 1 });
    assert!(!out.changed);
    let b = layout_with_state(&root, SizePx { w: 100, h: 10 }, 120, &MeasureStub, &state);
    assert!(diff(&a, &b).is_empty());
}
#[test]
fn hover_with_fill_damages_node() {
    let mut root = row(1, "a");
    root.behave.hover = true;
    root.style.fill = Some(Fills {
        normal: Color::default(),
        hover: Some(Color {
            r: 9,
            ..Color::default()
        }),
        pressed: None,
        disabled: None,
        selected: None,
    });
    let mut state = TreeState::default();
    let a = layout_with_state(&root, SizePx { w: 100, h: 10 }, 120, &MeasureStub, &state);
    assert!(state.pointer_move(&a, Point { x: 1, y: 1 }).changed);
    let b = layout_with_state(&root, SizePx { w: 100, h: 10 }, 120, &MeasureStub, &state);
    assert_eq!(
        diff(&a, &b),
        vec![RectPx {
            x: 0,
            y: 0,
            w: 100,
            h: 10
        }]
    );
}
#[test]
fn merge_respects_area_limit() {
    let mut a = list(2);
    fixed(&mut a.children[0], 10.0, 10.0);
    fixed(&mut a.children[1], 10.0, 10.0);
    a.children[0].style.fill = Some(Fills {
        normal: Color::default(),
        hover: None,
        pressed: None,
        disabled: None,
        selected: None,
    });
    let old = laid(&a);
    a.children[0].style.fill.as_mut().unwrap().normal.r = 1;
    a.children[1].style.fill = a.children[0].style.fill.clone();
    assert_eq!(diff(&old, &laid(&a)).len(), 1);
}
#[test]
fn touching_l_shape_stays_separate_above_25_percent() {
    let mut root = Node::new(Key(500), Kind::Stack);
    for (key, point, w, h) in [
        (1, Point { x: 0, y: 0 }, 10.0, 40.0),
        (2, Point { x: 10, y: 40 }, 40.0, 10.0),
    ] {
        let mut child = row(key, "x");
        fixed(&mut child, w, h);
        child.overlay = Some(Overlay {
            anchor: Anchor::Point(point),
            min_width_of_anchor: false,
            prefer: Side::Below,
            modal: false,
        });
        root.children.push(child);
    }
    let old = layout(
        &root,
        SizePx { w: 100, h: 100 },
        120,
        &MeasureStub,
        &ScrollOffsets::default(),
    );
    for child in &mut root.children {
        child.style.fill = Some(Fills {
            normal: Color {
                r: 3,
                ..Color::default()
            },
            hover: None,
            pressed: None,
            disabled: None,
            selected: None,
        });
    }
    let new = layout(
        &root,
        SizePx { w: 100, h: 100 },
        120,
        &MeasureStub,
        &ScrollOffsets::default(),
    );
    assert_eq!(diff(&old, &new).len(), 2);
}
#[derive(Default)]
struct CountPaint {
    events: Vec<String>,
}
impl Painter for CountPaint {
    fn push_clip(&mut self, _: RectPx, _: Option<f32>) {}
    fn pop_clip(&mut self) {}
    fn fill(&mut self, r: RectPx, _: Color, _: f32, _: f32) {
        self.events.push(format!("fill:{}", r.y));
    }
    fn stroke(&mut self, _: RectPx, _: &Stroke, _: f32, _: f32) {}
    fn text(&mut self, r: RectPx, _: &TextSpec, _: f32) {
        self.events.push(format!("text:{}", r.y));
    }
    fn image(&mut self, _: RectPx, _: &ImageSpec, _: f32) {}
    fn anim(&mut self, _: RectPx, _: &AnimSpec, _: Key) {}
    fn term(&mut self, _: RectPx, _: &TermSpec, _: RectPx) {}
}
#[test]
fn paint_only_intersections_in_order_and_background() {
    let mut root = list(3);
    root.style.fill = Some(Fills {
        normal: Color {
            a: 255,
            ..Color::default()
        },
        hover: None,
        pressed: None,
        disabled: None,
        selected: None,
    });
    root.children[1].style.opacity = 0.5;
    let mut painter = CountPaint::default();
    paint(
        &laid(&root),
        &root,
        &[RectPx {
            x: 0,
            y: 10,
            w: 100,
            h: 10,
        }],
        &mut painter,
    );
    assert_eq!(painter.events, vec!["fill:0", "text:10"]);
}
#[test]
fn hit_clips_scrolls_and_modal() {
    let mut root = Node::new(Key(100), Kind::Stack);
    let mut clip = Node::new(Key(1), Kind::Clip);
    fixed(&mut clip, 100.0, 50.0);
    let mut scroll = Node::new(
        Key(2),
        Kind::Scroll(ScrollSpec {
            axis: ScrollAxis::Vertical,
            external: false,
            bar: false,
        }),
    );
    fixed(&mut scroll, 100.0, 50.0);
    scroll.children.push(list(10));
    clip.children.push(scroll);
    root.children.push(clip);
    let mut offsets = ScrollOffsets::default();
    offsets.insert(Key(2), Offset { x: 0, y: 20 });
    let base = layout(
        &root,
        SizePx { w: 100, h: 100 },
        120,
        &MeasureStub,
        &offsets,
    );
    assert!(hit(&base, Point { x: 1, y: 1 }).contains(&Key(2)));
    let mut modal = row(999, "modal");
    fixed(&mut modal, 30.0, 10.0);
    modal.overlay = Some(Overlay {
        anchor: Anchor::Point(Point { x: 0, y: 0 }),
        min_width_of_anchor: false,
        prefer: Side::Below,
        modal: true,
    });
    root.children.push(modal);
    let overlay = layout(
        &root,
        SizePx { w: 100, h: 100 },
        120,
        &MeasureStub,
        &offsets,
    );
    assert!(hit(&overlay, Point { x: 90, y: 90 }).is_empty());
}
#[test]
fn click_release_elsewhere_and_drag_threshold() {
    let mut root = list(2);
    for child in &mut root.children {
        child.behave.click = true;
        child.behave.drag = true;
    }
    let a = laid(&root);
    let mut state = TreeState::default();
    state.button(
        &a,
        true,
        Point { x: 1, y: 1 },
        Button::Primary,
        Duration::ZERO,
    );
    assert!(state
        .button(
            &a,
            false,
            Point { x: 1, y: 11 },
            Button::Primary,
            Duration::from_millis(10)
        )
        .actions
        .is_empty());
    state.button(
        &a,
        true,
        Point { x: 1, y: 1 },
        Button::Primary,
        Duration::ZERO,
    );
    assert!(state
        .pointer_move(&a, Point { x: 5, y: 1 })
        .actions
        .is_empty());
    assert!(matches!(
        state
            .pointer_move(&a, Point { x: 6, y: 1 })
            .actions
            .as_slice(),
        [Action::DragStart(_, _)]
    ));
    assert!(matches!(
        state
            .button(
                &a,
                false,
                Point { x: 1, y: 11 },
                Button::Primary,
                Duration::ZERO
            )
            .actions
            .as_slice(),
        [Action::DragEnd(_)]
    ));
}
#[test]
fn wheel_bubbles_and_reconcile_focus() {
    let mut root = Node::new(
        Key(100),
        Kind::Scroll(ScrollSpec {
            axis: ScrollAxis::Vertical,
            external: false,
            bar: false,
        }),
    );
    let mut inner = Node::new(
        Key(101),
        Kind::Scroll(ScrollSpec {
            axis: ScrollAxis::Vertical,
            external: false,
            bar: false,
        }),
    );
    fixed(&mut inner, 100.0, 50.0);
    inner.children.push(list(10));
    let mut content = Node::new(Key(102), Kind::Col);
    content.children.push(inner);
    let mut spacer = row(999, "spacer");
    fixed(&mut spacer, 100.0, 100.0);
    content.children.push(spacer);
    root.children.push(content);
    let a = layout(
        &root,
        SizePx { w: 100, h: 50 },
        120,
        &MeasureStub,
        &ScrollOffsets::default(),
    );
    let mut state = TreeState::default();
    state.scroll.insert(Key(101), Offset { x: 0, y: 50 });
    // The inner scroll is at its boundary; an outer scroll is attempted.
    let out = state.wheel(&a, Point { x: 1, y: 1 }, 0, 10);
    assert!(matches!(
        out.actions.as_slice(),
        [Action::Scrolled(Key(100), _)]
    ));
    state.focus = Some(Key(999));
    state.set_focus_fallback(Key(100));
    reconcile(&mut state, &a);
    assert_eq!(state.focus, Some(Key(100)));
}
#[test]
fn focus_stays_in_modal() {
    let mut root = Node::new(Key(100), Kind::Stack);
    let mut normal = row(1, "normal");
    normal.behave.tab_stop = true;
    root.children.push(normal);
    let mut modal = Node::new(Key(2), Kind::Col);
    modal.overlay = Some(Overlay {
        anchor: Anchor::Point(Point { x: 0, y: 0 }),
        min_width_of_anchor: false,
        prefer: Side::Below,
        modal: true,
    });
    for i in 3..5 {
        let mut child = row(i, "item");
        child.behave.tab_stop = true;
        modal.children.push(child);
    }
    root.children.push(modal);
    let a = laid(&root);
    let mut state = TreeState::default();
    state.focus_next(&a);
    assert_eq!(state.focus, Some(Key::from_number(3)));
    state.focus_next(&a);
    assert_eq!(state.focus, Some(Key::from_number(4)));
    state.focus_next(&a);
    assert_eq!(state.focus, Some(Key::from_number(3)));
}
#[test]
fn modal_open_damages_window_and_dismisses_outside() {
    let mut root = Node::new(Key(100), Kind::Stack);
    root.children.push(row(1, "background"));
    let old = layout(
        &root,
        SizePx { w: 100, h: 100 },
        120,
        &MeasureStub,
        &ScrollOffsets::default(),
    );
    let mut modal = row(2, "dialog");
    modal.overlay = Some(Overlay {
        anchor: Anchor::Point(Point { x: 0, y: 0 }),
        min_width_of_anchor: false,
        prefer: Side::Below,
        modal: true,
    });
    root.children.push(modal);
    let new = layout(
        &root,
        SizePx { w: 100, h: 100 },
        120,
        &MeasureStub,
        &ScrollOffsets::default(),
    );
    assert_eq!(
        diff(&old, &new),
        vec![RectPx {
            x: 0,
            y: 0,
            w: 100,
            h: 100
        }]
    );
    let mut state = TreeState::default();
    assert_eq!(
        state
            .button(
                &new,
                true,
                Point { x: 90, y: 90 },
                Button::Primary,
                Duration::ZERO
            )
            .actions,
        vec![Action::DismissOverlay(Key::from_number(2))]
    );
}
#[test]
fn animation_rects_only_include_running_visible_items() {
    let mut root = Node::new(Key(100), Kind::Col);
    for (key, running) in [(1, true), (2, false)] {
        let mut child = Node::new(
            Key(key),
            Kind::Leaf(Leaf::Anim(AnimSpec {
                asset: 7,
                running,
                fps: 30,
            })),
        );
        fixed(&mut child, 10.0, 10.0);
        root.children.push(child);
    }
    let a = layout(
        &root,
        SizePx { w: 10, h: 20 },
        120,
        &MeasureStub,
        &ScrollOffsets::default(),
    );
    assert_eq!(
        anim_rects(&a),
        vec![(
            Key(1),
            7,
            RectPx {
                x: 0,
                y: 0,
                w: 10,
                h: 10
            },
            30
        )]
    );
}
#[test]
fn key_route_bubbles_and_double_click_uses_supplied_time() {
    let mut root = list(1);
    root.children[0].behave.click = true;
    let a = laid(&root);
    let mut state = TreeState::default();
    state.focus = Some(Key::from_number(0));
    assert_eq!(
        state.key(&a, KeyInput::Other(42)).key_route,
        vec![Key::from_number(0), root.key]
    );
    for ms in [0, 100] {
        let now = Duration::from_millis(ms);
        state.button(&a, true, Point { x: 1, y: 1 }, Button::Primary, now);
        let out = state.button(&a, false, Point { x: 1, y: 1 }, Button::Primary, now);
        if ms == 100 {
            assert_eq!(out.actions, vec![Action::DoubleClick(Key::from_number(0))]);
        }
    }
}
#[test]
#[ignore = "performance: run in release"]
fn pointer_move_1000_rows_20000_times() {
    let root = list(1000);
    let a = layout(
        &root,
        SizePx { w: 100, h: 10000 },
        120,
        &MeasureStub,
        &ScrollOffsets::default(),
    );
    let mut state = TreeState::default();
    let start = Instant::now();
    for i in 0..20000 {
        let out = state.pointer_move(&a, Point { x: 1, y: i % 10000 });
        assert!(!out.changed);
    }
    let elapsed = start.elapsed();
    println!("pointer_move_20k_ms={:.3}", elapsed.as_secs_f64() * 1000.0);
    assert!(elapsed < Duration::from_millis(20));
}
