use rustam_tree::*;
use std::time::Instant;

struct TestMeasure;
impl Measure for TestMeasure {
    fn text(&self, spec: &TextSpec, max_width_px: Option<i32>, _: u32) -> SizePx {
        let chars = spec
            .spans
            .iter()
            .map(|s| s.text.chars().count() as i32)
            .sum::<i32>();
        let natural = chars * 7;
        let width = max_width_px.unwrap_or(natural).max(0);
        if spec.wrap {
            let lines = if natural == 0 {
                1
            } else {
                (natural + width.max(1) - 1) / width.max(1)
            };
            SizePx {
                w: natural.min(width),
                h: 16 * lines,
            }
        } else {
            SizePx {
                w: if spec.ellipsis {
                    natural.min(width)
                } else {
                    natural
                },
                h: 16,
            }
        }
    }
    fn image(&self, _: &ImageSpec, _: u32) -> SizePx {
        SizePx { w: 20, h: 20 }
    }
}

fn key(n: u64) -> Key {
    Key::from_number(n)
}
fn node(n: u64, kind: Kind) -> Node {
    Node::new(key(n), kind)
}
fn fixed(mut n: Node, w: f32, h: f32) -> Node {
    n.size = SizeRule2 {
        w: AxisRule::new(SizeRule::Fixed(w)),
        h: AxisRule::new(SizeRule::Fixed(h)),
    };
    n
}
fn text_node(n: u64, chars: usize, wrap: bool, ellipsis: bool) -> Node {
    let spec = TextSpec {
        spans: vec![Span {
            text: "a".repeat(chars),
            color: Color::default(),
            size: 12.0,
            weight: 400,
            italic: false,
            image: None,
            family: None,
        }],
        wrap,
        ellipsis,
        selectable: false,
        caret: None,
    };
    node(n, Kind::Leaf(Leaf::Text(spec)))
}
fn layout_at(root: &Node, w: i32, h: i32) -> Laid {
    layout(
        root,
        SizePx { w, h },
        120,
        &TestMeasure,
        &ScrollOffsets::new(),
    )
}
fn rect(l: &Laid, n: u64) -> RectPx {
    l.get(key(n)).unwrap().rect
}

#[test]
fn panel_boundaries_across_scales() {
    let mut root = node(0, Kind::Row);
    let left = fixed(node(1, Kind::Stack), 234.0, 30.0);
    let mut middle = text_node(2, 24, false, true);
    middle.style.padding.right = 5.0;
    let mut right = node(3, Kind::Stack);
    right.size.w = AxisRule::new(SizeRule::Fill(1));
    root.children = vec![left, middle, right];
    for scale in [120, 168, 240] {
        for logical in [1405.0, 900.0, 300.0] {
            let w = logical_px(logical, scale);
            let laid = layout(
                &root,
                SizePx { w, h: 50 },
                scale,
                &TestMeasure,
                &ScrollOffsets::new(),
            );
            let a = rect(&laid, 1);
            let b = rect(&laid, 2);
            let c = rect(&laid, 3);
            assert_eq!(a.right(), b.x);
            assert_eq!(b.right(), c.x);
            assert_eq!(a.w + b.w + c.w, w);
            assert_eq!(c.right(), w);
        }
    }
}

#[test]
fn fill_weights_remainder_and_caps() {
    let mut root = node(0, Kind::Row);
    for i in 1..=3 {
        let mut child = node(i, Kind::Stack);
        child.size.w = AxisRule::new(SizeRule::Fill(if i == 2 { 2 } else { 1 }));
        root.children.push(child);
    }
    let laid = layout_at(&root, 101, 20);
    let widths: Vec<_> = (1..=3).map(|n| rect(&laid, n).w).collect();
    assert_eq!(widths, [25, 50, 26]);
}

#[test]
fn min_max_and_gap_padding() {
    let mut root = node(0, Kind::Row);
    root.flex.gap = 3.0;
    root.style.padding = Edges {
        left: 5.0,
        top: 2.0,
        right: 7.0,
        bottom: 4.0,
    };
    let mut a = node(1, Kind::Stack);
    a.size.w = AxisRule {
        rule: SizeRule::Fill(1),
        min: Some(20.0),
        max: Some(25.0),
    };
    let mut b = node(2, Kind::Stack);
    b.size.w = AxisRule::new(SizeRule::Fill(1));
    root.children = vec![a, b];
    let laid = layout_at(&root, 100, 30);
    assert_eq!(
        rect(&laid, 1),
        RectPx {
            x: 5,
            y: 2,
            w: 25,
            h: 24
        }
    );
    assert_eq!(
        rect(&laid, 2),
        RectPx {
            x: 33,
            y: 2,
            w: 60,
            h: 24
        }
    );
}

