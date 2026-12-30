use super::*;
use crate::box_tree::{BoxKind, BoxTree};
use crate::fragment::{Fragment, FragmentPayload, FragmentTree, LayoutCache};
use crate::style_extract::{DisplayMode, LengthPct};
use wave_text::TextContext;

macro_rules! style { ($($f:ident: $v:expr),* $(,)?) => { BoxStyle { $($f: $v,)* ..BoxStyle::default() } } }
fn p(v: f32) -> LengthPctAuto {
    LengthPctAuto::Px(v)
}
fn lp(v: f32) -> LengthPct {
    LengthPct::Px(v)
}
fn add(tree: &mut BoxTree, parent: Option<BoxId>, kind: BoxKind, style: BoxStyle) -> BoxId {
    let id = tree.alloc_box_with_style(kind, None, style);
    if let Some(parent) = parent {
        tree.append_child(parent, id);
    }
    id
}
fn flex_box(tree: &mut BoxTree, style: BoxStyle) -> BoxId {
    add(tree, None, BoxKind::Flex, style)
}
fn child_box(tree: &mut BoxTree, parent: BoxId, style: BoxStyle) -> BoxId {
    add(tree, Some(parent), BoxKind::Block, style)
}
fn text(tree: &mut BoxTree, parent: BoxId, value: &str, style: BoxStyle) {
    let sid = tree.push_style(style);
    let id = tree.alloc_synthetic_text(value.into(), sid);
    tree.append_child(parent, id);
}
fn layout_banded(boxes: &BoxTree, root_box: BoxId, band: (f32, f32)) -> (FragmentTree, FragmentId) {
    let (mut text, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let mut space = ConstraintSpace::for_viewport(
        800.0,
        800.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    space.keep_inline_band = band;
    let root = {
        let mut ctx = LayoutCtx::new(None, boxes, &mut text, &mut fragments, &mut cache);
        layout_flex(&mut ctx, root_box, &space)
    };
    (fragments, root)
}
fn layout(boxes: &BoxTree, root_box: BoxId) -> (FragmentTree, FragmentId) {
    let (mut text, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let space = ConstraintSpace::for_viewport(
        800.0,
        600.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    let root = {
        let mut ctx = LayoutCtx::new(None, boxes, &mut text, &mut fragments, &mut cache);
        layout_flex(&mut ctx, root_box, &space)
    };
    (fragments, root)
}
fn find(frags: &FragmentTree, root: FragmentId, box_id: BoxId) -> &Fragment {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let frag = frags.get(id).expect("fragment");
        if frag.box_id == box_id {
            return frag;
        }
        stack.extend(frags.children(id));
    }
    panic!("missing fragment");
}
fn at(frags: &FragmentTree, root: FragmentId, box_id: BoxId, e: (f32, f32, f32, f32)) {
    let r = find(frags, root, box_id).border_rect;
    for (a, b) in [(r.x, e.0), (r.y, e.1), (r.width, e.2), (r.height, e.3)] {
        assert!((a - b).abs() < 1e-3, "expected {b}, got {a}");
    }
}
#[test]
fn row_flex_grow_with_gap() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            display: DisplayMode::Flex,
            width: p(400.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.column_gap = lp(10.0);
        }),
    );
    let ids: Vec<BoxId> = [1.0, 2.0, 1.0]
        .map(|grow| {
            child_box(
                &mut tree,
                flex,
                BoxStyle {
                    width: p(10.0),
                    height: p(20.0),
                    ..BoxStyle::default()
                }
                .with_rare_field(|rare| {
                    rare.flex_grow = grow;
                    rare.flex_basis = p(0.0);
                }),
            )
        })
        .to_vec();
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, ids[0], (0.0, 0.0, 95.0, 20.0));
    at(&frags, root, ids[1], (105.0, 0.0, 190.0, 20.0));
    at(&frags, root, ids[2], (305.0, 0.0, 95.0, 20.0));
    at(&frags, root, flex, (0.0, 0.0, 400.0, 20.0));
}
#[test]
fn flex_shrink_clamps_at_min_width() {
    let mut tree = BoxTree::new();
    let flex = flex_box(&mut tree, style! { width: p(250.0) });
    let first = child_box(&mut tree, flex, style! { width: p(200.0), height: p(20.0) });
    let second = child_box(
        &mut tree,
        flex,
        BoxStyle {
            width: p(200.0),
            height: p(20.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.min_width = p(150.0);
        }),
    );
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, first, (0.0, 0.0, 100.0, 20.0));
    at(&frags, root, second, (100.0, 0.0, 150.0, 20.0));
}
#[test]
fn wrap_lines_with_align_content_and_gaps() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(200.0),
            height: p(200.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_wrap = FlexWrap::Wrap;
            rare.align_content = AlignValue::SpaceBetween;
            rare.row_gap = lp(10.0);
            rare.column_gap = lp(10.0);
        }),
    );
    let ids: Vec<BoxId> = (0..4)
        .map(|_| child_box(&mut tree, flex, style! { width: p(80.0), height: p(40.0) }))
        .collect();
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, ids[0], (0.0, 0.0, 80.0, 40.0));
    at(&frags, root, ids[1], (90.0, 0.0, 80.0, 40.0));
    at(&frags, root, ids[2], (0.0, 160.0, 80.0, 40.0));
    at(&frags, root, ids[3], (90.0, 160.0, 80.0, 40.0));
    at(&frags, root, flex, (0.0, 0.0, 200.0, 200.0));
}
#[test]
fn column_and_row_reverse_honor_order() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(100.0),
            height: p(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Column;
        }),
    );
    let first = child_box(
        &mut tree,
        flex,
        BoxStyle {
            height: p(20.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.order = 2;
        }),
    );
    let second = child_box(
        &mut tree,
        flex,
        BoxStyle {
            height: p(30.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.order = 1;
        }),
    );
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, second, (0.0, 0.0, 100.0, 30.0));
    at(&frags, root, first, (0.0, 30.0, 100.0, 20.0));
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(200.0),
            height: p(40.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::RowReverse;
        }),
    );
    let first = child_box(
        &mut tree,
        flex,
        BoxStyle {
            width: p(50.0),
            height: p(40.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.order = 2;
        }),
    );
    let second = child_box(
        &mut tree,
        flex,
        BoxStyle {
            width: p(50.0),
            height: p(40.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.order = 1;
        }),
    );
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, second, (150.0, 0.0, 50.0, 40.0));
    at(&frags, root, first, (100.0, 0.0, 50.0, 40.0));
}
#[test]
fn tall_column_flex_evicts_far_below_glyphs() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            display: DisplayMode::Flex,
            width: p(200.0),
            height: p(5000.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Column;
        }),
    );
    let ids: Vec<BoxId> = (0..10)
        .map(|_| {
            let item = child_box(
                &mut tree,
                flex,
                BoxStyle {
                    width: p(200.0),
                    height: p(500.0),
                    ..BoxStyle::default()
                }
                .with_rare_field(|rare| {
                    rare.flex_shrink = 0.0;
                }),
            );
            text(&mut tree, item, "hello world", style! { font_size: 16.0 });
            item
        })
        .collect();
    let (frags, root) = layout_banded(&tree, flex, (-1600.0, 2400.0));
    at(&frags, root, ids[0], (0.0, 0.0, 200.0, 500.0));
    at(&frags, root, ids[9], (0.0, 4500.0, 200.0, 500.0));
    assert!(matches!(
        find(&frags, root, ids[0]).payload(),
        FragmentPayload::LineRange { .. }
    ));
    assert!(matches!(
        find(&frags, root, ids[9]).payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    assert!(!frags.glyphs().is_empty());
}
#[test]
fn tall_wrapping_row_flex_evicts_far_below_glyphs() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            display: DisplayMode::Flex,
            width: p(200.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_wrap = FlexWrap::Wrap;
        }),
    );
    let ids: Vec<BoxId> = (0..10)
        .map(|_| {
            let item = child_box(
                &mut tree,
                flex,
                BoxStyle {
                    width: p(200.0),
                    height: p(500.0),
                    ..BoxStyle::default()
                }
                .with_rare_field(|rare| {
                    rare.flex_shrink = 0.0;
                }),
            );
            text(&mut tree, item, "hello world", style! { font_size: 16.0 });
            item
        })
        .collect();
    let (frags, root) = layout_banded(&tree, flex, (-1600.0, 2400.0));
    at(&frags, root, ids[0], (0.0, 0.0, 200.0, 500.0));
    at(&frags, root, ids[9], (0.0, 4500.0, 200.0, 500.0));
    assert!(matches!(
        find(&frags, root, ids[0]).payload(),
        FragmentPayload::LineRange { .. }
    ));
    assert!(matches!(
        find(&frags, root, ids[9]).payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    assert!(!frags.glyphs().is_empty());
}
#[test]
fn column_flex_stretches_wrapping_row_child() {
    let mut tree = BoxTree::new();
    let column = flex_box(
        &mut tree,
        BoxStyle {
            display: DisplayMode::Flex,
            width: p(200.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Column;
        }),
    );
    let row = add(
        &mut tree,
        Some(column),
        BoxKind::Flex,
        BoxStyle {
            display: DisplayMode::Flex,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_wrap = FlexWrap::Wrap;
        }),
    );
    let ids: Vec<BoxId> = (0..10)
        .map(|_| {
            let item = child_box(
                &mut tree,
                row,
                BoxStyle {
                    width: p(200.0),
                    height: p(500.0),
                    ..BoxStyle::default()
                }
                .with_rare_field(|rare| {
                    rare.flex_shrink = 0.0;
                }),
            );
            text(&mut tree, item, "hello world", style! { font_size: 16.0 });
            item
        })
        .collect();
    let (frags, root) = layout_banded(&tree, column, (-1600.0, 2400.0));
    at(&frags, root, row, (0.0, 0.0, 200.0, 5000.0));
    at(&frags, root, ids[0], (0.0, 0.0, 200.0, 500.0));
    at(&frags, root, ids[9], (0.0, 4500.0, 200.0, 500.0));
    assert!(matches!(
        find(&frags, root, ids[0]).payload(),
        FragmentPayload::LineRange { .. }
    ));
    assert!(matches!(
        find(&frags, root, ids[9]).payload(),
        FragmentPayload::EvictedInline { .. }
    ));
    assert!(!frags.glyphs().is_empty());
}
#[test]
fn deep_nested_flex_containers_reuse_and_drop_scratch() {
    assert!(std::mem::size_of::<FlexScratch>() < std::mem::size_of::<Item>());
    let mut tree = BoxTree::new();
    let root = flex_box(
        &mut tree,
        BoxStyle {
            display: DisplayMode::Flex,
            width: p(200.0),
            height: p(10.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Column;
        }),
    );
    let mut parent = root;
    for _ in 0..20 {
        parent = add(
            &mut tree,
            Some(parent),
            BoxKind::Flex,
            BoxStyle {
                display: DisplayMode::Flex,
                width: p(200.0),
                height: p(10.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| {
                rare.flex_direction = FlexDirection::Column;
            }),
        );
    }
    let leaf = child_box(
        &mut tree,
        parent,
        style! { width: p(200.0), height: p(10.0) },
    );
    let started = std::time::Instant::now();
    let (frags, frag_root) = layout(&tree, root);
    assert!(
        started.elapsed().as_millis() < 200,
        "took {:?}",
        started.elapsed()
    );
    at(&frags, frag_root, root, (0.0, 0.0, 200.0, 10.0));
    at(&frags, frag_root, leaf, (0.0, 0.0, 200.0, 10.0));
}
#[test]
fn auto_min_main_size_uses_min_content_and_respects_overflow() {
    let mut tree = BoxTree::new();
    let flex = flex_box(&mut tree, style! { width: p(50.0), height: p(20.0) });
    let item = child_box(&mut tree, flex, style! {});
    child_box(&mut tree, item, style! { width: p(80.0), height: p(10.0) });
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, item, (0.0, 0.0, 80.0, 20.0));

    let mut tree = BoxTree::new();
    let flex = flex_box(&mut tree, style! { width: p(50.0), height: p(20.0) });
    let item = child_box(&mut tree, flex, style! { overflow_x: OverflowMode::Hidden });
    child_box(&mut tree, item, style! { width: p(80.0), height: p(10.0) });
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, item, (0.0, 0.0, 50.0, 20.0));
}

