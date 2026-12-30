use super::*;
use crate::context::OofStaticPosition;
use crate::box_tree::{BoxKind, BoxNode, BoxTree};
use crate::fragment::{FragmentTree, LayoutCache};
use crate::style_extract::LengthPct;
use wave_text::TextContext;

const VIEWPORT: PhysicalSize = PhysicalSize {
    width: 800.0,
    height: 600.0,
};

macro_rules! style { ($($field:ident: $value:expr),* $(,)?) => { BoxStyle { $($field: $value,)* ..BoxStyle::default() } }; }
fn px(v: f32) -> LengthPctAuto {
    LengthPctAuto::Px(v)
}
fn close(actual: f32, expected: f32) {
    assert!(
        (actual - expected).abs() < 1e-3,
        "expected {expected}, got {actual}"
    );
}
fn alloc(tree: &mut BoxTree, kind: BoxKind, style: BoxStyle, meta: BoxMetadata) -> BoxId {
    let sid = tree.push_style(style);
    let mid = tree.push_meta(meta);
    tree.alloc_box_with_extra(BoxNode::new(kind, None, sid), mid)
}
fn viewport_space() -> ConstraintSpace {
    ConstraintSpace::for_viewport(
        800.0,
        600.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    )
}
fn run_oof(style: BoxStyle, static_pos: OofStaticPosition, is_fixed: bool) -> PhysicalRect {
    run_oof_with_cb(BoxStyle::default(), style, static_pos, is_fixed)
}
fn run_oof_in_cb(cb_style: BoxStyle, mut style: BoxStyle, cb_rect: PhysicalRect) -> PhysicalRect {
    style.position = PositionKind::Absolute;
    let mut boxes = BoxTree::new();
    let cb_box = alloc(&mut boxes, BoxKind::Block, cb_style, BoxMetadata::default());
    let child = alloc(&mut boxes, BoxKind::Block, style, BoxMetadata::default());
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
    let cb_frag = ctx.layout_child(cb_box, &viewport_space(), &mut ExclusionSpace::new());
    let candidate = OofCandidate::new(child, OofStaticPosition::default(), false);
    layout_oof_candidates(&mut ctx, cb_frag, cb_rect, VIEWPORT, vec![candidate]);
    let child_frag = ctx
        .fragments
        .children(cb_frag)
        .next()
        .expect("oof fragment");
    ctx.fragments.get(child_frag).expect("fragment").border_rect
}

fn run_oof_with_block_child(mut style: BoxStyle, child_height: f32) -> PhysicalRect {
    style.position = PositionKind::Absolute;
    let mut boxes = BoxTree::new();
    let cb_box = alloc(
        &mut boxes,
        BoxKind::Block,
        BoxStyle::default(),
        BoxMetadata::default(),
    );
    let child = alloc(&mut boxes, BoxKind::Block, style, BoxMetadata::default());
    let grandchild = alloc(
        &mut boxes,
        BoxKind::Block,
        style! { height: px(child_height) },
        BoxMetadata::default(),
    );
    boxes.append_child(child, grandchild);
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
    let cb_frag = ctx.layout_child(cb_box, &viewport_space(), &mut ExclusionSpace::new());
    let candidate = OofCandidate::new(child, OofStaticPosition::default(), false);
    let cb_rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 100.0,
    };
    layout_oof_candidates(&mut ctx, cb_frag, cb_rect, VIEWPORT, vec![candidate]);
    let child_frag = ctx
        .fragments
        .children(cb_frag)
        .next()
        .expect("oof fragment");
    ctx.fragments.get(child_frag).expect("fragment").border_rect
}

