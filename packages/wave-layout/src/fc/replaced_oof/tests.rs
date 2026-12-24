// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::box_tree::{BoxKind, BoxNode, BoxTree};
use crate::context::OofStaticPosition;
use crate::fragment::{Fragment, FragmentTree, LayoutCache};
use crate::style_extract::LengthPct;
use wave_text::TextContext;

const AUTO: LengthPctAuto = LengthPctAuto::Auto;
const VIEWPORT: PhysicalSize = PhysicalSize {
    width: 800.0,
    height: 600.0,
};

macro_rules! style {
    ($($field:ident: $value:expr),* $(,)?) => {
        BoxStyle { $($field: $value,)* ..BoxStyle::default() }
    };
}

macro_rules! alloc {
    ($tree:expr, $kind:expr, $style:expr, $meta:expr) => {{
        let sid = $tree.push_style($style);
        let mid = $tree.push_meta($meta);
        let mut node = BoxNode::new($kind, None, sid);
        node.extra_idx = mid;
        $tree.alloc_box(node)
    }};
}

fn px(v: f32) -> LengthPctAuto {
    LengthPctAuto::Px(v)
}

fn assert_close(actual: f32, expected: f32) {
    assert!((actual - expected).abs() < 1e-3, "{actual} != {expected}");
}

fn assert_size(size: PhysicalSize, w: f32, h: f32) {
    assert_close(size.width, w);
    assert_close(size.height, h);
}

fn assert_rect(rect: PhysicalRect, x: f32, y: f32, w: f32, h: f32) {
    assert_close(rect.x, x);
    assert_close(rect.y, y);
    assert_close(rect.width, w);
    assert_close(rect.height, h);
}

fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x,
        y,
        width,
        height,
    }
}

fn viewport_space() -> ConstraintSpace {
    let mode = WritingMode::HorizontalTb;
    ConstraintSpace::for_viewport(800.0, 600.0, mode, Direction::Ltr, false)
}

fn meta(w: Option<f32>, h: Option<f32>, r: Option<f32>) -> BoxMetadata {
    BoxMetadata {
        natural_width: w,
        natural_height: h,
        aspect_ratio: r,
        ..BoxMetadata::default()
    }
}

fn run_oof(
    style: BoxStyle,
    static_pos: OofStaticPosition,
    is_fixed: bool,
) -> (PhysicalRect, Fragment, PhysicalEdges, bool) {
    run_oof_in(style, static_pos, is_fixed, None)
}

fn run_oof_in(
    mut style: BoxStyle,
    static_pos: OofStaticPosition,
    is_fixed: bool,
    inline_cb_rect: Option<PhysicalRect>,
) -> (PhysicalRect, Fragment, PhysicalEdges, bool) {
    style.position = if is_fixed {
        PositionKind::Fixed
    } else {
        PositionKind::Absolute
    };
    let mut boxes = BoxTree::new();
    let cb_box = alloc!(
        boxes,
        BoxKind::Block,
        BoxStyle::default(),
        BoxMetadata::default()
    );
    let child = alloc!(boxes, BoxKind::Block, style, BoxMetadata::default());
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let cb_rect = rect(5.0, 7.0, 200.0, 100.0);
    let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
    let cb_frag = ctx.layout_child(cb_box, &viewport_space(), &mut ExclusionSpace::new());
    let mut candidate = OofCandidate::new(child, static_pos, is_fixed);
    candidate.inline_cb_rect = inline_cb_rect;
    layout_oof_candidates(&mut ctx, cb_frag, cb_rect, VIEWPORT, vec![candidate]);
    let mut children = ctx.fragments.children(cb_frag);
    let child_frag = children.next().expect("oof child fragment");
    let appended = children.next().is_none();
    let fragment = *ctx.fragments.get(child_frag).expect("fragment");
    let margin = fragment.margin(ctx.fragments);
    (fragment.border_rect, fragment, margin, appended)
}