#[test]
fn all_align_and_justify_variants() {
    for (align, y) in [
        (Align::Start, 0),
        (Align::Center, 10),
        (Align::End, 20),
        (Align::Stretch, 0),
    ] {
        let mut root = node(0, Kind::Row);
        root.flex.align = align;
        // A child with a size of its own across, and one that takes its content's: only the second is stretched.
        let mut free = node(2, Kind::Stack);
        free.size.w = AxisRule::new(SizeRule::Fixed(10.0));
        root.children = vec![fixed(node(1, Kind::Stack), 10.0, 10.0), free];
        let laid = layout_at(&root, 100, 30);
        assert_eq!(rect(&laid, 1).y, y);
        assert_eq!(rect(&laid, 1).h, 10, "a fixed size wins over {align:?}");
        assert_eq!(
            rect(&laid, 2).h,
            if align == Align::Stretch { 30 } else { 0 }
        );
    }
    // Across a column: the fixed width stays, a content width is stretched, a fill width fills.
    let mut col = node(0, Kind::Col);
    let mut content = node(2, Kind::Stack);
    content.size.h = AxisRule::new(SizeRule::Fixed(10.0));
    let mut fill = node(3, Kind::Stack);
    fill.size.w = AxisRule::new(SizeRule::Fill(1));
    col.children = vec![fixed(node(1, Kind::Stack), 10.0, 10.0), content, fill];
    let laid = layout_at(&col, 100, 30);
    assert_eq!([rect(&laid, 1).w, rect(&laid, 2).w, rect(&laid, 3).w], [10, 100, 100]);
    for (justify, xs) in [
        (Justify::Start, [0, 10]),
        (Justify::Center, [40, 50]),
        (Justify::End, [80, 90]),
        (Justify::Between, [0, 90]),
    ] {
        let mut root = node(0, Kind::Row);
        root.flex.justify = justify;
        root.children = vec![
            fixed(node(1, Kind::Stack), 10.0, 10.0),
            fixed(node(2, Kind::Stack), 10.0, 10.0),
        ];
        let laid = layout_at(&root, 100, 30);
        assert_eq!([rect(&laid, 1).x, rect(&laid, 2).x], xs);
    }
}

#[test]
fn text_wrap_changes_column_height_and_ellipsis_shrinks() {
    let mut col = node(0, Kind::Col);
    col.children = vec![
        text_node(1, 20, true, false),
        fixed(node(2, Kind::Stack), 1.0, 10.0),
    ];
    let narrow = layout_at(&col, 70, 200);
    let wide = layout_at(&col, 140, 200);
    assert_eq!(rect(&narrow, 1).h, 32);
    assert_eq!(rect(&wide, 1).h, 16);
    assert_eq!(rect(&narrow, 2).y, 32);
    assert_eq!(rect(&wide, 2).y, 16);

    let mut row = node(10, Kind::Row);
    row.children = vec![
        fixed(node(11, Kind::Stack), 80.0, 10.0),
        text_node(12, 10, false, true),
    ];
    let laid = layout_at(&row, 100, 20);
    assert_eq!(rect(&laid, 11).w, 80);
    assert_eq!(rect(&laid, 12).w, 20);
}