fn run_oof_with_cb(
    cb_style: BoxStyle,
    mut style: BoxStyle,
    static_pos: OofStaticPosition,
    is_fixed: bool,
) -> PhysicalRect {
    style.position = if is_fixed {
        PositionKind::Fixed
    } else {
        PositionKind::Absolute
    };
    let mut boxes = BoxTree::new();
    let cb_box = alloc(&mut boxes, BoxKind::Block, cb_style, BoxMetadata::default());
    let child = alloc(&mut boxes, BoxKind::Block, style, BoxMetadata::default());
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let cb_rect = PhysicalRect {
        x: 5.0,
        y: 7.0,
        width: 200.0,
        height: 100.0,
    };
    let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
    let cb_frag = ctx.layout_child(cb_box, &viewport_space(), &mut ExclusionSpace::new());
    let candidate = OofCandidate::new(child, static_pos, is_fixed);
    layout_oof_candidates(&mut ctx, cb_frag, cb_rect, VIEWPORT, vec![candidate]);
    let child_frag = ctx
        .fragments
        .children(cb_frag)
        .next()
        .expect("oof fragment");
    ctx.fragments.get(child_frag).expect("fragment").border_rect
}

#[test]
fn abspos_aspect_ratio_respects_box_sizing_and_clamps_first() {
    let at_cb = OofStaticPosition {
        x: 5.0,
        y: 7.0,
        ..OofStaticPosition::default()
    };
    let padded = BoxStyle {
        width: px(100.0),
        border: [5.0; 4],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.aspect_ratio = Some(2.0);
        rare.padding = [LengthPct::Px(10.0); 4];
    });
    let rect = run_oof(padded, at_cb, false);
    close(rect.x, 5.0);
    close(rect.y, 7.0);
    close(rect.width, 130.0);
    close(rect.height, 80.0);
    let clamped = BoxStyle {
        width: px(200.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.max_width = px(120.0);
        rare.aspect_ratio = Some(2.0);
    });
    let rect = run_oof(clamped, at_cb, false);
    close(rect.width, 120.0);
    close(rect.height, 60.0);
    let border_box = BoxStyle {
        width: px(100.0),
        box_sizing: BoxSizing::BorderBox,
        border: [5.0; 4],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.aspect_ratio = Some(2.0);
        rare.padding = [LengthPct::Px(10.0); 4];
    });
    let rect = run_oof(border_box, at_cb, false);
    close(rect.width, 100.0);
    close(rect.height, 50.0);
    let auto_border_box = BoxStyle {
        width: px(100.0),
        box_sizing: BoxSizing::BorderBox,
        border: [5.0; 4],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.aspect_ratio_auto = true;
        rare.aspect_ratio = Some(2.0);
        rare.padding = [LengthPct::Px(10.0); 4];
    });
    let rect = run_oof(auto_border_box, at_cb, false);
    close(rect.width, 100.0);
    close(rect.height, 65.0);
}

#[test]
fn a_static_position_can_be_the_end_side_of_the_box() {
    let end = OofStaticPosition {
        x: 50.0,
        x_end: true,
        ..OofStaticPosition::default()
    };
    let ltr = style! {
        width: px(30.0), height: px(10.0),
        margin: [px(0.0), px(4.0), px(0.0), px(0.0)]
    };
    close(run_oof(ltr, end, false).x, 16.0);
    let top_left = style! { width: px(30.0), height: px(10.0) };
    let rtl_cb = style! { direction: Direction::Rtl };
    let rect = run_oof_with_cb(rtl_cb, top_left, OofStaticPosition::default(), false);
    close(rect.x, 0.0);
}

#[test]
fn abspos_aspect_ratio_prefers_ratio_width_over_stretch() {
    let stretched = BoxStyle {
        height: px(60.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.inset = [LengthPctAuto::Auto, px(0.0), LengthPctAuto::Auto, px(0.0)];
        rare.aspect_ratio = Some(2.0);
    });
    let rect = run_oof(stretched, OofStaticPosition::default(), false);
    close(rect.width, 120.0);
    close(rect.height, 60.0);
}