#[test]
fn stretched_row_item_gives_child_definite_percentage_height() {
    let mut tree = BoxTree::new();
    let flex = flex_box(&mut tree, style! { width: p(200.0), height: p(100.0) });
    let item = child_box(&mut tree, flex, style! { width: p(100.0) });
    let inner = child_box(
        &mut tree,
        item,
        style! { height: LengthPctAuto::Percent(1.0) },
    );
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, item, (0.0, 0.0, 100.0, 100.0));
    at(&frags, root, inner, (0.0, 0.0, 100.0, 100.0));
}

#[test]
fn column_item_relayout_uses_flexed_definite_height() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(100.0),
            height: p(200.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Column;
        }),
    );
    let item = child_box(
        &mut tree,
        flex,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_grow = 1.0;
        }),
    );
    let inner = child_box(
        &mut tree,
        item,
        style! { height: LengthPctAuto::Percent(1.0) },
    );
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, item, (0.0, 0.0, 100.0, 200.0));
    at(&frags, root, inner, (0.0, 0.0, 100.0, 200.0));
}

#[test]
fn percentage_row_gap_ignores_viewport_in_indefinite_container() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(200.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_wrap = FlexWrap::Wrap;
            rare.row_gap = LengthPct::Percent(0.5);
        }),
    );
    let first = child_box(&mut tree, flex, style! { width: p(200.0), height: p(20.0) });
    let second = child_box(&mut tree, flex, style! { width: p(200.0), height: p(20.0) });
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, first, (0.0, 0.0, 200.0, 20.0));
    at(&frags, root, second, (0.0, 20.0, 200.0, 20.0));
}