#[test]
fn replaced_size_defaults_and_natural_fallbacks() {
    let space = viewport_space();
    let base = BoxStyle::default();
    let cases = [
        (meta(None, None, None), 300.0, 150.0),
        (meta(None, None, Some(4.0)), 800.0, 200.0),
        (meta(None, None, Some(1.5)), 800.0, 800.0 / 1.5),
        (meta(Some(120.0), None, Some(2.0)), 120.0, 60.0),
        (meta(None, Some(90.0), Some(2.0)), 180.0, 90.0),
    ];
    for (image_meta, w, h) in cases {
        assert_size(resolve_replaced_size(&base, &image_meta, &space), w, h);
    }
}

#[test]
fn replaced_size_explicit_dimensions_and_ratio() {
    let space = viewport_space();
    let ratio = meta(None, None, Some(2.0));
    let width = style! { width: px(120.0) };
    assert_size(resolve_replaced_size(&width, &ratio, &space), 120.0, 60.0);
    let height = style! { height: px(90.0) };
    assert_size(resolve_replaced_size(&height, &ratio, &space), 180.0, 90.0);
    let both = style! { width: px(40.0), height: px(80.0) };
    assert_size(resolve_replaced_size(&both, &ratio, &space), 40.0, 80.0);
}

#[test]
fn replaced_size_constraints_preserve_ratio() {
    let space = viewport_space();
    let image_meta = meta(Some(200.0), Some(100.0), None);
    let max_width = BoxStyle {
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.max_width = px(100.0);
    });
    let max_height = BoxStyle {
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.max_height = px(50.0);
    });
    let border_box = BoxStyle {
        width: px(100.0),
        box_sizing: BoxSizing::BorderBox,
        border: [2.0; 4],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.padding = [LengthPct::Px(10.0); 4];
    });
    let size = resolve_replaced_size(&max_width, &image_meta, &space);
    assert_size(size, 100.0, 50.0);
    let size = resolve_replaced_size(&max_height, &image_meta, &space);
    assert_size(size, 100.0, 50.0);
    let size = resolve_replaced_size(&border_box, &meta(None, None, None), &space);
    assert_size(size, 100.0, 174.0);
}

#[test]
fn replaced_measure_and_layout_use_resolved_size() {
    let space = viewport_space();
    let mut boxes = BoxTree::new();
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let box_style = style! { width: px(120.0), height: px(60.0) };
    let box_id = alloc!(
        boxes,
        BoxKind::Replaced,
        box_style,
        meta(None, None, Some(2.0))
    );
    let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
    let intrinsic = measure_replaced(&mut ctx, box_id, &space);
    assert_close(intrinsic.min_content, 120.0);
    assert_close(intrinsic.max_content, 120.0);
    let frag_id = layout_replaced(&mut ctx, box_id, &space);
    let fragment = ctx.fragments.get(frag_id).expect("fragment");
    assert_close(fragment.border_rect.width, 120.0);
    assert_close(fragment.border_rect.height, 60.0);
    assert!(!fragment.is_positioned());
}

#[test]
fn oof_left_right_stretch() {
    let style = BoxStyle {
        height: px(40.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.inset = [AUTO, px(20.0), AUTO, px(10.0)];
    });
    let at = OofStaticPosition {
        y: 7.0,
        ..OofStaticPosition::default()
    };
    let (rect, fragment, _margin, appended) = run_oof(style, at, false);
    assert_rect(rect, 15.0, 7.0, 170.0, 40.0);
    assert!(fragment.is_positioned() && appended);
}