/// The row of a session in a narrow column (the old hub's `clip.rs` lets the column go to 0, GTK's `size_allocate` still
/// gives the row its minimum): the name keeps its first 3 characters and the "…" (the owner 26.11: never a lone "…") and
/// what does not fit on the right is clipped by the clip around the row. Before, the fill got only its `min` (0): 3 px at
/// 90, nothing at 62; then the lone "…".
#[test]
fn a_fill_in_a_narrow_row_keeps_its_contents_least_width_and_the_rest_is_clipped() {
    let session_row = |w: i32| {
        let mut labels = node(3, Kind::Col);
        labels.size.w = AxisRule::new(SizeRule::Fill(1));
        labels.children = vec![text_node(4, 10, false, true), text_node(5, 12, false, true)];
        let mut row = node(1, Kind::Row);
        row.size.w = AxisRule::new(SizeRule::Fill(1));
        row.flex.gap = 7.0;
        row.style.padding = Edges { left: 6.0, top: 0.0, right: 8.0, bottom: 0.0 };
        row.children = vec![fixed(node(2, Kind::Stack), 32.0, 32.0), labels, fixed(node(6, Kind::Stack), 27.0, 34.0)];
        let mut clip = node(0, Kind::Clip);
        clip.children = vec![row];
        layout_at(&clip, w, 40)
    };
    for w in [90, 62] {
        let laid = session_row(w);
        // TestMeasure: 7 px a character, so 3 characters and the "…" are 28 px.
        assert_eq!((rect(&laid, 3).x, rect(&laid, 3).w), (45, 28), "at {w} px the labels keep 3 characters and the \"…\"");
        assert_eq!(rect(&laid, 4).w, 28, "the name is as wide as \"aaa…\"");
        assert_eq!(rect(&laid, 6).x, 80, "the right column follows; past the edge it is clipped");
        let right = laid.items.iter().find(|i| i.key == key(6)).unwrap();
        assert_eq!(right.clip.right(), w, "clipped by the clip around the row");
    }
    // A wide column: the fill takes what is left, as before.
    assert_eq!(rect(&session_row(300), 3).w, 300 - 14 - 14 - 32 - 27);
    // A fill whose content cannot shrink (a plain text) keeps its whole width beside a fixed child.
    let mut row = node(10, Kind::Row);
    let mut plain = text_node(12, 5, false, false);
    plain.size.w = AxisRule::new(SizeRule::Fill(1));
    row.children = vec![fixed(node(11, Kind::Stack), 80.0, 10.0), plain];
    assert_eq!(rect(&layout_at(&row, 100, 20), 12).w, 35);
}

/// A clip of content width in a row short of room (the terminal bar's icons, `bar.rs`): it is as wide as its child while
/// there is room and gives up what the row lacks, down to nothing, so the fixed child after it stays inside the row; a
/// flow in it puts what does not fit on lines the clip does not show.
#[test]
fn a_clip_in_a_row_short_of_room_narrows_and_the_child_after_it_stays_inside() {
    let bar = |w: i32| {
        let mut flow = node(3, Kind::Row);
        flow.flex = Flex { gap: 0.0, align: Align::Start, justify: Justify::Start, wrap: Some(Wrap { cell_w: 0.0, columns: 0, own_widths: true, whole: false }) };
        flow.children = (0..4).map(|i| fixed(node(10 + i, Kind::Stack), 20.0, 20.0)).collect();
        let mut clip = node(2, Kind::Clip);
        clip.size.h = AxisRule::new(SizeRule::Fixed(20.0));
        clip.children = vec![flow];
        let mut row = node(1, Kind::Row);
        row.children = vec![fixed(node(4, Kind::Stack), 30.0, 20.0), clip, fixed(node(5, Kind::Stack), 40.0, 20.0)];
        layout_at(&row, w, 20)
    };
    let wide = bar(200);
    assert_eq!(rect(&wide, 2).w, 80, "as wide as its child");
    assert!((10..14).all(|n| !wide.get(key(n)).unwrap().culled));
    let narrow = bar(115);
    assert_eq!(rect(&narrow, 2).w, 45, "gives up what the row lacks");
    assert_eq!(rect(&narrow, 5).right(), 115, "the child after it stays inside");
    let shown: Vec<u64> = (10..14).filter(|&n| !narrow.get(key(n)).unwrap().culled).collect();
    assert_eq!(shown, [10, 11], "the flow's last children go to a line the clip does not show");
    assert_eq!(rect(&bar(60), 2).w, 0, "down to nothing");
}

/// The least width of an ellipsizing fill: 3 characters (grapheme clusters: "a" with a combining accent is one) and the
/// "…"; a text that is whole in that or less keeps just its own width, never more.
#[test]
fn an_ellipsizing_fill_keeps_three_characters_or_its_whole_shorter_text() {
    let least = |text: &str| {
        let mut name = text_node(2, 0, false, true);
        if let Kind::Leaf(Leaf::Text(spec)) = &mut name.kind { spec.spans[0].text = text.into(); }
        name.size.w = AxisRule::new(SizeRule::Fill(1));
        let mut row = node(1, Kind::Row);
        row.children = vec![fixed(node(3, Kind::Stack), 50.0, 10.0), name];
        let mut clip = node(0, Kind::Clip);
        clip.children = vec![row];
        rect(&layout_at(&clip, 40, 20), 2).w
    };
    assert_eq!(least("project-name"), 28, "\"pro…\": 3 × 7 + 7");
    // TestMeasure counts chars: the cluster "a\u{301}" is 14 px, so "a\u{301}bc…" is 35, not "a\u{301}b…".
    assert_eq!(least("a\u{301}bcdef"), 35);
    assert_eq!(least("abcd"), 28, "four characters: their own width, as wide as \"abc…\" here");
    assert_eq!(least("ab"), 14, "a short text needs only itself");
}