#[test]
fn relative_offset_shifts_flex_item() {
    let mut tree = BoxTree::new();
    let flex = flex_box(&mut tree, style! { width: p(200.0), height: p(100.0) });
    let item = child_box(
        &mut tree,
        flex,
        BoxStyle {
            width: p(50.0),
            height: p(20.0),
            position: PositionKind::Relative,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [p(5.0), LengthPctAuto::Auto, LengthPctAuto::Auto, p(10.0)];
        }),
    );
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, item, (10.0, 5.0, 50.0, 20.0));
}

#[test]
fn percent_height_ignores_indefinite_block_basis() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        style! { width: p(200.0), height: LengthPctAuto::Percent(0.5) },
    );
    let child = child_box(&mut tree, flex, style! { width: p(50.0), height: p(20.0) });
    let (mut text, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let mut space = ConstraintSpace::for_viewport(
        800.0,
        600.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    space.pct_block = None;
    let root = {
        let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
        layout_flex(&mut ctx, flex, &space)
    };
    at(&fragments, root, child, (0.0, 0.0, 50.0, 20.0));
    at(&fragments, root, flex, (0.0, 0.0, 200.0, 20.0));
}

#[test]
fn single_line_wrap_applies_align_content() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(200.0),
            height: p(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_wrap = FlexWrap::Wrap;
            rare.align_content = AlignValue::Center;
        }),
    );
    let child = child_box(&mut tree, flex, style! { width: p(50.0), height: p(20.0) });
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, child, (0.0, 40.0, 50.0, 20.0));
}