#[test]
fn oof_auto_margins_center_and_clamp_on_overflow() {
    let centered = BoxStyle {
        width: px(50.0),
        height: px(40.0),
        margin: [AUTO; 4],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.inset = [px(20.0), px(10.0), px(20.0), px(10.0)];
    });
    let (rect, _fragment, margin, _) = run_oof(centered, OofStaticPosition::default(), false);
    assert_rect(rect, 80.0, 37.0, 50.0, 40.0);
    assert_close(margin.left, 65.0);
    assert_close(margin.top, 10.0);
    let overflow = BoxStyle {
        width: px(300.0),
        height: px(20.0),
        margin: [AUTO; 4],
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.inset = [px(0.0), px(10.0), px(0.0), px(10.0)];
    });
    let (rect, _fragment, margin, _) = run_oof(overflow, OofStaticPosition::default(), false);
    assert_close(rect.x, 15.0);
    assert_close(margin.left, 0.0);
    assert_close(margin.right, -120.0);
}

#[test]
fn oof_static_position_fixed_viewport_and_inline_cb() {
    let box_style = style! { width: px(80.0), height: px(30.0) };
    let static_pos = OofStaticPosition {
        x: 12.0,
        y: 24.0,
        ..OofStaticPosition::default()
    };
    let (r, _, _, _) = run_oof(box_style.clone(), static_pos, false);
    assert_rect(r, 12.0, 24.0, 80.0, 30.0);
    let fixed = BoxStyle {
        width: px(100.0),
        height: px(50.0),
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.inset = [px(20.0), AUTO, AUTO, px(10.0)];
    });
    let (r, _, _, _) = run_oof(fixed, OofStaticPosition::default(), true);
    assert_rect(r, 10.0, 20.0, 100.0, 50.0);
    let inline_rect = rect(30.0, 40.0, 120.0, 60.0);
    let at = OofStaticPosition {
        x: 35.0,
        y: 47.0,
        ..OofStaticPosition::default()
    };
    let (r, _, _, _) = run_oof_in(box_style, at, false, Some(inline_rect));
    assert_rect(r, 35.0, 47.0, 80.0, 30.0);
}

#[test]
fn sticky_constraint_records_resolved_insets() {
    let mut boxes = BoxTree::new();
    let box_id = alloc!(
        boxes,
        BoxKind::Block,
        BoxStyle::default(),
        BoxMetadata::default()
    );
    let mut text = TextContext::new();
    let mut fragments = FragmentTree::new();
    let mut cache = LayoutCache::new();
    let mut ctx = LayoutCtx::new(None, &boxes, &mut text, &mut fragments, &mut cache);
    let space = viewport_space();
    let frag_space =
        ConstraintSpace::for_viewport(50.0, 20.0, WritingMode::HorizontalTb, Direction::Ltr, false);
    let frag = ctx.layout_child(box_id, &frag_space, &mut ExclusionSpace::new());
    let scroll_space = ConstraintSpace::for_viewport(
        200.0,
        100.0,
        WritingMode::HorizontalTb,
        Direction::Ltr,
        false,
    );
    let scroll = ctx.layout_child(box_id, &scroll_space, &mut ExclusionSpace::new());
    let cb_rect = rect(2.0, 3.0, 200.0, 100.0);
    let right = LengthPctAuto::Percent(0.25);
    let left = LengthPctAuto::Calc { px: 5.0, pct: 0.1 };
    let box_style = BoxStyle {
        ..BoxStyle::default()
    }
    .with_rare_field(|rare| {
        rare.inset = [px(10.0), right, AUTO, left];
    });
    record_sticky_constraint(&mut ctx, frag, &box_style, cb_rect, Some(scroll));
    assert_eq!(
        ctx.fragments.get(frag).expect("fragment").payload(),
        FragmentPayload::Sticky(0)
    );
    assert!(ctx.fragments.get(frag).is_some_and(|f| f.is_positioned()));
    let stored = ctx.fragments.sticky(0).expect("sticky constraint");
    assert_eq!(
        (stored.top, stored.right, stored.bottom, stored.left),
        (Some(10.0), Some(50.0), None, Some(25.0))
    );
    assert_eq!(stored.containing_block, cb_rect);
    assert_eq!(stored.scroll_container_fragment, Some(scroll));
}
