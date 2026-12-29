use super::*;
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace, OofCandidate};
use crate::fc::LayoutCtx;
use crate::fragment::{Fragment, FragmentTree, LayoutCache};
use crate::geometry::{Direction, WritingMode};
use crate::style_extract::{
    BoxSizing, BoxStyle, ClearSide, DisplayMode, FloatSide, LengthPct, LengthPctAuto, OverflowMode,
    PositionKind,
};
use crate::{BoxId, FragmentId};
use wave_text::TextContext;

macro_rules! style { ($($field:ident: $value:expr),* $(,)?) => { BoxStyle { $($field: $value,)* ..BoxStyle::default() } }; }
fn p(value: f32) -> LengthPctAuto {
    LengthPctAuto::Px(value)
}
fn lp(value: f32) -> LengthPct {
    LengthPct::Px(value)
}
fn alloc(tree: &mut BoxTree, parent: Option<BoxId>, kind: BoxKind, style: BoxStyle) -> BoxId {
    let id = tree.alloc_box_with_style(kind, None, style);
    if let Some(parent) = parent {
        tree.append_child(parent, id);
    }
    id
}
fn viewport() -> ConstraintSpace {
    ConstraintSpace::for_viewport(
        800.0,
        600.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    )
}
struct Run {
    fragments: FragmentTree,
    root: FragmentId,
    oof: Vec<OofCandidate>,
}
fn run(boxes: &BoxTree, root_box: BoxId, space: &ConstraintSpace) -> Run {
    let (mut text, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let mut exclusions = ExclusionSpace::new();
    let mut ctx = LayoutCtx::new(None, boxes, &mut text, &mut fragments, &mut cache);
    let root = layout_block(&mut ctx, root_box, space, &mut exclusions);
    let oof = ctx.oof_candidates.clone();
    drop(ctx);
    Run {
        fragments,
        root,
        oof,
    }
}
fn find(fragments: &FragmentTree, root: FragmentId, box_id: BoxId) -> Fragment {
    let mut stack = vec![root];
    while let Some(id) = stack.pop() {
        let fragment = *fragments.get(id).expect("fragment");
        if fragment.box_id == box_id {
            return fragment;
        }
        stack.extend(fragments.children(id));
    }
    panic!("missing fragment for box");
}
fn close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-3,
        "expected {expected}, got {actual}"
    );
}
fn rect(fragment: Fragment, x: f32, y: f32, width: f32, height: f32) {
    close(fragment.border_rect.x, x);
    close(fragment.border_rect.y, y);
    close(fragment.border_rect.width, width);
    close(fragment.border_rect.height, height);
}

#[test]
fn auto_width_and_border_box_auto_margins_center() {
    let mut tree = BoxTree::new();
    let root = alloc(
        &mut tree,
        None,
        BoxKind::Block,
        BoxStyle {
            width: p(200.0),
            height: p(50.0),
            box_sizing: BoxSizing::BorderBox,
            border: [5.0; 4],
            margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.padding = [lp(10.0); 4];
        }),
    );
    let result = run(&tree, root, &viewport());
    let fragment = find(&result.fragments, result.root, root);
    rect(fragment, 300.0, 0.0, 200.0, 50.0);
    let margin = fragment.margin(&result.fragments);
    close(margin.left, 300.0);
    close(margin.right, 300.0);
    close(fragment.content_rect(&result.fragments).width, 170.0);

    let mut tree = BoxTree::new();
    let root = alloc(
        &mut tree,
        None,
        BoxKind::Block,
        BoxStyle {
            width: LengthPctAuto::Auto,
            height: p(20.0),
            border: [5.0; 4],
            margin: [p(0.0), p(10.0), p(0.0), p(20.0)],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.padding = [lp(10.0); 4];
        }),
    );
    let result = run(&tree, root, &viewport());
    let fragment = find(&result.fragments, result.root, root);
    rect(fragment, 20.0, 0.0, 770.0, 50.0);
    close(fragment.content_rect(&result.fragments).width, 740.0);
    close(fragment.content_rect(&result.fragments).height, 20.0);
}