#[test]
fn single_line_wrap_space_between_stays_finite() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(200.0),
            height: p(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_wrap = FlexWrap::Wrap;
            rare.align_content = AlignValue::SpaceBetween;
        }),
    );
    let child = child_box(&mut tree, flex, style! { width: p(50.0), height: p(20.0) });
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, child, (0.0, 0.0, 50.0, 20.0));
}

#[test]
fn min_height_stretches_single_line_items() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(200.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.min_height = p(100.0);
        }),
    );
    let child = child_box(&mut tree, flex, style! { width: p(50.0) });
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, child, (0.0, 0.0, 50.0, 100.0));
    at(&frags, root, flex, (0.0, 0.0, 200.0, 100.0));
}

#[test]
fn column_wrap_stretches_items_after_align_content() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(200.0),
            height: p(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Column;
            rare.flex_wrap = FlexWrap::Wrap;
        }),
    );
    let first = child_box(&mut tree, flex, style! { height: p(60.0) });
    let second = child_box(&mut tree, flex, style! { height: p(60.0) });
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, first, (0.0, 0.0, 100.0, 60.0));
    at(&frags, root, second, (100.0, 0.0, 100.0, 60.0));
}

#[test]
fn column_non_stretch_clamps_width_to_container() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Column;
            rare.align_items = AlignValue::Start;
        }),
    );
    let child = child_box(&mut tree, flex, style! { height: p(20.0) });
    text(
        &mut tree,
        child,
        "hello world hello world hello world hello world",
        style! { font_size: 16.0 },
    );
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, child, (0.0, 0.0, 100.0, 20.0));
}