#[test]
fn wrap_eight_columns() {
    let mut row = node(0, Kind::Row);
    row.flex.wrap = Some(Wrap {
        cell_w: 10.0,
        columns: 8,
        own_widths: false,
        whole: false,
    });
    row.flex.gap = 2.0;
    row.children = (1..=17)
        .map(|i| fixed(node(i, Kind::Stack), 10.0, 6.0))
        .collect();
    let laid = layout_at(&row, 100, 100);
    assert_eq!(rect(&laid, 8).x, 84);
    assert_eq!(rect(&laid, 9).x, 0);
    assert_eq!(rect(&laid, 9).y, 8);
    assert_eq!(rect(&laid, 17).y, 16);
}

/// A flow (`own_widths`, GTK's `GtkFlowBox`): each child at its own width, the next line when it does not fit, a child
/// wider than the line narrowed to it; the parent sees the height of all the lines.
#[test]
fn a_flow_keeps_the_childrens_widths_wraps_them_and_narrows_the_widest() {
    let mut row = node(1, Kind::Row);
    row.size.w = AxisRule::new(SizeRule::Fill(1));
    row.flex.wrap = Some(Wrap { cell_w: 0.0, columns: 0, own_widths: true, whole: false });
    row.flex.gap = 8.0;
    row.children = vec![fixed(node(2, Kind::Stack), 60.0, 30.0), fixed(node(3, Kind::Stack), 30.0, 30.0), fixed(node(4, Kind::Stack), 150.0, 30.0)];
    let mut col = node(0, Kind::Col);
    col.children = vec![row, fixed(node(5, Kind::Stack), 10.0, 10.0)];
    let laid = layout_at(&col, 100, 200);
    assert_eq!((rect(&laid, 2).x, rect(&laid, 2).w, rect(&laid, 3).x, rect(&laid, 3).y), (0, 60, 68, 0), "two fit one line");
    assert_eq!((rect(&laid, 4).x, rect(&laid, 4).y, rect(&laid, 4).w), (0, 38, 100), "the wide one starts the next line, narrowed to it");
    assert_eq!(rect(&laid, 1).h, 68, "the flow is as tall as its two lines");
    assert_eq!(rect(&laid, 5).y, 68, "and what follows it comes under them");
    let wide = layout_at(&col, 400, 200);
    assert_eq!((rect(&wide, 4).x, rect(&wide, 4).y, rect(&wide, 4).w, rect(&wide, 1).h), (106, 0, 150, 30), "one line when it fits");
    // A flow beside a fixed child in a row: the row is as tall as the flow's lines in the width left to it.
    let mut flow = col.children.remove(0);
    flow.size.w = AxisRule { rule: SizeRule::Fill(1), min: None, max: Some(256.0) };
    let mut beside = node(6, Kind::Row);
    beside.children = vec![fixed(node(7, Kind::Stack), 40.0, 20.0), flow];
    col.children.insert(0, beside);
    let laid = layout_at(&col, 120, 300);
    assert_eq!((rect(&laid, 1).x, rect(&laid, 1).w), (40, 80), "the flow takes what the fixed child leaves");
    assert_eq!((rect(&laid, 3).y, rect(&laid, 4).y), (38, 76), "in 80 px each child has a line of its own");
    assert_eq!((rect(&laid, 6).h, rect(&laid, 5).y), (106, 106), "the row grows by the flow's lines");
}

/// A flow of whole children (`Wrap::whole`, a bar's buttons in a clip one line high): none is narrowed; one wider than
/// the room left starts the next line at its width, and on a first line too narrow for the first child that line stays
/// empty, so the clip shows no sliver of it.
#[test]
fn a_flow_of_whole_children_never_narrows_one_and_leaves_a_too_narrow_first_line_empty() {
    let mut row = node(1, Kind::Row);
    row.size.w = AxisRule::new(SizeRule::Fill(1));
    row.flex.wrap = Some(Wrap { cell_w: 0.0, columns: 0, own_widths: true, whole: true });
    row.flex.gap = 8.0;
    row.children = vec![fixed(node(2, Kind::Stack), 32.0, 30.0), fixed(node(3, Kind::Stack), 112.0, 30.0)];
    let mut col = node(0, Kind::Col);
    col.children = vec![row];
    let laid = layout_at(&col, 100, 200);
    assert_eq!((rect(&laid, 2).y, rect(&laid, 2).w), (0, 32), "the first fits the first line");
    assert_eq!((rect(&laid, 3).x, rect(&laid, 3).y, rect(&laid, 3).w), (0, 38, 112), "the wide one starts the next line at its whole width");
    let narrow = layout_at(&col, 20, 200);
    assert_eq!((rect(&narrow, 2).y, rect(&narrow, 2).w), (38, 32), "too wide for the first line: that line stays empty and a line tall, the child whole under it");
    assert!(rect(&narrow, 3).y > rect(&narrow, 2).y, "and the next follows");
}