#[test]
fn vertical_margins_collapse_positive_negative_and_mixed() {
    let cases = [
        (20.0, 30.0, 30.0),
        (-10.0, -20.0, -20.0),
        (20.0, -8.0, 12.0),
    ];
    for (bottom, top, gap) in cases {
        let mut tree = BoxTree::new();
        let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(300.0) });
        let first = alloc(
            &mut tree,
            Some(root),
            BoxKind::Block,
            style! { height: p(10.0), margin: [p(0.0), p(0.0), p(bottom), p(0.0)] },
        );
        let second = alloc(
            &mut tree,
            Some(root),
            BoxKind::Block,
            style! { height: p(10.0), margin: [p(top), p(0.0), p(0.0), p(0.0)] },
        );
        let result = run(&tree, root, &viewport());
        close(
            find(&result.fragments, result.root, first).border_rect.y,
            0.0,
        );
        close(
            find(&result.fragments, result.root, second).border_rect.y,
            10.0 + gap,
        );
        close(
            find(&result.fragments, result.root, root)
                .border_rect
                .height,
            (20.0 + gap).max(0.0),
        );
    }
}

#[test]
fn float_starts_below_the_pending_margin_of_the_previous_sibling() {
    let mut tree = BoxTree::new();
    let root = alloc(
        &mut tree,
        None,
        BoxKind::Block,
        style! { width: p(200.0), overflow_x: OverflowMode::Hidden, overflow_y: OverflowMode::Hidden },
    );
    alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { height: p(20.0), margin: [p(0.0), p(0.0), p(16.0), p(0.0)] },
    );
    let float = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { float: FloatSide::Left, width: p(50.0), height: p(10.0) },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, float),
        0.0,
        36.0,
        50.0,
        10.0,
    );
    rect(
        find(&result.fragments, result.root, root),
        0.0,
        0.0,
        200.0,
        46.0,
    );
}

#[test]
fn left_and_right_floats_clearance_and_bfc_enclosure() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(300.0) });
    let left = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { float: FloatSide::Left, width: p(80.0), height: p(40.0) },
    );
    let right = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { float: FloatSide::Right, width: p(60.0), height: p(30.0) },
    );
    let cleared = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { clear: ClearSide::Both, width: p(50.0), height: p(10.0) },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, left),
        0.0,
        0.0,
        80.0,
        40.0,
    );
    rect(
        find(&result.fragments, result.root, right),
        240.0,
        0.0,
        60.0,
        30.0,
    );
    rect(
        find(&result.fragments, result.root, cleared),
        0.0,
        40.0,
        50.0,
        10.0,
    );
    rect(
        find(&result.fragments, result.root, root),
        0.0,
        0.0,
        300.0,
        50.0,
    );

    let mut tree = BoxTree::new();
    let root = alloc(
        &mut tree,
        None,
        BoxKind::Block,
        style! { width: p(200.0), overflow_y: OverflowMode::Hidden },
    );
    alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { float: FloatSide::Left, width: p(80.0), height: p(40.0) },
    );
    let result = run(&tree, root, &viewport());
    close(
        find(&result.fragments, result.root, root)
            .border_rect
            .height,
        40.0,
    );
}

#[test]
fn float_and_clear_sides_stay_physical_in_rtl() {
    let mut tree = BoxTree::new();
    let root = alloc(
        &mut tree,
        None,
        BoxKind::Block,
        style! { width: p(300.0), direction: Direction::Rtl },
    );
    let left = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { float: FloatSide::Left, width: p(80.0), height: p(40.0) },
    );
    let right = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { float: FloatSide::Right, width: p(60.0), height: p(30.0) },
    );
    let cleared = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { clear: ClearSide::Right, width: p(50.0), height: p(10.0) },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, left),
        0.0,
        0.0,
        80.0,
        40.0,
    );
    rect(
        find(&result.fragments, result.root, right),
        240.0,
        0.0,
        60.0,
        30.0,
    );
    rect(
        find(&result.fragments, result.root, cleared),
        250.0,
        30.0,
        50.0,
        10.0,
    );
}

#[test]
fn float_sides_stay_physical_in_vertical_rtl() {
    let mut tree = BoxTree::new();
    let root = alloc(
        &mut tree,
        None,
        BoxKind::Block,
        style! { height: p(100.0), writing_mode: WritingMode::VerticalRl, direction: Direction::Rtl },
    );
    let float = |side| style! { float: side, width: p(20.0), height: p(10.0), writing_mode: WritingMode::VerticalRl, direction: Direction::Rtl };
    let left = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        float(FloatSide::Left),
    );
    let right = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        float(FloatSide::Right),
    );
    let result = run(&tree, root, &viewport());
    close(
        find(&result.fragments, result.root, left).border_rect.y,
        0.0,
    );
    close(
        find(&result.fragments, result.root, right).border_rect.y,
        90.0,
    );
}