#[test]
fn block_auto_margins_center_flex_container() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        style! {
            width: p(200.0), margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto]
        },
    );
    let (frags, root) = layout(&tree, flex);
    let fragment = find(&frags, root, flex);
    let margin = fragment.margin(&frags);
    assert!((margin.left - 300.0).abs() < 1e-3, "left={}", margin.left);
    assert!(
        (margin.right - 300.0).abs() < 1e-3,
        "right={}",
        margin.right
    );
}

#[test]
fn abspos_child_static_position_follows_alignment() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(200.0),
            height: p(100.0),
            border: [1.0, 2.0, 3.0, 4.0],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.justify_content = AlignValue::Center;
            rare.align_items = AlignValue::Center;
            rare.padding = [5.0, 6.0, 7.0, 8.0].map(LengthPct::Px);
        }),
    );
    child_box(
        &mut tree,
        flex,
        style! {
            position: PositionKind::Absolute, width: p(20.0), height: p(10.0)
        },
    );
    let (mut text, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let space = ConstraintSpace::for_viewport(
        800.0,
        600.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
    layout_flex(&mut ctx, flex, &space);
    assert_eq!(ctx.oof_candidates.len(), 1);
    let pos = ctx.oof_candidates[0].static_pos;
    assert!((pos.x - 102.0).abs() < 1e-3, "inline={}", pos.x);
    assert!((pos.y - 51.0).abs() < 1e-3, "block={}", pos.y);
}

#[test]
fn percent_item_size_is_not_resolved_twice_for_children() {
    let mut tree = BoxTree::new();
    let flex = flex_box(&mut tree, style! { width: p(200.0), height: p(200.0) });
    let item = child_box(
        &mut tree,
        flex,
        style! { width: LengthPctAuto::Percent(0.5), height: LengthPctAuto::Percent(0.5) },
    );
    let child = child_box(
        &mut tree,
        item,
        style! { height: LengthPctAuto::Percent(0.5) },
    );
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, item, (0.0, 0.0, 100.0, 100.0));
    at(&frags, root, child, (0.0, 0.0, 100.0, 50.0));
}

#[test]
fn aspect_ratio_item_stretches_cross_axis() {
    let mut tree = BoxTree::new();
    let flex = flex_box(&mut tree, style! { width: p(200.0), height: p(100.0) });
    let item = child_box(
        &mut tree,
        flex,
        BoxStyle {
            width: p(50.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(2.0);
        }),
    );
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, item, (0.0, 0.0, 50.0, 100.0));
}

#[test]
fn column_auto_min_main_respects_explicit_height_and_basis() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(100.0),
            height: p(10.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Column;
        }),
    );
    let item = child_box(&mut tree, flex, style! { height: p(50.0) });
    child_box(&mut tree, item, style! { height: p(80.0) });
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, item, (0.0, 0.0, 100.0, 50.0));

    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(100.0),
            height: p(10.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Column;
        }),
    );
    let item = child_box(
        &mut tree,
        flex,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_basis = p(50.0);
        }),
    );
    child_box(&mut tree, item, style! { height: p(80.0) });
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, item, (0.0, 0.0, 100.0, 80.0));
}