#[test]
fn abspos_aspect_ratio_constraint_transfer_does_not_inflate_explicit_bounds() {
    let tall = BoxStyle {
        height: px(50.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.min_width = px(100.0);
        rare.max_height = px(40.0);
        rare.aspect_ratio = Some(2.0);
    });
    let rect = run_oof(tall, OofStaticPosition::default(), false);
    close(rect.width, 100.0);
    close(rect.height, 40.0);
    let wide = BoxStyle {
        width: px(100.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.min_height = px(100.0);
        rare.max_width = px(80.0);
        rare.aspect_ratio = Some(2.0);
    });
    let rect = run_oof(wide, OofStaticPosition::default(), false);
    close(rect.width, 80.0);
    close(rect.height, 100.0);
}

#[test]
fn replaced_aspect_ratio_auto_prefers_natural_ratio() {
    let space = viewport_space();
    let natural = BoxMetadata {
        natural_width: Some(20.0),
        natural_height: Some(50.0),
        aspect_ratio: Some(0.4),
        has_natural_size: true,
        ..BoxMetadata::default()
    };
    let auto = BoxStyle {
        width: px(100.0),
        border: [20.0; 4],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.aspect_ratio_auto = true;
        rare.aspect_ratio = Some(2.0);
    });
    let size = resolve_replaced_size(&auto, &natural, &space);
    close(size.width, 140.0);
    close(size.height, 290.0);
    let explicit = BoxStyle {
        width: px(100.0),
        border: [20.0; 4],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.aspect_ratio = Some(2.0);
    });
    let size = resolve_replaced_size(&explicit, &natural, &space);
    close(size.width, 140.0);
    close(size.height, 90.0);
}

#[test]
fn abspos_aspect_ratio_both_auto_resolves_inline_axis_first() {
    let stretched = BoxStyle {
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.inset = [px(0.0); 4];
        rare.aspect_ratio = Some(1.0);
    });
    let cb = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 500.0,
    };
    let rect = run_oof_in_cb(BoxStyle::default(), stretched, cb);
    close(rect.x, 0.0);
    close(rect.y, 0.0);
    close(rect.width, 100.0);
    close(rect.height, 100.0);
    let capped = BoxStyle {
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.inset = [px(0.0); 4];
        rare.max_height = px(100.0);
        rare.aspect_ratio = Some(1.0);
    });
    let cb = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 200.0,
    };
    let rect = run_oof_in_cb(BoxStyle::default(), capped, cb);
    close(rect.width, 100.0);
    close(rect.height, 100.0);
}

#[test]
fn abspos_ratio_derived_size_solves_auto_margins_and_rtl_overflow() {
    let centered = BoxStyle {
        height: px(60.0),
        margin: [px(0.0), LengthPctAuto::Auto, px(0.0), LengthPctAuto::Auto],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.inset = [px(0.0); 4];
        rare.aspect_ratio = Some(2.0);
    });
    let cb = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 200.0,
        height: 100.0,
    };
    let rect = run_oof_in_cb(BoxStyle::default(), centered, cb);
    close(rect.x, 40.0);
    close(rect.width, 120.0);
    close(rect.height, 60.0);
    let over = BoxStyle {
        height: px(60.0),
        margin: [px(0.0), px(10.0), px(0.0), px(10.0)],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.inset = [px(0.0); 4];
        rare.aspect_ratio = Some(2.0);
    });
    let cb = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let rect = run_oof_in_cb(BoxStyle::default(), over.clone(), cb);
    close(rect.x, 10.0);
    let rtl_cb = style! { direction: Direction::Rtl };
    let rect = run_oof_in_cb(rtl_cb, over, cb);
    close(rect.x, -30.0);
}

#[test]
fn abspos_ratio_auto_height_keeps_automatic_minimum() {
    let auto_min = BoxStyle {
        width: px(160.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.aspect_ratio = Some(16.0 / 9.0);
    });
    let rect = run_oof_with_block_child(auto_min, 120.0);
    close(rect.width, 160.0);
    close(rect.height, 120.0);
    let zero_min = BoxStyle {
        width: px(160.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.aspect_ratio = Some(16.0 / 9.0);
        rare.min_height = px(0.0);
    });
    let rect = run_oof_with_block_child(zero_min, 120.0);
    close(rect.width, 160.0);
    close(rect.height, 90.0);
    let hidden = BoxStyle {
        width: px(160.0),
        overflow_y: crate::style_extract::OverflowMode::Hidden,
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.aspect_ratio = Some(16.0 / 9.0);
    });
    let rect = run_oof_with_block_child(hidden, 120.0);
    close(rect.width, 160.0);
    close(rect.height, 90.0);
}