#[test]
fn replaced_block_avoids_float_overlap() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { float: FloatSide::Left, width: p(120.0), height: p(100.0) },
    );
    let replaced = alloc(
        &mut tree,
        Some(root),
        BoxKind::Replaced,
        style! { width: p(80.0), height: p(50.0) },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, replaced),
        120.0,
        0.0,
        80.0,
        50.0,
    );
    rect(
        find(&result.fragments, result.root, root),
        0.0,
        0.0,
        200.0,
        100.0,
    );
}

#[test]
fn relative_shifts_but_sticky_does_not_and_oof_is_deferred() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let relative = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            position: PositionKind::Relative,
            width: p(50.0),
            height: p(20.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [p(5.0), LengthPctAuto::Auto, LengthPctAuto::Auto, p(7.0)];
        }),
    );
    let sticky = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            position: PositionKind::Sticky,
            width: p(50.0),
            height: p(20.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [p(10.0), LengthPctAuto::Auto, LengthPctAuto::Auto, p(10.0)];
        }),
    );
    let absolute = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { position: PositionKind::Absolute, width: p(30.0), height: p(10.0) },
    );
    let fixed = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { position: PositionKind::Fixed, width: p(30.0), height: p(10.0) },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, relative),
        7.0,
        5.0,
        50.0,
        20.0,
    );
    rect(
        find(&result.fragments, result.root, sticky),
        0.0,
        20.0,
        50.0,
        20.0,
    );
    rect(
        find(&result.fragments, result.root, root),
        0.0,
        0.0,
        200.0,
        40.0,
    );
    assert_eq!(result.oof.len(), 2);
    assert_eq!(result.oof[0].box_id, absolute);
    assert!(!result.oof[0].is_fixed);
    assert_eq!(result.oof[1].box_id, fixed);
    assert!(result.oof[1].is_fixed);
}

#[test]
fn measure_block_sums_floats_and_resets_on_clear() {
    let mut tree = BoxTree::new();
    let root = alloc(
        &mut tree,
        None,
        BoxKind::Block,
        style! { width: LengthPctAuto::Auto },
    );
    alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { float: FloatSide::Left, width: p(50.0), height: p(10.0) },
    );
    alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { float: FloatSide::Left, width: p(30.0), height: p(10.0) },
    );
    alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { float: FloatSide::Left, clear: ClearSide::Both, width: p(40.0), height: p(10.0) },
    );
    let (mut text, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let space = viewport();
    let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
    let intrinsic = measure_block(&mut ctx, root, &space);
    close(intrinsic.max_content, 80.0);
    close(intrinsic.min_content, 50.0);

    let mut tree = BoxTree::new();
    let box_id = alloc(
        &mut tree,
        None,
        BoxKind::Block,
        BoxStyle {
            width: p(100.0),
            box_sizing: BoxSizing::BorderBox,
            border: [5.0; 4],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.padding = [lp(10.0); 4];
        }),
    );
    let (mut text, mut fragments, mut cache) =
        (TextContext::new(), FragmentTree::new(), LayoutCache::new());
    let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
    let intrinsic = measure_block(&mut ctx, box_id, &space);
    close(intrinsic.min_content, 70.0);
    close(intrinsic.max_content, 70.0);
}

#[test]
fn parent_and_first_child_top_margins_collapse() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let parent = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { margin: [p(10.0), p(0.0), p(0.0), p(0.0)] },
    );
    let child = alloc(
        &mut tree,
        Some(parent),
        BoxKind::Block,
        style! {
            margin: [p(30.0), p(0.0), p(0.0), p(0.0)], height: p(20.0)
        },
    );
    let result = run(&tree, root, &viewport());
    let parent_frag = find(&result.fragments, result.root, parent);
    let child_frag = find(&result.fragments, result.root, child);
    close(parent_frag.border_rect.y, 30.0);
    close(child_frag.border_rect.y, 0.0);
    close(parent_frag.border_rect.height, 20.0);
    close(
        find(&result.fragments, result.root, root)
            .border_rect
            .height,
        50.0,
    );
}