#[test]
fn measure_flex_includes_resolved_flex_basis() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            display: DisplayMode::InlineFlex,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Row;
        }),
    );
    child_box(
        &mut tree,
        flex,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_basis = p(100.0);
            rare.flex_grow = 0.0;
            rare.flex_shrink = 0.0;
        }),
    );
    let (mut text_ctx, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let space = ConstraintSpace::for_viewport(
        800.0,
        600.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    let sizes = {
        let mut ctx = LayoutCtx::new(None, &tree, &mut text_ctx, &mut fragments, &mut cache);
        measure_flex(&mut ctx, flex, &space)
    };
    assert!(
        (sizes.min_content - 100.0).abs() < 1e-3,
        "min={}",
        sizes.min_content
    );
    assert!(
        (sizes.max_content - 100.0).abs() < 1e-3,
        "max={}",
        sizes.max_content
    );
}

#[test]
fn measure_flex_prefers_flex_basis_over_width() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            display: DisplayMode::InlineFlex,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Row;
        }),
    );
    child_box(
        &mut tree,
        flex,
        BoxStyle {
            width: p(50.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_basis = p(120.0);
            rare.flex_grow = 0.0;
            rare.flex_shrink = 0.0;
        }),
    );
    let (mut text_ctx, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let space = ConstraintSpace::for_viewport(
        800.0,
        600.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    let sizes = {
        let mut ctx = LayoutCtx::new(None, &tree, &mut text_ctx, &mut fragments, &mut cache);
        measure_flex(&mut ctx, flex, &space)
    };
    assert!(
        (sizes.min_content - 120.0).abs() < 1e-3,
        "min={}",
        sizes.min_content
    );
    assert!(
        (sizes.max_content - 120.0).abs() < 1e-3,
        "max={}",
        sizes.max_content
    );
}

#[test]
fn measure_flex_treats_percentage_width_and_basis_as_content() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            display: DisplayMode::InlineFlex,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Row;
        }),
    );
    let by_width = add(
        &mut tree,
        Some(flex),
        BoxKind::Grid,
        style! { width: LengthPctAuto::Percent(0.5) },
    );
    child_box(
        &mut tree,
        by_width,
        style! { width: p(40.0), height: p(10.0) },
    );
    let by_basis = add(
        &mut tree,
        Some(flex),
        BoxKind::Grid,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_basis = LengthPctAuto::Percent(0.5);
        }),
    );
    child_box(
        &mut tree,
        by_basis,
        style! { width: p(40.0), height: p(10.0) },
    );
    let (mut text_ctx, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let space = ConstraintSpace::for_viewport(
        800.0,
        600.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    let sizes = {
        let mut ctx = LayoutCtx::new(None, &tree, &mut text_ctx, &mut fragments, &mut cache);
        measure_flex(&mut ctx, flex, &space)
    };
    assert!(
        (sizes.min_content - 80.0).abs() < 1e-3,
        "min={}",
        sizes.min_content
    );
    assert!(
        (sizes.max_content - 80.0).abs() < 1e-3,
        "max={}",
        sizes.max_content
    );
}

#[test]
fn measure_flex_block_child_ignores_percentage_width_basis() {
    let mut tree = BoxTree::new();
    let flex = flex_box(&mut tree, style! { display: DisplayMode::InlineFlex });
    let child = child_box(
        &mut tree,
        flex,
        style! { width: LengthPctAuto::Percent(0.5) },
    );
    child_box(&mut tree, child, style! { width: p(40.0), height: p(10.0) });
    let (mut text_ctx, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let mut space = ConstraintSpace::for_viewport(
        200.0,
        600.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    space.pct_inline = Some(200.0);
    let sizes = {
        let mut ctx = LayoutCtx::new(None, &tree, &mut text_ctx, &mut fragments, &mut cache);
        measure_flex(&mut ctx, flex, &space)
    };
    assert!(
        (sizes.min_content - 40.0).abs() < 1e-3,
        "min={}",
        sizes.min_content
    );
    assert!(
        (sizes.max_content - 40.0).abs() < 1e-3,
        "max={}",
        sizes.max_content
    );
}

fn replaced_box(tree: &mut BoxTree, parent: BoxId, style: BoxStyle, w: f32, h: f32) -> BoxId {
    let sid = tree.push_style(style);
    let mid = tree.push_meta(crate::box_tree::BoxMetadata {
        natural_width: Some(w),
        natural_height: Some(h),
        ..Default::default()
    });
    let node = crate::box_tree::BoxNode::new(BoxKind::Replaced, None, sid);
    let id = tree.alloc_box_with_extra(node, mid);
    tree.append_child(parent, id);
    id
}

#[test]
fn column_flex_replaced_item_keeps_intrinsic_min_height() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(100.0),
            height: p(10.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.flex_direction = FlexDirection::Column;
        }),
    );
    let img = replaced_box(&mut tree, flex, style! {}, 40.0, 20.0);
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, img, (0.0, 0.0, 100.0, 20.0));
    at(&frags, root, flex, (0.0, 0.0, 100.0, 10.0));
}