#[test]
fn overlay_flips_and_min_width() {
    let mut root = node(0, Kind::Stack);
    let anchor = fixed(node(1, Kind::Stack), 20.0, 20.0);
    // A Stack base child covers the window; nested row positions anchors.
    let mut base = node(2, Kind::Col);
    base.flex.justify = Justify::End;
    base.children = vec![anchor];
    root.children.push(base);
    let mut popup = fixed(node(3, Kind::Stack), 10.0, 30.0);
    popup.overlay = Some(Overlay {
        anchor: Anchor::NodeRect(key(1)),
        min_width_of_anchor: true,
        prefer: Side::Below,
        modal: true,
    });
    root.children.push(popup);
    let laid = layout_at(&root, 100, 100);
    assert_eq!(rect(&laid, 3).w, 20); // as wide as the anchor (its fixed width is not stretched by the column)
    assert_eq!(rect(&laid, 3).y, 50);
    assert_eq!(laid.items.last().unwrap().key, key(3));

    let mut side = fixed(node(4, Kind::Stack), 30.0, 20.0);
    side.overlay = Some(Overlay {
        anchor: Anchor::Point(Point { x: 95, y: 10 }),
        min_width_of_anchor: false,
        prefer: Side::Right,
        modal: false,
    });
    root.children.push(side);
    let laid = layout_at(&root, 100, 100);
    assert_eq!(rect(&laid, 4).x, 65);

    // A box beside a node, anchored to the node grown by 3 points across and 4 along: it starts 3 past the node's right
    // edge and 4 above its top; without room on the right it stands as far before the node's left edge.
    let mut beside = fixed(node(5, Kind::Stack), 30.0, 20.0);
    beside.overlay = Some(Overlay { anchor: Anchor::NodeGrown(key(1), 3, 4), min_width_of_anchor: false, prefer: Side::Right, modal: false });
    root.children.push(beside);
    let laid = layout_at(&root, 100, 100);
    let a = rect(&laid, 1);
    assert_eq!((rect(&laid, 5).x, rect(&laid, 5).y), (a.x + a.w + 3, a.y - 4));
    let narrow = layout_at(&root, 45, 100);
    assert_eq!(rect(&narrow, 5).x, 15, "no room on either side of a node at the left edge: pushed inside the window, its end at the window's");
}

#[test]
fn scroll_clamps_reports_size_and_thumb() {
    let mut scroll = node(
        0,
        Kind::Scroll(ScrollSpec {
            axis: ScrollAxis::Vertical,
            external: false,
            bar: true,
        }),
    );
    scroll
        .children
        .push(fixed(node(1, Kind::Stack), 20.0, 200.0));
    let mut offsets = ScrollOffsets::new();
    offsets.insert(key(0), Offset { x: 99, y: 999 });
    let laid = layout(
        &scroll,
        SizePx { w: 100, h: 100 },
        120,
        &TestMeasure,
        &offsets,
    );
    assert_eq!(
        laid.get(key(0)).unwrap().content_size,
        Some(SizePx { w: 100, h: 200 })
    );
    assert_eq!(
        clamp_scroll(
            offsets[&key(0)],
            SizePx { w: 100, h: 200 },
            SizePx { w: 100, h: 100 },
            ScrollAxis::Vertical
        ),
        Offset { x: 0, y: 100 }
    );
    assert_eq!(rect(&laid, 1).y, -100);
    let thumb = laid
        .items
        .iter()
        .find(|i| i.kind_tag == KindTag::ScrollThumb)
        .unwrap();
    // the trough is the view less 9 at both ends (82), shorter than the shortest thumb (160): the thumb is all of it
    assert_eq!(thumb.rect.h, 82);
    assert_eq!(thumb.rect.y, 9);
    assert_eq!(
        laid.items
            .iter()
            .filter(|i| matches!(i.kind_tag, KindTag::ScrollTrack | KindTag::ScrollThumb))
            .count(),
        2
    );
    // All of it fits: no bar, and it comes back when the content grows past the viewport.
    let mut short = scroll.clone();
    short.children[0] = fixed(node(1, Kind::Stack), 20.0, 100.0);
    let bars = |root: &Node| {
        layout(root, SizePx { w: 100, h: 100 }, 120, &TestMeasure, &ScrollOffsets::new())
            .items
            .iter()
            .filter(|i| matches!(i.kind_tag, KindTag::ScrollTrack | KindTag::ScrollThumb))
            .count()
    };
    assert_eq!(bars(&short), 0, "nothing to scroll, no bar");
    short.children[0] = fixed(node(1, Kind::Stack), 20.0, 101.0);
    assert_eq!(bars(&short), 2);

    let mut external = scroll.clone();
    external.kind = Kind::Scroll(ScrollSpec {
        axis: ScrollAxis::Vertical,
        external: true,
        bar: false,
    });
    assert_eq!(
        layout(
            &external,
            SizePx { w: 100, h: 100 },
            120,
            &TestMeasure,
            &offsets
        )
        .get(key(1))
        .unwrap()
        .rect
        .y,
        0
    );
}