#[test]
fn empty_self_collapsing_block_propagates_margin_strut() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let first = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! {
            height: p(10.0), margin: [p(0.0), p(0.0), p(20.0), p(0.0)]
        },
    );
    let empty = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! {
            margin: [p(10.0), p(0.0), p(30.0), p(0.0)]
        },
    );
    let last = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! {
            height: p(10.0), margin: [p(5.0), p(0.0), p(0.0), p(0.0)]
        },
    );
    let result = run(&tree, root, &viewport());
    close(
        find(&result.fragments, result.root, first).border_rect.y,
        0.0,
    );
    close(
        find(&result.fragments, result.root, last).border_rect.y,
        40.0,
    );
    close(
        find(&result.fragments, result.root, root)
            .border_rect
            .height,
        50.0,
    );
    assert!(
        find(&result.fragments, result.root, empty)
            .border_rect
            .height
            <= 0.0
    );
}

#[test]
fn replaced_block_auto_margins_center() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let replaced = alloc(
        &mut tree,
        Some(root),
        BoxKind::Replaced,
        style! {
            width: p(40.0), height: p(20.0),
            margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto]
        },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, replaced),
        80.0,
        0.0,
        40.0,
        20.0,
    );
}

#[test]
fn float_with_inline_text_lays_out_text_and_encloses_height() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let float = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! {
            float: FloatSide::Left, width: p(80.0)
        },
    );
    let sid = tree.push_style(style! { font_size: 10.0, line_height: Some(12.0) });
    let text = tree.alloc_synthetic_text("hello".into(), sid);
    tree.append_child(float, text);
    let result = run(&tree, root, &viewport());
    let float_frag = find(&result.fragments, result.root, float);
    assert!(
        float_frag.border_rect.height > 0.0,
        "float height={}",
        float_frag.border_rect.height
    );
    assert!(
        find(&result.fragments, result.root, root)
            .border_rect
            .height
            >= float_frag.border_rect.height
    );
    assert!(!result.fragments.glyphs().is_empty());
}

#[test]
fn float_clear_moves_below_previous_float() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! {
            float: FloatSide::Left, width: p(80.0), height: p(30.0)
        },
    );
    let cleared = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! {
            float: FloatSide::Left, clear: ClearSide::Both, width: p(40.0), height: p(10.0)
        },
    );
    let result = run(&tree, root, &viewport());
    close(
        find(&result.fragments, result.root, cleared).border_rect.y,
        30.0,
    );
}

#[test]
fn nested_non_bfc_floats_use_bfc_coordinates() {
    let mut tree = BoxTree::new();
    let root = alloc(
        &mut tree,
        None,
        BoxKind::Block,
        style! {
            width: p(300.0), display: DisplayMode::Block
        },
    );
    let nested = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! {
            width: p(200.0), margin: [p(20.0), p(0.0), p(0.0), p(10.0)], display: DisplayMode::Block
        },
    );
    alloc(
        &mut tree,
        Some(nested),
        BoxKind::Block,
        style! {
            float: FloatSide::Left, width: p(80.0), height: p(40.0), display: DisplayMode::Block
        },
    );
    let avoids = alloc(
        &mut tree,
        Some(root),
        BoxKind::Replaced,
        style! {
            width: p(50.0), height: p(20.0)
        },
    );
    let result = run(&tree, root, &viewport());
    let fragment = find(&result.fragments, result.root, avoids);
    close(fragment.border_rect.x, 90.0);
    close(fragment.border_rect.y, 20.0);
    close(fragment.border_rect.width, 50.0);
}

#[test]
fn bottom_margin_collapse_requires_auto_height_and_unclamped_min_height() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let parent = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { height: p(20.0) },
    );
    alloc(
        &mut tree,
        Some(parent),
        BoxKind::Block,
        style! { height: p(10.0), margin: [p(0.0), p(0.0), p(30.0), p(0.0)] },
    );
    let sibling = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { height: p(10.0) },
    );
    let result = run(&tree, root, &viewport());
    close(
        find(&result.fragments, result.root, parent)
            .border_rect
            .height,
        20.0,
    );
    close(
        find(&result.fragments, result.root, sibling).border_rect.y,
        20.0,
    );

    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let parent = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.min_height = p(40.0);
        }),
    );
    alloc(
        &mut tree,
        Some(parent),
        BoxKind::Block,
        style! { height: p(10.0), margin: [p(0.0), p(0.0), p(30.0), p(0.0)] },
    );
    let sibling = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { height: p(10.0) },
    );
    let result = run(&tree, root, &viewport());
    close(
        find(&result.fragments, result.root, parent)
            .border_rect
            .height,
        40.0,
    );
    close(
        find(&result.fragments, result.root, sibling).border_rect.y,
        40.0,
    );
}