#[test]
fn row_flex_replaced_item_keeps_intrinsic_min_width() {
    let mut tree = BoxTree::new();
    let flex = flex_box(&mut tree, style! { width: p(50.0), height: p(50.0) });
    let img = replaced_box(&mut tree, flex, style! {}, 100.0, 50.0);
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, img, (0.0, 0.0, 100.0, 50.0));
    at(&frags, root, flex, (0.0, 0.0, 50.0, 50.0));
}

#[test]
fn flex_paint_contain_sets_clips_overflow() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        style! {
            display: DisplayMode::Flex, width: p(200.0), height: p(100.0)
        }
        .with_rare_field(|rare| rare.clips_paint_contain = true),
    );
    let (frags, root) = layout(&tree, flex);
    assert!(frags.get(root).expect("fragment").clips_overflow());
}

#[test]
fn flex_item_ink_overflow_stays_border_local() {
    let mut tree = BoxTree::new();
    let flex = flex_box(&mut tree, style! { width: p(200.0), height: p(50.0) });
    child_box(&mut tree, flex, style! { width: p(50.0), height: p(10.0) });
    let item = child_box(&mut tree, flex, style! { width: p(50.0), height: p(10.0) });
    child_box(&mut tree, item, style! { width: p(200.0), height: p(20.0) });
    let (frags, root) = layout(&tree, flex);
    let item_ink = find(&frags, root, item).ink_overflow(&frags);
    assert!((item_ink.x - 0.0).abs() < 1e-3, "ink x={}", item_ink.x);
    assert!((item_ink.y - 0.0).abs() < 1e-3, "ink y={}", item_ink.y);
    assert!(
        (item_ink.width - 200.0).abs() < 1e-3,
        "ink width={}",
        item_ink.width
    );
    let flex_ink = find(&frags, root, flex).ink_overflow(&frags);
    assert!(
        flex_ink.width >= 249.0,
        "container ink width={}",
        flex_ink.width
    );
}

#[test]
fn justify_align_and_auto_margins_center() {
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(300.0),
            height: p(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.justify_content = AlignValue::Center;
            rare.align_items = AlignValue::Center;
        }),
    );
    let child = child_box(&mut tree, flex, style! { width: p(60.0), height: p(20.0) });
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, child, (120.0, 40.0, 60.0, 20.0));
    let mut tree = BoxTree::new();
    let flex = flex_box(
        &mut tree,
        BoxStyle {
            width: p(200.0),
            height: p(60.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.align_items = AlignValue::Center;
        }),
    );
    let child = child_box(
        &mut tree,
        flex,
        style! {
            width: p(40.0), height: p(20.0), margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto]
        },
    );
    let (frags, root) = layout(&tree, flex);
    at(&frags, root, child, (80.0, 20.0, 40.0, 20.0));
}

#[test]
fn nested_column_flex_with_heights_does_not_repeat_layouts() {
    let mut tree = BoxTree::new();
    let root = flex_box(
        &mut tree,
        BoxStyle {
            display: DisplayMode::Flex,
            width: p(200.0),
            height: p(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| rare.flex_direction = FlexDirection::Column),
    );
    let mut parent = root;
    let mut ids = Vec::new();
    for _ in 0..8 {
        let child = flex_box(
            &mut tree,
            BoxStyle {
                display: DisplayMode::Flex,
                height: p(100.0),
                ..BoxStyle::default()
            }
            .with_rare_field(|rare| rare.flex_direction = FlexDirection::Column),
        );
        tree.append_child(parent, child);
        ids.push(child);
        parent = child;
    }
    let leaf = child_box(
        &mut tree,
        parent,
        style! { width: p(20.0), height: p(20.0) },
    );
    let (mut text, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let space = ConstraintSpace::for_viewport(
        800.0,
        600.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    let frag_root = {
        let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
        layout_flex(&mut ctx, root, &space)
    };
    assert!(
        cache.measures.misses < 32,
        "misses {}",
        cache.measures.misses
    );
    for id in ids {
        at(&fragments, frag_root, id, (0.0, 0.0, 200.0, 100.0));
    }
    at(&fragments, frag_root, leaf, (0.0, 0.0, 20.0, 20.0));
}