#[test]
fn nested_clip_and_culled_are_kept() {
    let mut outer = node(0, Kind::Clip);
    let mut inner = node(1, Kind::Clip);
    inner.children.push(fixed(node(2, Kind::Stack), 20.0, 20.0));
    let mut row = node(6, Kind::Row);
    row.children = vec![
        fixed(node(7, Kind::Stack), 90.0, 20.0),
        fixed(inner, 20.0, 20.0),
    ];
    outer.children.push(row);
    let laid = layout_at(&outer, 100, 20);
    assert_eq!(
        laid.get(key(2)).unwrap().clip,
        RectPx {
            x: 90,
            y: 0,
            w: 10,
            h: 20
        }
    );
    assert!(!laid.get(key(2)).unwrap().culled);
    let mut other = node(3, Kind::Row);
    other.children = vec![
        fixed(node(4, Kind::Stack), 100.0, 20.0),
        fixed(node(5, Kind::Stack), 20.0, 20.0),
    ];
    outer.children = vec![other];
    let laid = layout_at(&outer, 100, 20);
    assert!(laid.get(key(5)).unwrap().culled);
    assert_eq!(laid.items.len(), 4);
}

#[test]
fn visible_ranges_and_keys_are_stable() {
    assert_eq!(visible_range(100, 10, 0, 20), 0..3);
    assert_eq!(visible_range(100, 10, 20, 20), 1..5);
    assert_eq!(visible_range(100, 10, 990, 20), 98..100);
    assert_eq!(visible_range(100, 0, 0, 20), 0..0);
    assert_eq!(key(1).child_text("a"), key(1).child_text("a"));
    assert_ne!(key(1).child_text("a"), key(1).child_text("b"));
    assert_ne!(
        Key::from_text("a").child_text("bc"),
        Key::from_text("ab").child_text("c")
    );
    assert_ne!(
        Key::from_text("x"),
        Key::from_number(u64::from_le_bytes([b'x', 0, 0, 0, 0, 0, 0, 0]))
    );
}

#[test]
fn oversized_overlay_is_clipped_to_window() {
    let mut root = node(0, Kind::Stack);
    let mut popup = fixed(node(1, Kind::Stack), 120.0, 80.0);
    popup.overlay = Some(Overlay {
        anchor: Anchor::Point(Point { x: 95, y: 95 }),
        min_width_of_anchor: false,
        prefer: Side::Below,
        modal: true,
    });
    root.children.push(popup);
    let laid = layout_at(&root, 100, 50);
    let item = laid.get(key(1)).unwrap();
    // A box larger than the window gets the window's size (its fill parts narrow, its scrolls scroll), not its own.
    assert_eq!(
        item.rect,
        RectPx {
            x: 0,
            y: 0,
            w: 100,
            h: 50
        }
    );
    assert_eq!(
        item.clip,
        RectPx {
            x: 0,
            y: 0,
            w: 100,
            h: 50
        }
    );
}