#[test]
fn explicit_zero_height_empty_block_self_collapses() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { height: p(10.0), margin: [p(0.0), p(0.0), p(20.0), p(0.0)] },
    );
    alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { height: p(0.0), margin: [p(10.0), p(0.0), p(30.0), p(0.0)] },
    );
    let last = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { height: p(10.0), margin: [p(5.0), p(0.0), p(0.0), p(0.0)] },
    );
    let result = run(&tree, root, &viewport());
    close(
        find(&result.fragments, result.root, last).border_rect.y,
        40.0,
    );
    close(
        find(&result.fragments, result.root, root)
            .border_rect
            .height,
        50.0,
    );
}

#[test]
fn overflow_clip_does_not_establish_a_bfc() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let nested = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { width: p(150.0), overflow_x: OverflowMode::Clip },
    );
    alloc(
        &mut tree,
        Some(nested),
        BoxKind::Block,
        style! { float: FloatSide::Left, width: p(80.0), height: p(40.0) },
    );
    let result = run(&tree, root, &viewport());
    close(
        find(&result.fragments, result.root, nested)
            .border_rect
            .height,
        0.0,
    );
    close(
        find(&result.fragments, result.root, root)
            .border_rect
            .height,
        40.0,
    );

    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let nested = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! { width: p(150.0), overflow_x: OverflowMode::Hidden },
    );
    alloc(
        &mut tree,
        Some(nested),
        BoxKind::Block,
        style! { float: FloatSide::Left, width: p(80.0), height: p(40.0) },
    );
    let result = run(&tree, root, &viewport());
    close(
        find(&result.fragments, result.root, nested)
            .border_rect
            .height,
        40.0,
    );
}

#[test]
fn non_replaced_aspect_ratio_transfers_content_box_axis() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let child = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            width: p(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(2.0);
        }),
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, child),
        0.0,
        0.0,
        100.0,
        50.0,
    );

    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let child = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            height: p(60.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(2.0);
        }),
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, child),
        0.0,
        0.0,
        120.0,
        60.0,
    );

    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let child = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            width: p(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.max_height = p(30.0);
            rare.aspect_ratio = Some(2.0);
        }),
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, child),
        0.0,
        0.0,
        100.0,
        30.0,
    );
}

#[test]
fn block_level_flex_grid_and_table_children_center_with_auto_margins() {
    for (kind, display) in [
        (BoxKind::Flex, DisplayMode::Flex),
        (BoxKind::Grid, DisplayMode::Grid),
        (BoxKind::Table, DisplayMode::Table),
    ] {
        let mut tree = BoxTree::new();
        let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
        let child = alloc(
            &mut tree,
            Some(root),
            kind,
            style! {
                display: display, width: p(80.0), height: p(20.0),
                margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto]
            },
        );
        let result = run(&tree, root, &viewport());
        let fragment = find(&result.fragments, result.root, child);
        close(fragment.border_rect.x, 60.0);
        close(fragment.border_rect.width, 80.0);
    }
}

#[test]
fn aspect_ratio_auto_height_grows_to_content_before_bounds() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let child = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            width: p(10.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(2.0);
        }),
    );
    alloc(
        &mut tree,
        Some(child),
        BoxKind::Block,
        style! { height: p(40.0) },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, child),
        0.0,
        0.0,
        10.0,
        40.0,
    );

    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let child = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            width: p(10.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(2.0);
            rare.max_height = p(20.0);
        }),
    );
    alloc(
        &mut tree,
        Some(child),
        BoxKind::Block,
        style! { height: p(40.0) },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, child),
        0.0,
        0.0,
        10.0,
        20.0,
    );
}

#[test]
fn block_width_and_margins_use_containing_block_direction() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(300.0) });
    let child = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! {
            width: p(200.0), height: p(10.0), direction: Direction::Rtl,
            margin: [p(0.0); 4]
        },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, child),
        0.0,
        0.0,
        200.0,
        10.0,
    );

    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(300.0) });
    let mid = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        style! {
            width: p(300.0), height: p(10.0), direction: Direction::Rtl,
            margin: [p(0.0); 4]
        },
    );
    let leaf = alloc(
        &mut tree,
        Some(mid),
        BoxKind::Block,
        style! {
            width: p(200.0), height: p(10.0), margin: [p(0.0); 4]
        },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, leaf),
        100.0,
        0.0,
        200.0,
        10.0,
    );
}