#[test]
fn fixed_position_flag_marks_only_viewport_fixed_fragments() {
    let mut boxes = BoxTree::new();
    let root = alloc(
        &mut boxes,
        BoxKind::Block,
        style! { width: px(200.0) },
        BoxMetadata::default(),
    );
    boxes.set_root(root);
    let fixed = alloc(
        &mut boxes,
        BoxKind::Block,
        style! { position: PositionKind::Fixed, width: px(10.0), height: px(10.0) },
        BoxMetadata::default(),
    );
    boxes.append_child(root, fixed);
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
    let root_frag = ctx.layout_child(root, &viewport_space(), &mut ExclusionSpace::new());
    let fixed_frag = ctx
        .fragments
        .children(root_frag)
        .next()
        .expect("fixed fragment");
    assert!(ctx
        .fragments
        .get(fixed_frag)
        .expect("fragment")
        .is_fixed_position());

    let mut boxes = BoxTree::new();
    let root = alloc(
        &mut boxes,
        BoxKind::Block,
        style! { width: px(200.0) },
        BoxMetadata::default(),
    );
    boxes.set_root(root);
    let transformed = alloc(
        &mut boxes,
        BoxKind::Block,
        style! { flags: crate::style_extract::FLAG_HAS_TRANSFORM },
        BoxMetadata::default(),
    );
    boxes.append_child(root, transformed);
    let fixed = alloc(
        &mut boxes,
        BoxKind::Block,
        style! { position: PositionKind::Fixed, width: px(10.0), height: px(10.0) },
        BoxMetadata::default(),
    );
    boxes.append_child(transformed, fixed);
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
    let root_frag = ctx.layout_child(root, &viewport_space(), &mut ExclusionSpace::new());
    let transformed_frag = ctx
        .fragments
        .children(root_frag)
        .next()
        .expect("transformed fragment");
    let fixed_frag = ctx
        .fragments
        .children(transformed_frag)
        .next()
        .expect("fixed fragment");
    assert!(!ctx
        .fragments
        .get(fixed_frag)
        .expect("fragment")
        .is_fixed_position());
}

#[test]
fn sticky_preserves_inline_lines_in_child_fragment() {
    let mut boxes = BoxTree::new();
    let sticky_box = alloc(
        &mut boxes,
        BoxKind::Block,
        BoxStyle {
            position: PositionKind::Sticky,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [
                px(10.0),
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
            ];
        }),
        BoxMetadata::default(),
    );
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 40.0,
    };
    let frag = fragments.alloc_fragment(FragmentInit::new(sticky_box, None, rect));
    let line_items = [crate::fragment::LineItem::TextRun {
        node_id: Some(wave_dom::NodeId::from_index(7).expect("node")),
        generated_by: None,
        font_id: 0,
        font_size_px: 16.0,
        glyph_start: 0,
        glyph_len: 0,
        source_start: 0,
        source_end: 4,
        x: 0.0,
        y: 0.0,
        width: 40.0,
        is_rtl: false,
        is_vertical: false,
    }];
    let (item_start, item_len) = fragments.push_line_items(&line_items);
    let line = crate::fragment::LineBox {
        rect: PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 40.0,
            height: 20.0,
        },
        baseline: 16.0,
        ascent: 16.0,
        descent: 4.0,
        item_start,
        item_len,
        truncated_by_line_clamp: false,
        central_baseline: false,
    };
    let (start, len) = fragments.push_lines([line]);
    if let Some(f) = fragments.get_mut(frag) {
        f.set_payload(FragmentPayload::LineRange { start, len });
    }
    let text_node = wave_dom::NodeId::from_index(7).expect("node");
    fragments.register_inline_node(text_node, frag);
    let style = boxes.style(sticky_box).expect("style").clone();
    let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
    record_sticky_constraint(&mut ctx, frag, &style, rect, None);
    assert!(matches!(
        ctx.fragments.get(frag).expect("sticky").payload(),
        FragmentPayload::Sticky(_)
    ));
    let text_child = ctx
        .fragments
        .children(frag)
        .next()
        .expect("preserved line child");
    assert_eq!(
        ctx.fragments
            .lines_for(ctx.fragments.get(text_child).expect("child"))
            .len(),
        1
    );
    assert_eq!(
        ctx.fragments.inline_fragment_for_node(text_node),
        Some(text_child)
    );
}

