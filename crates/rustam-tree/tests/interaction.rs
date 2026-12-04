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
                family: None,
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
/// A dimmed button (disabled, no hover, no click) inside a row with a tooltip of its own: the pointer over the button
/// shows the button's tooltip (it says why it does nothing), a press does nothing, and the button is not hovered.
#[test]
fn a_disabled_node_shows_its_tooltip_but_takes_no_press() {
    let mut root = Node::new(Key::from_number(10), Kind::Row);
    fixed(&mut root, 100.0, 10.0);
    root.behave.tooltip = Some("the row".into());
    let mut button = row(11, "b");
    fixed(&mut button, 20.0, 10.0);
    button.behave = Behave { disabled: true, click: false, hover: false, tooltip: Some("why it is off".into()), ..Behave::default() };
    root.children.push(button);
    let mut state = TreeState::default();
    let a = layout_with_state(&root, SizePx { w: 100, h: 10 }, 120, &MeasureStub, &state);
    let out = state.pointer_move(&a, Point { x: 5, y: 5 });
    assert_eq!(out.tooltip, Some((Key::from_number(11), "why it is off".into())));
    assert_eq!(state.hover, None);
    let now = Duration::from_secs(1);
    assert!(state.button(&a, true, Point { x: 5, y: 5 }, Button::Primary, now).actions.is_empty());
    assert!(state.button(&a, false, Point { x: 5, y: 5 }, Button::Primary, now).actions.is_empty());
    // Beside the button the row's own tooltip.
    assert_eq!(state.pointer_move(&a, Point { x: 50, y: 5 }).tooltip, Some((Key::from_number(10), "the row".into())));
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
    fn image(&mut self, _: RectPx, _: &ImageSpec, o: f32) {
        self.events.push(format!("image:{o}"));
    }
    fn anim(&mut self, _: RectPx, _: &AnimSpec, _: Key, o: f32) {
        self.events.push(format!("anim:{o}"));
    }
    fn term(&mut self, _: RectPx, _: &TermSpec, d: RectPx) {
        self.events.push(format!("term:{},{} {}x{}", d.x, d.y, d.w, d.h));
    }
}
/// A damage the terminal covers whole is drawn by the terminal alone: the window's ground under it is not filled first (a
/// terminal's every frame was drawn twice, 3.12). A damage that reaches out of it still gets the ground, and what lies over
/// the terminal (a toast) is still drawn over it.
#[test]
fn a_damage_inside_a_terminal_is_not_filled_under_it() {
    let ground = Fills { normal: Color { a: 255, ..Color::default() }, hover: None, pressed: None, disabled: None, selected: None };
    let mut root = Node::new(Key::from_number(1), Kind::Col);
    root.style.fill = Some(ground.clone());
    fixed(&mut root, 100.0, 100.0);
    let mut term = Node::new(Key::from_number(2), Kind::Leaf(Leaf::Term(TermSpec { id: 7 })));
    fixed(&mut term, 100.0, 60.0);
    let mut toast = Node::new(Key::from_number(3), Kind::Row);
    toast.style.fill = Some(ground);
    fixed(&mut toast, 100.0, 40.0);
    root.children = vec![term, toast];
    let laid = laid(&root);
    let mut painter = CountPaint::default();
    paint(&laid, &root, &[RectPx { x: 0, y: 10, w: 100, h: 20 }], &mut painter);
    assert_eq!(painter.events, vec!["term:0,10 100x20"], "inside the terminal: the terminal only");
    let mut painter = CountPaint::default();
    paint(&laid, &root, &[RectPx { x: 0, y: 50, w: 100, h: 20 }], &mut painter);
    assert_eq!(painter.events, vec!["fill:0", "term:0,50 100x10", "fill:60"], "out of it: the ground, the terminal, what follows");
}
/// A film is drawn at its own opacity times its ancestors', as a picture is: a dimmed button dims its spinner.
#[test]
fn a_film_is_drawn_at_the_opacity_of_its_node_and_ancestors_like_a_picture() {
    let mut button = Node::new(Key::from_number(1), Kind::Row);
    button.style.opacity = 0.5;
    let mut film = Node::new(Key::from_number(2), Kind::Leaf(Leaf::Anim(AnimSpec { asset: 1, running: true, fps: 15 })));
    film.size.w.rule = SizeRule::Fixed(10.0);
    film.size.h.rule = SizeRule::Fixed(10.0);
    film.style.opacity = 0.8;
    let mut picture = Node::new(Key::from_number(3), Kind::Leaf(Leaf::Image(ImageSpec { source: ImageSource::Raster(1), tint: None, round: false })));
    picture.size.w.rule = SizeRule::Fixed(10.0);
    picture.size.h.rule = SizeRule::Fixed(10.0);
    picture.style.opacity = 0.8;
    button.children = vec![film, picture];
    let mut painter = CountPaint::default();
    paint(&laid(&button), &button, &[RectPx { x: 0, y: 0, w: 100, h: 100 }], &mut painter);
    assert_eq!(painter.events, vec!["anim:0.4", "image:0.4"]);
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
/// Where a padded text and a padded picture are drawn: in the content box, shifted by the padding, while the node keeps
/// its whole rectangle (and a change of padding alone marks the node).
#[test]
fn a_padded_text_is_drawn_inside_its_padding() {
    #[derive(Default)]
    struct At {
        text: Vec<RectPx>,
        image: Vec<RectPx>,
        clips: Vec<RectPx>,
    }
    impl Painter for At {
        fn push_clip(&mut self, r: RectPx, _: Option<f32>) {
            self.clips.push(r);
        }
        fn pop_clip(&mut self) {}
        fn fill(&mut self, _: RectPx, _: Color, _: f32, _: f32) {}
        fn stroke(&mut self, _: RectPx, _: &Stroke, _: f32, _: f32) {}
        fn text(&mut self, r: RectPx, _: &TextSpec, _: f32) {
            self.text.push(r);
        }
        fn image(&mut self, r: RectPx, _: &ImageSpec, _: f32) {
            self.image.push(r);
        }
        fn anim(&mut self, _: RectPx, _: &AnimSpec, _: Key, _: f32) {}
        fn term(&mut self, _: RectPx, _: &TermSpec, _: RectPx) {}
    }
    let mut root = Node::new(Key::from_number(1), Kind::Col);
    root.flex.align = Align::Start;
    let mut text = row(2, "t");
    text.size.w.rule = SizeRule::Content;
    text.size.h.rule = SizeRule::Content;
    text.style.padding = Edges { left: 10.0, top: 4.0, right: 6.0, bottom: 2.0 };
    let mut picture = Node::new(
        Key::from_number(3),
        Kind::Leaf(Leaf::Image(ImageSpec { source: ImageSource::Raster(1), tint: None, round: false })),
    );
    picture.style.padding = Edges { left: 3.0, top: 5.0, right: 0.0, bottom: 0.0 };
    root.children = vec![text.clone(), picture];
    let a = laid(&root);
    let item = a.get(Key::from_number(2)).unwrap();
    assert_eq!(item.rect, RectPx { x: 0, y: 0, w: 116, h: 16 });
    assert_eq!(item.inner, RectPx { x: 10, y: 4, w: 100, h: 10 });
    let mut painter = At::default();
    paint(&a, &root, &[RectPx { x: 0, y: 0, w: 100, h: 2000 }], &mut painter);
    assert_eq!(painter.text, vec![RectPx { x: 10, y: 4, w: 100, h: 10 }]);
    assert!(painter.clips.contains(&item.rect), "the text is cut at its own edge, not at the content box");
    assert_eq!(painter.image, vec![RectPx { x: 3, y: 21, w: 10, h: 10 }]);
    // The same rectangle with another padding: the node is marked.
    root.children[0].style.padding.left = 2.0;
    root.children[0].style.padding.right = 14.0;
    let b = laid(&root);
    assert_eq!(b.get(Key::from_number(2)).unwrap().rect, item.rect);
    assert!(!diff(&a, &b).is_empty());
}
/// The tooltip at a point is the one `pointer_move` reports there, a dimmed node's included.
#[test]
fn tooltip_at_is_what_the_pointer_move_says() {
    let mut root = Node::new(Key::from_number(10), Kind::Row);
    fixed(&mut root, 100.0, 10.0);
    let mut button = row(11, "b");
    fixed(&mut button, 20.0, 10.0);
    button.behave = Behave { disabled: true, tooltip: Some("why it is off".into()), ..Behave::default() };
    root.children.push(button);
    let mut state = TreeState::default();
    let a = layout_with_state(&root, SizePx { w: 100, h: 10 }, 120, &MeasureStub, &state);
    for p in [Point { x: 5, y: 5 }, Point { x: 50, y: 5 }] {
        assert_eq!(tooltip_at(&a, p), state.pointer_move(&a, p).tooltip);
    }
    assert_eq!(tooltip_at(&a, Point { x: 5, y: 5 }), Some((Key::from_number(11), "why it is off".into())));
    assert_eq!(tooltip_at(&a, Point { x: 50, y: 5 }), None);
}
/// An overlay anchored to a rectangle goes below it, and above it when it does not fit below.
#[test]
fn an_overlay_at_a_rectangle_flips_above_it() {
    for (y, expect) in [(10, 30), (85, 75)] {
        let mut root = Node::new(Key(500), Kind::Stack);
        let mut tip = row(1, "x");
        fixed(&mut tip, 10.0, 10.0);
        tip.overlay = Some(Overlay {
            anchor: Anchor::Rect(RectPx { x: 95, y, w: 1, h: 20 }),
            min_width_of_anchor: false,
            prefer: Side::Below,
            modal: false,
        });
        root.children.push(tip);
        let laid = layout(&root, SizePx { w: 100, h: 100 }, 120, &MeasureStub, &ScrollOffsets::default());
        let rect = laid.get(Key::from_number(1)).unwrap().rect;
        assert_eq!((rect.x, rect.y), (90, expect), "anchor y {y}");
    }
}
/// A plate that takes no pointer over a row: the search under the pointer looks through the plate and its text.
#[test]
fn an_overlay_that_takes_no_pointer_is_looked_through() {
    let mut root = Node::new(Key(500), Kind::Stack);
    let mut under = row(1, "under");
    fixed(&mut under, 100.0, 100.0);
    root.children.push(under);
    let mut plate = row(2, "plate");
    fixed(&mut plate, 40.0, 20.0);
    plate.behave.no_pointer = true;
    plate.overlay = Some(Overlay { anchor: Anchor::Point(Point { x: 10, y: 10 }), min_width_of_anchor: false, prefer: Side::Below, modal: false });
    root.children.push(plate);
    let laid = layout(&root, SizePx { w: 100, h: 100 }, 120, &MeasureStub, &ScrollOffsets::default());
    let chain = hit(&laid, Point { x: 12, y: 12 });
    assert!(laid.get(Key::from_number(2)).is_some() && !chain.contains(&Key::from_number(2)), "{chain:?}");
    assert_eq!(chain.first(), Some(&Key::from_number(1)), "the row below takes it");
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
        [Action::DragStart(_, _), Action::DragMove(Point { x: 6, y: 1 })]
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
/// The move that leaves the threshold is the drag's first move too: a drag of one move is not lost.
#[test]
fn the_first_move_past_the_threshold_starts_the_drag_and_moves_it() {
    let mut root = list(1);
    root.children[0].behave.drag = true;
    let a = laid(&root);
    let mut state = TreeState::default();
    state.button(&a, true, Point { x: 1, y: 1 }, Button::Primary, Duration::ZERO);
    let far = Point { x: 21, y: 1 };
    let out = state.pointer_move(&a, far);
    assert!(
        matches!(out.actions.as_slice(), [Action::DragStart(_, Point { x: 1, y: 1 }), Action::DragMove(p)] if *p == far),
        "{:?}",
        out.actions
    );
    // the next move is a move only
    let next = state.pointer_move(&a, Point { x: 30, y: 1 });
    assert!(matches!(next.actions.as_slice(), [Action::DragMove(Point { x: 30, y: 1 })]));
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
/// A dot half under the edge of a scrolling list: its whole rectangle (the film keeps its shape, the clip cuts it); a
/// dot wholly outside is not there.
#[test]
fn an_animation_cut_by_a_scroll_keeps_its_whole_rectangle() {
    let mut root = Node::new(Key(100), Kind::Col);
    let mut scroll = Node::new(
        Key(50),
        Kind::Scroll(ScrollSpec {
            axis: ScrollAxis::Vertical,
            external: false,
            bar: false,
        }),
    );
    fixed(&mut scroll, 10.0, 25.0);
    let mut col = Node::new(Key(60), Kind::Col);
    for key in 1..=4 {
        let mut child = Node::new(
            Key(key),
            Kind::Leaf(Leaf::Anim(AnimSpec {
                asset: 7,
                running: true,
                fps: 30,
            })),
        );
        fixed(&mut child, 10.0, 10.0);
        col.children.push(child);
    }
    scroll.children.push(col);
    root.children.push(scroll);
    let a = layout(
        &root,
        SizePx { w: 10, h: 40 },
        120,
        &MeasureStub,
        &ScrollOffsets::default(),
    );
    let rects: Vec<(Key, RectPx)> = anim_rects(&a).into_iter().map(|(k, _, r, _)| (k, r)).collect();
    assert_eq!(
        rects,
        vec![
            (Key(1), RectPx { x: 0, y: 0, w: 10, h: 10 }),
            (Key(2), RectPx { x: 0, y: 10, w: 10, h: 10 }),
            (Key(3), RectPx { x: 0, y: 20, w: 10, h: 10 }),
        ],
        "the third is 5 px on the screen and keeps its 10 × 10; the fourth is off the list"
    );
}
#[test]
fn activate_clicks_the_shown_focus_only() {
    let mut root = list(3);
    for (i, child) in root.children.iter_mut().enumerate() {
        child.behave.click = true;
        child.behave.tab_stop = true;
        child.behave.disabled = i == 2;
    }
    let a = laid(&root);
    let mut state = TreeState::default();
    assert!(state.key(&a, KeyInput::Activate).actions.is_empty(), "no focus");
    state.focus_next(&a);
    assert_eq!(state.key(&a, KeyInput::Activate).actions, vec![Action::Click(Key::from_number(0))]);
    state.focus_visible = false;
    assert!(state.key(&a, KeyInput::Activate).actions.is_empty(), "a focus not shown");
    state.focus = Some(Key::from_number(2));
    state.focus_visible = true;
    assert!(state.key(&a, KeyInput::Activate).actions.is_empty(), "a dimmed node");
}
#[test]
fn the_walk_that_reaches_a_field_clicks_it() {
    let mut root = list(2);
    for child in &mut root.children {
        child.behave.click = true;
        child.behave.tab_stop = true;
    }
    root.children[1].behave.takes_keys = true;
    let a = laid(&root);
    let mut state = TreeState::default();
    assert!(state.focus_next(&a).actions.is_empty(), "a plain stop is only focused");
    assert_eq!(state.focus_next(&a).actions, vec![Action::Click(Key::from_number(1))], "a field takes the keyboard");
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
/// A scroll of `rows` ten-high rows with a bar, filling a 100x400 root; its bar is GTK's thin overlay widget at x 89..100
/// (4 + 3 + 4), its trough y 9..391 (9 from both ends), its slider at least 160 long.
fn barred(rows: u64, offset: i32) -> (Node, Laid) {
    let mut root = Node::new(Key(100), Kind::Stack);
    let mut scroll = Node::new(Key(2), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: true }));
    fixed(&mut scroll, 100.0, 400.0);
    scroll.children.push(list(rows));
    root.children.push(scroll);
    let mut offsets = ScrollOffsets::default();
    offsets.insert(Key(2), Offset { x: 0, y: offset });
    let laid = layout(&root, SizePx { w: 100, h: 400 }, 120, &MeasureStub, &offsets);
    (root, laid)
}
fn scrolled(out: &Outcome) -> Vec<(Key, Offset)> {
    out.actions.iter().filter_map(|a| if let Action::Scrolled(k, o) = a { Some((*k, *o)) } else { None }).collect()
}
#[test]
fn dragging_the_scroll_thumb_moves_the_content_in_proportion_and_stays_inside_the_limits() {
    // 160 rows: content 1600, viewport 400, trough 382, thumb 160 (its least; 382 x 400 / 1600 is 95), travel 222, range 1200.
    let (_, a) = barred(160, 0);
    let thumb = a.items.iter().find(|i| i.kind_tag == KindTag::ScrollThumb).unwrap().rect;
    assert_eq!((thumb.x, thumb.w, thumb.y, thumb.h), (89, 11, 9, 160));
    let mut state = TreeState::default();
    let down = state.button(&a, true, Point { x: 97, y: 14 }, Button::Primary, Duration::ZERO);
    assert!(down.actions.is_empty() && state.pressed.is_none(), "the press is the thumb's, not the row's");
    // The pointer took the thumb at 5 from its top: at 125 the thumb starts at 120, 111 of the 222 travel, half of the 1200 range.
    let moved = state.pointer_move(&a, Point { x: 3, y: 125 });
    assert_eq!(scrolled(&moved), vec![(Key(2), Offset { x: 0, y: 600 })], "the pointer may leave the bar sideways");
    assert!(moved.changed);
    assert_eq!(state.scroll[&Key(2)], Offset { x: 0, y: 600 });
    let moved = state.pointer_move(&a, Point { x: 97, y: 900 });
    assert_eq!(state.scroll[&Key(2)], Offset { x: 0, y: 1200 }, "the bottom limit");
    assert_eq!(scrolled(&moved), vec![(Key(2), Offset { x: 0, y: 600 })]);
    state.pointer_move(&a, Point { x: 97, y: -900 });
    assert_eq!(state.scroll[&Key(2)], Offset { x: 0, y: 0 }, "the top limit");
    state.pointer_move(&a, Point { x: 97, y: 125 });
    let up = state.button(&a, false, Point { x: 97, y: 125 }, Button::Primary, Duration::ZERO);
    assert!(up.actions.is_empty(), "no click on the row or the thumb");
    let before = state.scroll[&Key(2)];
    let after = state.pointer_move(&a, Point { x: 97, y: 160 });
    assert!(scrolled(&after).is_empty() && state.scroll[&Key(2)] == before, "released: moving scrolls nothing");
}
#[test]
fn leaving_the_window_lets_go_of_the_scroll_thumb() {
    let (_, a) = barred(160, 0);
    let mut state = TreeState::default();
    state.button(&a, true, Point { x: 97, y: 14 }, Button::Primary, Duration::ZERO);
    state.pointer_leave(&a);
    assert!(scrolled(&state.pointer_move(&a, Point { x: 97, y: 40 })).is_empty());
}
#[test]
fn a_press_on_the_scroll_track_scrolls_a_page_towards_it_and_the_row_under_it_gets_nothing() {
    // the page is the view (400), not the trough (382)
    let (_, a) = barred(160, 0);
    let mut state = TreeState::default();
    let below = state.button(&a, true, Point { x: 97, y: 300 }, Button::Primary, Duration::ZERO);
    assert_eq!(scrolled(&below), vec![(Key(2), Offset { x: 0, y: 400 })], "a viewport down");
    assert!(state.pressed.is_none());
    assert!(scrolled(&state.pointer_move(&a, Point { x: 97, y: 20 })).is_empty(), "a track press holds nothing");
    state.button(&a, false, Point { x: 97, y: 300 }, Button::Primary, Duration::ZERO);
    // at 800 the thumb is at 9 + 148 = 157..317
    let (_, b) = barred(160, 800);
    let mut state = TreeState::default();
    state.scroll.insert(Key(2), Offset { x: 0, y: 800 });
    let above = state.button(&b, true, Point { x: 97, y: 12 }, Button::Primary, Duration::ZERO);
    assert_eq!(scrolled(&above), vec![(Key(2), Offset { x: 0, y: -400 })], "a viewport up");
    assert_eq!(state.scroll[&Key(2)], Offset { x: 0, y: 400 });
    state.scroll.insert(Key(2), Offset { x: 0, y: 1100 });
    state.button(&b, false, Point { x: 97, y: 12 }, Button::Primary, Duration::ZERO);
    // at 1100 the thumb is at 9 + 203 = 212..372
    let (_, c) = barred(160, 1100);
    let end = state.button(&c, true, Point { x: 97, y: 385 }, Button::Primary, Duration::ZERO);
    assert_eq!(scrolled(&end), vec![(Key(2), Offset { x: 0, y: 100 })], "stops at the end");
}
const LIT: Color = Color { r: 9, g: 0, b: 0, a: 255 };
/// A row lit when the pointer is over it (its hover fill differs from its normal one).
fn lit_row(key: u64) -> Node {
    let mut node = row(key, &key.to_string());
    node.behave.hover = true;
    node.style.fill = Some(Fills { normal: Color::default(), hover: Some(LIT), pressed: None, disabled: None, selected: None });
    node
}
fn laid_with(root: &Node, state: &TreeState) -> Laid {
    layout_with_state(root, SizePx { w: 100, h: 50 }, 120, &MeasureStub, state)
}
/// A node that comes under a pointer standing still (a toast, a menu) is lit by the layout that brought it, before any
/// move; the pointer gone from the window lights nothing in the next layout.
#[test]
fn a_node_that_comes_under_a_still_pointer_is_lit_at_once() {
    let mut root = Node::new(Key(500), Kind::Col);
    fixed(&mut root, 100.0, 50.0);
    let mut state = TreeState::default();
    let empty = laid_with(&root, &state);
    let _ = state.pointer_move(&empty, Point { x: 5, y: 5 });
    assert_eq!(state.hover, None);
    root.children.push(lit_row(7));
    let shown = laid_with(&root, &state);
    assert_eq!(shown.get(Key::from_number(7)).and_then(|i| i.fill), Some(LIT), "lit in the layout that brought it");
    assert!(!diff(&empty, &shown).is_empty());
    reconcile(&mut state, &shown);
    assert_eq!(state.hover, Some(Key::from_number(7)));
    // The pointer leaves: the next layout lights nothing, though the row is still where the pointer was.
    let _ = state.pointer_leave(&shown);
    let after = laid_with(&root, &state);
    assert_eq!(after.get(Key::from_number(7)).and_then(|i| i.fill), Some(Color::default()));
    reconcile(&mut state, &after);
    assert_eq!(state.hover, None);
}
/// A wheel step under a still pointer: the row the step brought under the pointer is lit, the one it took away is not.
#[test]
fn the_row_a_wheel_step_brings_under_the_pointer_is_lit() {
    let mut root = Node::new(Key(100), Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: false }));
    fixed(&mut root, 100.0, 50.0);
    let mut rows = Node::new(Key(101), Kind::Col);
    rows.children = (0..20).map(lit_row).collect();
    root.children.push(rows);
    let mut state = TreeState::default();
    let first = laid_with(&root, &state);
    let _ = state.pointer_move(&first, Point { x: 5, y: 15 });
    let moved = laid_with(&root, &state);
    reconcile(&mut state, &moved);
    assert_eq!(state.hover, Some(Key::from_number(1)));
    assert!(state.wheel(&first, Point { x: 5, y: 15 }, 0, 20).changed);
    let scrolled = laid_with(&root, &state);
    assert_eq!(scrolled.get(Key::from_number(3)).and_then(|i| i.fill), Some(LIT));
    assert_eq!(scrolled.get(Key::from_number(1)).and_then(|i| i.fill), Some(Color::default()));
    reconcile(&mut state, &scrolled);
    assert_eq!(state.hover, Some(Key::from_number(3)));
}