#[test]
fn replaced_auto_margin_overflow_uses_containing_block_direction() {
    let mut tree = BoxTree::new();
    let root = alloc(
        &mut tree,
        None,
        BoxKind::Block,
        style! {
            width: p(200.0), direction: Direction::Rtl
        },
    );
    let child = alloc(
        &mut tree,
        Some(root),
        BoxKind::Replaced,
        style! {
            width: p(250.0), height: p(20.0), margin: [LengthPctAuto::Auto; 4]
        },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, child),
        -50.0,
        0.0,
        250.0,
        20.0,
    );
}

#[test]
fn block_clips_paint_contain_sets_clips_overflow() {
    let mut tree = BoxTree::new();
    let root = alloc(
        &mut tree,
        None,
        BoxKind::Block,
        style! {
            width: p(200.0)
        }
        .with_rare_field(|rare| rare.clips_paint_contain = true),
    );
    let result = run(&tree, root, &viewport());
    assert!(find(&result.fragments, result.root, root).clips_overflow());
}

#[test]
fn non_replaced_aspect_ratio_border_box_uses_border_edges() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let child = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            width: p(100.0),
            border: [20.0; 4],
            box_sizing: BoxSizing::BorderBox,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(2.0);
        }),
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, child),
        0.0,
        0.0,
        100.0,
        50.0,
    );

    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let child = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            width: p(100.0),
            border: [20.0; 4],
            box_sizing: BoxSizing::BorderBox,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio_auto = true;
            rare.aspect_ratio = Some(2.0);
        }),
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, child),
        0.0,
        0.0,
        100.0,
        70.0,
    );
}

#[test]
fn aspect_ratio_auto_block_min_honors_overflow_and_min_height() {
    let run_child = |extra: &str| {
        let mut tree = BoxTree::new();
        let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
        let child = match extra {
            "hidden" => alloc(
                &mut tree,
                Some(root),
                BoxKind::Block,
                BoxStyle {
                    width: p(100.0),
                    overflow_y: OverflowMode::Hidden,
                    ..BoxStyle::default()
                }
                .with_rare_field(|rare| {
                    rare.aspect_ratio = Some(1.0);
                }),
            ),
            "min-zero" => alloc(
                &mut tree,
                Some(root),
                BoxKind::Block,
                BoxStyle {
                    width: p(100.0),
                    ..BoxStyle::default()
                }
                .with_rare_field(|rare| {
                    rare.aspect_ratio = Some(1.0);
                    rare.min_height = p(0.0);
                }),
            ),
            _ => alloc(
                &mut tree,
                Some(root),
                BoxKind::Block,
                BoxStyle {
                    width: p(100.0),
                    ..BoxStyle::default()
                }
                .with_rare_field(|rare| {
                    rare.aspect_ratio = Some(1.0);
                }),
            ),
        };
        alloc(
            &mut tree,
            Some(child),
            BoxKind::Block,
            style! { height: p(600.0) },
        );
        let result = run(&tree, root, &viewport());
        find(&result.fragments, result.root, child)
            .border_rect
            .height
    };
    close(run_child("hidden"), 100.0);
    close(run_child("min-zero"), 100.0);
    close(run_child("visible"), 600.0);
}

#[test]
fn aspect_ratio_re_solves_auto_margins_and_transfers_max_height() {
    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let child = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            height: p(100.0),
            margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto],
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.aspect_ratio = Some(1.0);
        }),
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, child),
        50.0,
        0.0,
        100.0,
        100.0,
    );

    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let child = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            width: LengthPctAuto::MaxContent,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.max_height = p(100.0);
            rare.aspect_ratio = Some(1.0);
        }),
    );
    alloc(
        &mut tree,
        Some(child),
        BoxKind::Block,
        style! { width: p(200.0), height: p(200.0) },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, child),
        0.0,
        0.0,
        100.0,
        100.0,
    );

    let mut tree = BoxTree::new();
    let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
    let child = alloc(
        &mut tree,
        Some(root),
        BoxKind::Block,
        BoxStyle {
            width: LengthPctAuto::MaxContent,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.min_height = p(100.0);
            rare.aspect_ratio = Some(1.0);
        }),
    );
    alloc(
        &mut tree,
        Some(child),
        BoxKind::Block,
        style! { width: p(50.0), height: p(50.0) },
    );
    let result = run(&tree, root, &viewport());
    rect(
        find(&result.fragments, result.root, child),
        0.0,
        0.0,
        100.0,
        100.0,
    );
}