#[test]
fn oof_inserts_in_box_tree_order_and_expands_scroll_overflow() {
    let mut boxes = BoxTree::new();
    let cb_box = alloc(
        &mut boxes,
        BoxKind::Block,
        style! {
            position: PositionKind::Relative,
            width: px(200.0),
            height: px(100.0),
            overflow_y: OverflowMode::Auto,
        },
        BoxMetadata::default(),
    );
    boxes.set_root(cb_box);
    let indicator = alloc(
        &mut boxes,
        BoxKind::Block,
        BoxStyle {
            position: PositionKind::Absolute,
            width: px(50.0),
            height: px(50.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [px(250.0), LengthPctAuto::Auto, LengthPctAuto::Auto, px(0.0)];
        }),
        BoxMetadata::default(),
    );
    let sticky = alloc(
        &mut boxes,
        BoxKind::Block,
        style! {
            position: PositionKind::Sticky,
            width: px(50.0),
            height: px(50.0),
        },
        BoxMetadata::default(),
    );
    boxes.append_child(cb_box, indicator);
    boxes.append_child(cb_box, sticky);
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
    let cb_frag = ctx.layout_child(cb_box, &viewport_space(), &mut ExclusionSpace::new());
    let children: Vec<BoxId> = ctx
        .fragments
        .children(cb_frag)
        .filter_map(|id| ctx.fragments.get(id).map(|f| f.box_id))
        .collect();
    assert_eq!(children, vec![indicator, sticky]);
    let scroll = ctx
        .fragments
        .get(cb_frag)
        .expect("cb")
        .scroll_overflow(ctx.fragments);
    close(scroll.height, 300.0);
}

#[test]
fn sticky_percentage_inset_reads_unallocated_scroll_container_content_box() {
    let mut boxes = BoxTree::new();
    let scroller = alloc(
        &mut boxes,
        BoxKind::Block,
        BoxStyle {
            width: px(250.0),
            height: px(150.0),
            overflow_x: OverflowMode::Auto,
            overflow_y: OverflowMode::Hidden,
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.padding = [LengthPct::Px(10.0); 4];
        }),
        BoxMetadata::default(),
    );
    let sticky = alloc(
        &mut boxes,
        BoxKind::Block,
        BoxStyle {
            position: PositionKind::Sticky,
            width: px(100.0),
            height: px(100.0),
            ..BoxStyle::default()
        }
        .with_rare_field(|rare| {
            rare.inset = [
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
                LengthPctAuto::Auto,
                LengthPctAuto::Percent(0.4),
            ];
        }),
        BoxMetadata::default(),
    );
    boxes.append_child(scroller, sticky);
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 100.0,
        height: 100.0,
    };
    let frag = fragments.alloc_fragment(FragmentInit::new(sticky, None, rect));
    let style = boxes.style(sticky).expect("style").clone();
    let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
    let cb_rect = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: 300.0,
        height: 150.0,
    };
    record_sticky_constraint(&mut ctx, frag, &style, cb_rect, None);
    let FragmentPayload::Sticky(idx) = ctx.fragments.get(frag).expect("sticky").payload() else {
        panic!("expected sticky payload");
    };
    let stored = ctx.fragments.sticky(idx).expect("constraint");
    close(stored.left.expect("left"), 100.0);
}