#[test]
fn a_fixed_width_overlay_measures_its_wrapped_text_in_its_own_width() {
    // A dialog: a column 100 wide with a padding of 10, over the root, asked for its size with no width offered.
    let mut root = node(0, Kind::Stack);
    let mut dialog = node(1, Kind::Col);
    dialog.size.w = AxisRule::new(SizeRule::Fixed(100.0));
    dialog.style.padding = Edges { left: 10.0, top: 10.0, right: 10.0, bottom: 10.0 };
    let mut body = text_node(2, 40, true, false);
    body.size.w = AxisRule::new(SizeRule::Fill(1));
    dialog.children = vec![body, fixed(node(3, Kind::Stack), 20.0, 10.0)];
    dialog.overlay = Some(Overlay {
        anchor: Anchor::Point(Point { x: 0, y: 0 }),
        min_width_of_anchor: false,
        prefer: Side::Below,
        modal: true,
    });
    root.children.push(dialog);
    let laid = layout_at(&root, 400, 400);
    // 40 characters of 7 = 280 in 80: four lines of 16.
    assert_eq!(rect(&laid, 2).h, 64, "the text keeps all its lines");
    assert_eq!(rect(&laid, 1).h, 10 + 64 + 10 + 10, "the dialog holds them all");
    assert_eq!(rect(&laid, 3).y, 10 + 64, "the row under the text comes after its last line");
}

#[test]
fn same_tree_same_layout() {
    let mut root = node(0, Kind::Col);
    root.children = (1..=30)
        .map(|i| fixed(node(i, Kind::Stack), 100.0, 20.0))
        .collect();
    assert_eq!(layout_at(&root, 100, 600), layout_at(&root, 100, 600));
}

#[test]
#[ignore = "perf: run in release"]
fn performance_1000_rows() {
    let mut root = node(0, Kind::Col);
    root.children = (1..=1000)
        .map(|i| fixed(node(i, Kind::Stack), 100.0, 20.0))
        .collect();
    let mut best = std::time::Duration::MAX;
    for _ in 0..20 {
        let started = Instant::now();
        let laid = layout_at(&root, 100, 400);
        assert_eq!(laid.items.len(), 1001);
        best = best.min(started.elapsed());
    }
    eprintln!("1000 rows best: {} us", best.as_micros());
    assert!(best.as_micros() < 2000);
}

/// The measure of the tests, noting the width every wrapped text is asked at.
struct Noting(std::cell::RefCell<Vec<Option<i32>>>);
impl Measure for Noting {
    fn text(&self, spec: &TextSpec, max_width_px: Option<i32>, scale120: u32) -> SizePx {
        if spec.wrap {
            self.0.borrow_mut().push(max_width_px);
        }
        TestMeasure.text(spec, max_width_px, scale120)
    }
    fn image(&self, spec: &ImageSpec, scale120: u32) -> SizePx {
        TestMeasure.image(spec, scale120)
    }
}

/// The reader's page: a row with a side column and a vertical scroll that fills the rest; in the scroll a column of
/// paragraphs, one a box of a fixed height with a wrapped text filling it, one a wrapped text as tall as its lines. Each
/// wrapped text is laid out in the width the scroll gives it (as GTK and a browser do: the width by the container, the
/// height by the text) and is never asked its one-line size with no width: that was a second whole layout of every new
/// paragraph on the window's loop (14 ms on a long one, 26.11).
#[test]
fn a_wrapped_text_in_a_vertical_scroll_is_measured_at_the_scrolls_width_only() {
    let fill = AxisRule::new(SizeRule::Fill(1));
    let mut boxed = text_node(5, 300, true, false);
    boxed.size = SizeRule2 { w: fill, h: fill };
    let mut para = node(4, Kind::Stack);
    para.size = SizeRule2 { w: fill, h: AxisRule::new(SizeRule::Fixed(40.0)) };
    para.children.push(boxed);
    let mut grown = text_node(6, 300, true, false);
    grown.size.w = fill;
    let mut content = node(3, Kind::Col);
    content.size.w = fill;
    content.style.padding = Edges { left: 10.0, top: 0.0, right: 10.0, bottom: 0.0 };
    content.children.extend([para, grown]);
    let mut scroll = node(2, Kind::Scroll(ScrollSpec { axis: ScrollAxis::Vertical, external: false, bar: false }));
    scroll.size = SizeRule2 { w: fill, h: fill };
    scroll.children.push(content);
    let mut root = node(1, Kind::Row);
    root.children.extend([fixed(node(7, Kind::Col), 100.0, 50.0), scroll]);
    let noting = Noting(Default::default());
    let laid = layout(&root, SizePx { w: 700, h: 400 }, 120, &noting, &ScrollOffsets::new());
    assert!(!noting.0.borrow().contains(&None), "asked with no width: {:?}", noting.0.borrow());
    assert!(noting.0.borrow().iter().all(|&w| w == Some(580)), "{:?}", noting.0.borrow());
    let (boxed, grown) = (laid.get(key(5)).unwrap().rect, laid.get(key(6)).unwrap().rect);
    assert_eq!((boxed.x, boxed.y, boxed.w, boxed.h), (110, 0, 580, 40));
    // 300 letters of 7 px in 580 px: four lines of 16.
    assert_eq!((grown.x, grown.y, grown.w, grown.h), (110, 40, 580, 64));
}

/// w7-livefix B2: a row whose tooltip only repeats its name (`Behave::tooltip_when_cut`) has it while the name is cut
/// ("…") and none while the whole name fits; a row without the gate keeps its tooltip either way.
#[test]
fn a_tooltip_of_the_name_shows_only_while_the_name_is_cut() {
    let row = |chars: usize, gated: bool| {
        let mut row = fixed(node(1, Kind::Row), 100.0, 20.0);
        let mut name = text_node(2, chars, false, true);
        name.size.w = AxisRule::new(SizeRule::Fill(1));
        row.children.push(name);
        row.behave = Behave { hover: true, tooltip: Some("the name".into()), tooltip_when_cut: gated.then(|| key(2)), ..Behave::default() };
        row
    };
    let at = Point { x: 50, y: 10 };
    let short = layout_at(&row(5, true), 100, 20);
    assert!(!short.get(key(2)).unwrap().cut);
    assert_eq!(tooltip_at(&short, at), None, "the whole name: no tooltip");
    let long = layout_at(&row(30, true), 100, 20);
    assert!(long.get(key(2)).unwrap().cut);
    assert_eq!(tooltip_at(&long, at), Some((key(1), "the name".into())), "a cut name: its tooltip");
    assert_eq!(tooltip_at(&layout_at(&row(5, false), 100, 20), at), Some((key(1), "the name".into())), "no gate: as before");
}

/// The measure of the tests, noting the spec and width of every text asked.
struct Asked(std::cell::RefCell<Vec<(TextSpec, Option<i32>)>>);
impl Measure for Asked {
    fn text(&self, spec: &TextSpec, max_width_px: Option<i32>, scale120: u32) -> SizePx {
        self.0.borrow_mut().push((spec.clone(), max_width_px));
        TestMeasure.text(spec, max_width_px, scale120)
    }
    fn image(&self, spec: &ImageSpec, scale120: u32) -> SizePx {
        TestMeasure.image(spec, scale120)
    }
}

/// Whether a name is cut (`Item::cut`) is told by the name's own size with no width, the size it is sized by: no other text
/// is made or measured for it. Before, a copy of its spans without the ellipsis was measured at every place of every label.
#[test]
fn a_cut_name_is_told_by_its_own_measure_with_no_copy_of_its_text() {
    let mut row = fixed(node(1, Kind::Row), 100.0, 20.0);
    let mut name = text_node(2, 30, false, true);
    name.size.w = AxisRule::new(SizeRule::Fill(1));
    let mut short = text_node(3, 2, false, true);
    short.size.w = AxisRule::new(SizeRule::Fixed(40.0));
    row.children.extend([name, short]);
    let asked = Asked(Default::default());
    let laid = layout(&row, SizePx { w: 100, h: 20 }, 120, &asked, &ScrollOffsets::new());
    assert!(laid.get(key(2)).unwrap().cut);
    assert!(!laid.get(key(3)).unwrap().cut);
    let asked = asked.0.borrow();
    assert!(asked.iter().all(|(spec, _)| spec.ellipsis), "only the names' own specs: {asked:?}");
}

/// A report's head in a narrow panel: a column whose row holds a wrapped title filling the row beside its time. The column
/// asks the row its height at the panel's width; the title is laid out only in the width the row gives it, never asked its
/// one-line size with no width (its width is the fill's, not its content's), and the row is as tall as the title's lines.
#[test]
fn a_wrapped_title_filling_a_row_beside_its_time_is_measured_at_its_width_only() {
    let mut title = text_node(3, 60, true, false);
    title.size.w = AxisRule::new(SizeRule::Fill(1));
    let time = text_node(4, 5, false, false);
    let mut head = node(2, Kind::Row);
    head.size.w = AxisRule::new(SizeRule::Fill(1));
    head.children.extend([title, time]);
    let mut panel = fixed(node(1, Kind::Col), 200.0, 300.0);
    panel.children.push(head);
    let noting = Noting(Default::default());
    let laid = layout(&panel, SizePx { w: 200, h: 300 }, 120, &noting, &ScrollOffsets::new());
    assert!(!noting.0.borrow().contains(&None), "asked with no width: {:?}", noting.0.borrow());
    // 60 letters of 7 px in 200 - 35 px: three lines of 16.
    let (row, title) = (laid.get(key(2)).unwrap().rect, laid.get(key(3)).unwrap().rect);
    assert_eq!((row.h, title.w, title.h), (48, 165, 48));
}
