// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Block formatting context layout: intrinsic sizing, margin collapse, floats, and BFCs.

use crate::box_tree::BoxKind;
use crate::context::{
    ConstraintSpace, ExclusionSpace, FloatBandSide, FloatExclusion, MarginStrut, OofCandidate,
    OofStaticPosition,
};
use crate::fc::LayoutCtx;
use crate::fragment::{FragmentInit, LineItem};
use crate::geometry::{
    Direction, IntrinsicSizes, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges, PhysicalRect,
    PhysicalSize,
};
use crate::style_extract::{
    BoxSizing, BoxStyle, ClearSide, DisplayMode, FloatSide, LengthPctAuto, OverflowMode,
    PositionKind, TextAlign,
};
use crate::{BoxId, FragmentId};

pub use inner::{layout_block, measure_block};
pub(crate) use inner::{
    ratio_block_from_inline, ratio_border_box, ratio_inline_from_block, solve_auto_margins,
};

#[rustfmt::skip]
mod inner {
    use super::*;

    #[derive(Clone, Copy, Debug, Default)]
    struct ResolvedEdges { padding: [f32; 4], border: [f32; 4], margin: [Option<f32>; 4] }

    #[derive(Clone, Copy, Debug, Default)]
    struct InlinePlan { content: f32, margin_left: f32, margin_right: f32 }

    const FIT_SLACK: f32 = 1e-3;

    #[derive(Clone, Copy, Debug, Default)]
    struct IntrinsicAccum { min: f32, max: f32, float_run: f32 }

    impl IntrinsicAccum {
        fn add(&mut self, style: &BoxStyle, outer_min: f32, outer_max: f32) {
            if style.clear != ClearSide::None { self.max = self.max.max(self.float_run); self.float_run = 0.0; }
            let floated = matches!(style.float, FloatSide::Left | FloatSide::Right) && !is_oof(style);
            if floated {
                self.float_run += outer_max;
                self.max = self.max.max(self.float_run);
                self.min = self.min.max(outer_min);
                return;
            }
            self.max = self.max.max(outer_max);
            self.min = self.min.max(outer_min);
        }
    }

    /// Measure the content-box min-content and max-content inline sizes of a block.
    pub fn measure_block(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        let boxes = ctx.boxes;
        let Some(node) = boxes.get(box_id) else { return IntrinsicSizes::default() };
        let node_style = boxes.style_by_id(node.style_id);
        let basis = inline_basis(space);
        let edges = resolve_edges(node_style, basis);
        let pb_inline = inline_extent(&edges);
        let mut accum = IntrinsicAccum::default();
        for child in boxes.children(box_id) {
            let Some(child_node) = boxes.get(child) else { continue };
            let child_style = boxes.style_by_id(child_node.style_id);
            if is_oof(child_style) { continue; }
            let intrinsic = measure_box(ctx, child, space);
            let child_edges = resolve_edges(child_style, basis);
            let outer_pb = inline_extent(&child_edges);
            let outer_m = child_edges.margin[1].unwrap_or(0.0) + child_edges.margin[3].unwrap_or(0.0);
            let min = intrinsic.min_content.max(0.0) + outer_pb + outer_m;
            let max = intrinsic.max_content.max(intrinsic.min_content).max(0.0) + outer_pb + outer_m;
            accum.add(child_style, min, max);
        }
        finalize_intrinsic(node_style, space.pct_inline, pb_inline, accum)
    }

    /// Lay out a block box in `space` and return its allocated fragment id.
    pub fn layout_block(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace, parent_exclusions: &mut ExclusionSpace) -> FragmentId {
        layout_block_inner(ctx, box_id, space, parent_exclusions, None).0
    }

    fn layout_block_inner(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace, parent_exclusions: &mut ExclusionSpace, forced_inline: Option<f32>) -> (FragmentId, IntrinsicSizes) {
        let boxes = ctx.boxes;
        let Some(node) = boxes.get(box_id) else { return (ctx.alloc_empty_fragment(box_id), IntrinsicSizes::default()) };
        let style = boxes.style_by_id(node.style_id);
        let node_id = node.node_id;
        let basis = inline_basis(space);
        let edges = resolve_edges(style, basis);
        let (padding, border) = (edges.padding, edges.border);
        let (pb_inline, pb_block) = (inline_extent(&edges), block_extent(&edges));
        let width_intrinsic = matches!(style.width, LengthPctAuto::MinContent | LengthPctAuto::MaxContent | LengthPctAuto::FitContent);
        let intrinsic_inline = width_intrinsic.then(|| ctx.measure_intrinsic(box_id, space));
        let (mut content_inline, mut margin_left, mut margin_right) = if let Some(used) = space.used_inline {
            (used.max(0.0), edges.margin[3].unwrap_or(0.0), edges.margin[1].unwrap_or(0.0))
        } else {
            let plan = resolve_inline(style, space, &edges, forced_inline, intrinsic_inline);
            (plan.content, plan.margin_left, plan.margin_right)
        };
        let margin_top_initial = edges.margin[0].unwrap_or(0.0);
        let margin_bottom_initial = edges.margin[2].unwrap_or(0.0);
        let block_basis = height_basis(space);
        let (min_h, max_h, mut explicit_content) = if let Some(used) = space.used_block {
            (0.0, f32::INFINITY, Some(used.max(0.0)))
        } else {
            let min_h = bound_content(style.min_height, block_basis, pb_block, style.box_sizing).unwrap_or(0.0).max(0.0);
            let max_h = bound_content(style.max_height, block_basis, pb_block, style.box_sizing).unwrap_or(f32::INFINITY).max(min_h);
            let explicit = bound_content(style.height, block_basis, pb_block, style.box_sizing).map(|height| height.max(min_h).min(max_h));
            (min_h, max_h, explicit)
        };
        let elem_named = |name: &str| node_id.and_then(|id| ctx.doc.and_then(|d| d.element(id))).is_some_and(|el| &*el.local_name == name);
        let is_html = elem_named("html");
        let is_body = elem_named("body");
        let body_fill = is_body
            && space.quirks_mode
            && style.height.is_auto()
            && style.float == FloatSide::None
            && matches!(style.display, DisplayMode::Block | DisplayMode::FlowRoot)
            && matches!(style.position, PositionKind::Static | PositionKind::Relative);
        let html_fill = is_html && space.quirks_mode && style.height.is_auto();
        if (html_fill || body_fill) && space.used_block.is_none() && explicit_content.is_none() {
            let fill_basis = space.pct_block.or(space.fixed_block).unwrap_or(space.available.block);
            let fill = (fill_basis - margin_top_initial - margin_bottom_initial - pb_block).max(0.0);
            explicit_content = Some(fill.max(min_h).min(max_h));
        }
        let vertical = style.writing_mode.is_vertical();
        let width_definite = space.used_inline.is_some()
            || width_intrinsic
            || bound_content(style.width, Some(basis), pb_inline, style.box_sizing).is_some();
        let min_w = bound_content(style.min_width, Some(basis), pb_inline, style.box_sizing).unwrap_or(0.0).max(0.0);
        let max_w = bound_content(style.max_width, Some(basis), pb_inline, style.box_sizing).unwrap_or(f32::INFINITY).max(min_w);
        let mut ratio_derived_block = None;
        let mut inline_derived = false;
        if let Some(ratio) = style.aspect_ratio.filter(|r| r.is_finite() && *r > 0.0) {
            let border_box = ratio_border_box(style);
            if let Some(block_size) = explicit_content {
                if !width_definite {
                    let mut derived = ratio_inline_from_block(ratio, block_size, pb_inline, pb_block, vertical, border_box);
                    if style.min_width.is_auto() && matches!(style.overflow_x, OverflowMode::Visible | OverflowMode::Clip) {
                        derived = derived.max(ctx.measure_intrinsic(box_id, space).min_content);
                    }
                    content_inline = derived.max(min_w).min(max_w).max(0.0);
                    inline_derived = true;
                }
            } else {
                let inline_auto = matches!(style.width, LengthPctAuto::Auto | LengthPctAuto::MinContent | LengthPctAuto::MaxContent | LengthPctAuto::FitContent);
                if inline_auto {
                    let max_inline = if max_h.is_finite() { ratio_inline_from_block(ratio, max_h, pb_inline, pb_block, vertical, border_box) } else { f32::INFINITY };
                    let min_inline = if min_h > 0.0 { ratio_inline_from_block(ratio, min_h, pb_inline, pb_block, vertical, border_box) } else { 0.0 };
                    let clamped = content_inline.min(max_inline).max(min_inline);
                    if clamped != content_inline {
                        content_inline = clamped;
                        inline_derived = true;
                    }
                }
                let derived = ratio_block_from_inline(ratio, content_inline, pb_inline, pb_block, vertical, border_box);
                ratio_derived_block = Some(derived);
                explicit_content = Some(derived.max(min_h).min(max_h).max(0.0));
            }
        }
        if inline_derived && space.used_inline.is_none() {
            let (left, right) = (edges.margin[3], edges.margin[1]);
            let free = basis - (content_inline + pb_inline) - left.unwrap_or(0.0) - right.unwrap_or(0.0);
            let (ml, mr) = solve_auto_margins(left, right, free, space.direction);
            margin_left = ml;
            margin_right = mr;
        }
        let border_inline = content_inline + pb_inline;
        let establishes = establishes_bfc(style) || space.is_new_bfc || is_root_element_box(ctx, box_id, node_id);
        let mut local_exclusions = ExclusionSpace::new();
        let exclusions: &mut ExclusionSpace = if establishes { &mut local_exclusions } else { parent_exclusions };
        let (content_origin_x, content_origin_y) = (border[3] + padding[3], border[0] + padding[0]);
        let quirks_inherited = if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { None };
        let definite_from_space = if space.definite_block { space.pct_block.or(space.fixed_block) } else { None };
        let child_pct_block = explicit_content.or(definite_from_space).or(quirks_inherited);
        let margin = PhysicalEdges { top: margin_top_initial, right: margin_right, bottom: margin_bottom_initial, left: margin_left };
        let stacking = ctx.creates_stacking_context(box_id);
        let fragment_id = ctx.fragments.alloc_fragment(
            FragmentInit::new(
                box_id,
                node_id,
                PhysicalRect { x: margin_left, y: margin_top_initial, width: border_inline, height: 0.0 },
            )
            .padding(edges_to_physical(padding))
            .border(edges_to_physical(border))
            .margin(margin)
            .z_index(style.z_index)
            .stacking_context(stacking)
            .positioned(style.position != PositionKind::Static)
            .float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !is_oof(style))
            .clips_overflow(clips_overflow(style)),
        );
        let collapse_top = !establishes && border[0] == 0.0 && padding[0] == 0.0;
        let collapse_bottom = !establishes && border[2] == 0.0 && padding[2] == 0.0;
        let (bfc_inline_offset, bfc_block_offset, bfc_container_inline) = if establishes {
            (0.0, 0.0, content_inline)
        } else {
            (space.bfc_inline_offset + content_origin_x, space.fragmentainer_offset + content_origin_y, if space.bfc_container_inline > 0.0 { space.bfc_container_inline } else { content_inline })
        };
        let mut collapsed_top = MarginStrut::default();
        collapsed_top.append(margin_top_initial);
        let mut walker = Walker {
            ctx, exclusions, space, content_inline, definite_content_block: explicit_content, child_pct_block,
            content_origin_x, content_origin_y, padding_left: padding[3], padding_top: padding[0], padding_right: padding[1],
            direction: style.direction, inline_line: None,
            container_frag: fragment_id, cursor: 0.0, pending: MarginStrut::default(),
            collapse_top_open: collapse_top, collapse_bottom_allowed: collapse_bottom, collapsed_top,
            parent_margin_bottom: margin_bottom_initial,
            bfc_inline_offset, bfc_block_offset, bfc_container_inline,
            first_baseline: None, last_baseline: None,
            ink: PhysicalRect { x: 0.0, y: 0.0, width: border_inline, height: 0.0 },
            max_x: border_inline, max_y: 0.0, min_x: 0.0, intrinsic: IntrinsicAccum::default(),
        };
        walker.walk(box_id);
        let Walker { ctx, exclusions, cursor, pending, first_baseline, last_baseline, ink, max_x, max_y, min_x, intrinsic, collapse_bottom_allowed, collapsed_top, parent_margin_bottom, .. } = walker;
        let used_height_zero = explicit_content.unwrap_or(0.0).max(min_h).min(max_h).max(0.0) <= 0.0;
        let self_collapsing_parent = !establishes
            && border[0] == 0.0 && padding[0] == 0.0 && border[2] == 0.0 && padding[2] == 0.0
            && used_height_zero && cursor <= 0.0
            && !matches!(style.display, DisplayMode::Table | DisplayMode::InlineTable | DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid | DisplayMode::InlineBlock | DisplayMode::FlowRoot);
        let collapse_bottom_allowed = collapse_bottom_allowed && style.height.is_auto() && explicit_content.is_none()
            && min_h <= cursor.max(0.0) + 1e-4;
        let (auto_content, effective_margin_top, effective_margin_bottom) = if self_collapsing_parent {
            let mut combined = collapsed_top;
            combined.combine(pending);
            let mut bottom = MarginStrut::default();
            bottom.append(parent_margin_bottom);
            combined.combine(bottom);
            (0.0, combined.sum(), combined.sum())
        } else {
            let top = collapsed_top.sum();
            let bottom = if collapse_bottom_allowed {
                let mut strut = MarginStrut::default();
                strut.append(parent_margin_bottom);
                strut.combine(pending);
                strut.sum()
            } else {
                parent_margin_bottom
            };
            let auto = if collapse_bottom_allowed { cursor.max(0.0) } else { (cursor + pending.sum()).max(0.0) };
            (auto, top, bottom)
        };
        let auto_min = if establishes { auto_content.max(exclusions.max_float_block_end()) } else { auto_content };
        let ratio_auto_min = if style.min_height.is_auto() && matches!(style.overflow_y, OverflowMode::Visible | OverflowMode::Clip) { auto_min } else { 0.0 };
        let mut content_block = if style.height.is_auto() {
            ratio_derived_block.map_or_else(
                || explicit_content.unwrap_or(auto_min),
                |derived| derived.max(ratio_auto_min),
            )
        } else {
            explicit_content.unwrap_or(auto_min)
        };
        content_block = content_block.max(min_h).min(max_h).max(0.0);
        let border_block = content_block + pb_block;
        let intrinsic = finalize_intrinsic(style, Some(basis), pb_inline, intrinsic);
        let (rel_x, rel_y) = relative_offset(style, basis, height_basis(space));
        let effective_margin = PhysicalEdges { top: effective_margin_top, right: margin_right, bottom: effective_margin_bottom, left: margin_left };
        ctx.fragments.set_margin(fragment_id, effective_margin);
        let border_rect = PhysicalRect { x: margin_left + rel_x, y: effective_margin_top + rel_y, width: border_inline, height: border_block };
        let border_local = PhysicalRect { x: 0.0, y: 0.0, width: border_inline, height: border_block };
        let ink_overflow = union_rect(border_local, ink);
        let pad_end_inline = if style.direction == Direction::Rtl { padding[3] } else { padding[1] };
        let scroll_width = if style.direction == Direction::Rtl {
            max_x.max(border_inline) - min_x.min(0.0) + pad_end_inline
        } else {
            (max_x + pad_end_inline).max(border_inline)
        };
        let scroll_height = (max_y + padding[2]).max(border_block);
        let scroll_overflow = if style.has_contain_cb() {
            PhysicalSize { width: border_inline, height: border_block }
        } else {
            PhysicalSize { width: scroll_width, height: scroll_height }
        };
        if let Some(fragment) = ctx.fragments.get_mut(fragment_id) {
            fragment.border_rect = border_rect;
            fragment.set_first_baseline(first_baseline);
            fragment.set_last_baseline(last_baseline);
        }
        ctx.fragments.set_ink_overflow(fragment_id, ink_overflow);
        ctx.fragments.set_scroll_overflow(fragment_id, scroll_overflow);
        if style.position == PositionKind::Sticky {
            let cb_frag = ctx.ancestor_fragment(box_id);
            let cb_rect = cb_frag.and_then(|id| ctx.fragments.get(id).map(|f| { let b = f.border(ctx.fragments); let p = f.padding_rect(ctx.fragments); PhysicalRect { x: b.left, y: b.top, width: p.width, height: p.height } })).unwrap_or(PhysicalRect { x: 0.0, y: 0.0, width: content_inline, height: content_block });
            let scroll = ctx.scroll_container_fragment(box_id);
            crate::fc::replaced_oof::record_sticky_constraint_in(ctx, fragment_id, style, cb_rect, cb_frag, scroll);
        }
        (fragment_id, intrinsic)
    }

    struct Walker<'a, 'b> {
        ctx: &'a mut LayoutCtx<'b>, exclusions: &'a mut ExclusionSpace, space: &'a ConstraintSpace,
        content_inline: f32, definite_content_block: Option<f32>, child_pct_block: Option<f32>,
        content_origin_x: f32, content_origin_y: f32, padding_left: f32, padding_top: f32, padding_right: f32,
        direction: Direction, inline_line: Option<(f32, f32)>,
        container_frag: FragmentId, cursor: f32, pending: MarginStrut,
        collapse_top_open: bool, collapse_bottom_allowed: bool, collapsed_top: MarginStrut,
        parent_margin_bottom: f32,
        bfc_inline_offset: f32, bfc_block_offset: f32, bfc_container_inline: f32,
        first_baseline: Option<f32>, last_baseline: Option<f32>,
        ink: PhysicalRect, max_x: f32, max_y: f32, min_x: f32, intrinsic: IntrinsicAccum,
    }

    impl Walker<'_, '_> {
        fn walk(&mut self, box_id: BoxId) {
            let boxes = self.ctx.boxes;
            let mut next = boxes.get(box_id).and_then(|node| node.first_child);
            while let Some(child) = next {
                next = boxes.get(child).and_then(|node| node.next_sibling);
                self.visit(child);
            }
        }

        fn visit(&mut self, child: BoxId) {
            let boxes = self.ctx.boxes;
            let Some(node) = boxes.get(child) else { return };
            let style = boxes.style_by_id(node.style_id);
            if is_oof(style) { self.push_oof(child, style); return; }
            if matches!(style.float, FloatSide::Left | FloatSide::Right) { self.layout_float(child, style); return; }
            self.layout_in_flow(child, style, node.kind);
        }

        fn push_oof(&mut self, child: BoxId, style: &BoxStyle) {
            let mut inline_offset = if self.direction == Direction::Rtl { self.padding_right } else { self.padding_left };
            if style.original_inline_level() {
                let bfc_y = self.bfc_block_offset + self.cursor + self.pending.sum();
                let (band_start, band_end) = self.exclusions.available_band(bfc_y, 1.0, self.bfc_container_inline);
                let local_start = (band_start - self.bfc_inline_offset).clamp(0.0, self.content_inline);
                let local_end = (band_end - self.bfc_inline_offset).clamp(local_start, self.content_inline);
                let indent = if self.cursor == 0.0 { style.text_indent.resolve_or_zero(Some(self.content_inline)) } else { 0.0 };
                let free = (local_end - local_start - indent).max(0.0);
                let align = match style.text_align {
                    TextAlign::Center => free * 0.5,
                    TextAlign::End => free,
                    TextAlign::Left if self.direction == Direction::Rtl => free,
                    TextAlign::Right if self.direction == Direction::Ltr => free,
                    _ => 0.0,
                };
                let content_x = local_start + indent + align;
                inline_offset = if self.direction == Direction::Rtl {
                    self.padding_right + (self.content_inline - content_x)
                } else {
                    self.padding_left + content_x
                };
            }
            let static_pos = OofStaticPosition {
                inline_offset,
                block_offset: self.padding_top + self.cursor + self.pending.sum(),
                inline_cb_rect: None,
            };
            self.ctx.oof_candidates.push(OofCandidate { box_id: child, static_pos, is_fixed: style.position == PositionKind::Fixed, inline_cb_owner: None });
        }

        fn translate_oof_candidates(&mut self, mark: usize, border: PhysicalEdges, border_width: f32, x_rel_padding: f32, y_rel_padding: f32) {
            if mark >= self.ctx.oof_candidates.len() { return; }
            let parent_padding_inline = self.content_inline + self.padding_left + self.padding_right;
            let child_padding_left = x_rel_padding + border.left;
            let child_padding_right = x_rel_padding + border_width - border.right;
            let child_padding_top = y_rel_padding + border.top;
            let ltr = self.direction == Direction::Ltr;
            for candidate in self.ctx.oof_candidates.iter_mut().skip(mark) {
                candidate.static_pos.inline_offset = if ltr {
                    child_padding_left + candidate.static_pos.inline_offset
                } else {
                    (parent_padding_inline - child_padding_right) + candidate.static_pos.inline_offset
                };
                candidate.static_pos.block_offset += child_padding_top;
            }
        }

        fn child_space(&self) -> ConstraintSpace {
            let mut space = self.space.clone();
            space.direction = self.direction;
            space.available.inline = self.content_inline;
            if let Some(block) = self.definite_content_block { space.available.block = block; }
            space.pct_inline = Some(self.content_inline);
            space.fixed_inline = Some(self.content_inline);
            space.pct_block = self.child_pct_block;
            space.fixed_block = None;
            space.definite_block = false;
            space.is_new_bfc = false;
            space.used_inline = None;
            space.used_block = None;
            space.abs_block_y = self.space.abs_block_y + self.padding_top + self.cursor + self.pending.sum();
            space
        }

        fn layout_float(&mut self, child: BoxId, style: &BoxStyle) {
            let boxes = self.ctx.boxes;
            let Some(node) = boxes.get(child) else { return };
            let kind = node.kind;
            let edges = resolve_edges(style, self.content_inline);
            let margins = [edges.margin[0].unwrap_or(0.0), edges.margin[1].unwrap_or(0.0), edges.margin[2].unwrap_or(0.0), edges.margin[3].unwrap_or(0.0)];
            let pb_inline = inline_extent(&edges);
            let min_w = bound_content(style.min_width, Some(self.content_inline), pb_inline, style.box_sizing).unwrap_or(0.0).max(0.0);
            let max_w = bound_content(style.max_width, Some(self.content_inline), pb_inline, style.box_sizing).unwrap_or(f32::INFINITY).max(min_w);
            let explicit = bound_content(style.width, Some(self.content_inline), pb_inline, style.box_sizing);
            let space = self.child_space();
            let content_width = match explicit {
                Some(width) => width.max(min_w).min(max_w).max(0.0),
                None => {
                    let intrinsic = measure_box(self.ctx, child, &space);
                    let available = (self.content_inline - margins[1] - margins[3] - pb_inline).max(0.0);
                    let shrink = intrinsic.max_content.max(intrinsic.min_content).min(available).max(intrinsic.min_content);
                    shrink.max(min_w).min(max_w).max(0.0)
                }
            };
            let oof_mark = self.ctx.oof_candidates.len();
            let (fragment, intrinsic) = self.layout_float_box(child, kind, &space, content_width, pb_inline);
            self.ctx.fragments.set_margin(
                fragment,
                PhysicalEdges { top: margins[0], right: margins[1], bottom: margins[2], left: margins[3] },
            );
            if let Some(fragment) = self.ctx.fragments.get_mut(fragment) {
                fragment.set_float(true);
            }
            let Some((border_w, border_h, border_edges)) = self.ctx.fragments.get(fragment).map(|f| (f.border_rect.width, f.border_rect.height, f.border(self.ctx.fragments))) else { return };
            let outer_w = (border_w + margins[1] + margins[3]).max(0.0);
            let outer_h = (border_h + margins[0] + margins[2]).max(0.0);
            let inline_line = self.inline_line;
            let place_on_line = inline_line.is_some_and(|(_, used)| style.clear == ClearSide::None && self.exclusions.is_empty() && used + outer_w <= self.content_inline + FIT_SLACK);
            let mut start_block = if place_on_line { inline_line.map_or(self.cursor, |(top, _)| top) } else { self.cursor };
            let (clear_left, clear_right) = clear_flags(style.clear);
            if clear_left || clear_right {
                start_block = self.exclusions.clearance_offset(clear_left, clear_right, self.bfc_block_offset + start_block) - self.bfc_block_offset;
            }
            let (band_y_bfc, band_start_bfc, band_end_bfc) = self.exclusions.find_band_for_box(self.bfc_block_offset + start_block, outer_w, outer_h, self.bfc_container_inline);
            let band_y = (band_y_bfc - self.bfc_block_offset).max(0.0);
            let local_start = (band_start_bfc - self.bfc_inline_offset).clamp(0.0, self.content_inline);
            let local_end = (band_end_bfc - self.bfc_inline_offset).clamp(local_start, self.content_inline);
            let side = if style.float == FloatSide::Right { FloatBandSide::Right } else { FloatBandSide::Left };
            let line_offset = if place_on_line { inline_line.map_or(0.0, |(_, used)| used) } else { 0.0 };
            let inline_pos = match side { FloatBandSide::Left => local_start.max(line_offset), FloatBandSide::Right => (local_end - outer_w).max(local_start) };
            let rect = LogicalRect { origin: LogicalPoint { inline: self.bfc_inline_offset + inline_pos, block: band_y_bfc }, size: LogicalSize { inline: outer_w, block: outer_h } };
            self.exclusions.add_float(FloatExclusion { rect, side });
            let (rel_x, rel_y) = relative_offset(style, self.content_inline, self.definite_content_block);
            let (x, y) = (self.content_origin_x + inline_pos + margins[3] + rel_x, self.content_origin_y + band_y + margins[0] + rel_y);
            let x_rel_padding = self.padding_left + inline_pos + margins[3] + rel_x;
            let y_rel_padding = self.padding_top + band_y + margins[0] + rel_y;
            self.translate_oof_candidates(oof_mark, border_edges, border_w, x_rel_padding, y_rel_padding);
            self.inline_line = None;
            place_fragment(self.ctx, fragment, x, y);
            self.ctx.fragments.append_child(self.container_frag, fragment);
            if style.position == PositionKind::Sticky {
                let cb_rect = container_padding_rect(self.ctx, self.container_frag);
                let scroll = self.ctx.scroll_container_fragment(child);
                crate::fc::replaced_oof::record_sticky_constraint_in(self.ctx, fragment, style, cb_rect, Some(self.container_frag), scroll);
            }
            let cmin = intrinsic.min_content.max(0.0) + pb_inline + margins[1] + margins[3];
            let cmax = intrinsic.max_content.max(intrinsic.min_content).max(0.0) + pb_inline + margins[1] + margins[3];
            self.intrinsic.add(style, cmin, cmax);
            self.include_child(fragment, style.direction);
        }

        fn layout_float_box(&mut self, child: BoxId, _kind: BoxKind, space: &ConstraintSpace, content_width: f32, pb_inline: f32) -> (FragmentId, IntrinsicSizes) {
            let mut space = space.clone();
            let border_width = (content_width + pb_inline).max(0.0);
            space.available.inline = border_width;
            space.pct_inline = Some(border_width);
            space.fixed_inline = Some(border_width);
            space.used_inline = Some(content_width.max(0.0));
            layout_box_intrinsic(self.ctx, child, &space, self.exclusions)
        }

        fn layout_in_flow(&mut self, child: BoxId, style: &BoxStyle, kind: BoxKind) {
            let edges = resolve_edges(style, self.content_inline);
            let top_margin = edges.margin[0].unwrap_or(0.0);
            let left_margin = edges.margin[3].unwrap_or(0.0);
            let right_margin = edges.margin[1].unwrap_or(0.0);
            let base_pending = self.pending;
            let mut provisional = base_pending;
            provisional.append(top_margin);
            let provisional_top = self.cursor + provisional.sum();
            let mut space = self.child_space();
            space.fragmentainer_offset = self.bfc_block_offset + provisional_top;
            space.bfc_inline_offset = self.bfc_inline_offset + left_margin;
            space.bfc_container_inline = self.bfc_container_inline;
            let avoid_floats = kind == BoxKind::Replaced || establishes_bfc(style);
            if establishes_bfc(style) && !self.exclusions.is_empty() {
                let mb_top = self.cursor + base_pending.sum();
                let (band_start, band_end) = self.exclusions.available_band(self.bfc_block_offset + mb_top, 1.0, self.bfc_container_inline);
                let local_start = (band_start - self.bfc_inline_offset).clamp(0.0, self.content_inline);
                let local_end = (band_end - self.bfc_inline_offset).clamp(local_start, self.content_inline);
                let available = (local_end - local_start - left_margin - right_margin).max(0.0);
                space.available.inline = available;
                space.fixed_inline = Some(available);
                space.pct_inline = Some(available);
            }
            let oof_mark = self.ctx.oof_candidates.len();
            let (fragment, intrinsic) = layout_box_intrinsic(self.ctx, child, &space, self.exclusions);
            let Some(fragment_ref) = self.ctx.fragments.get(fragment) else { return };
            let mut margin = fragment_ref.margin(self.ctx.fragments);
            let border_rect = fragment_ref.border_rect;
            let border_edges = fragment_ref.border(self.ctx.fragments);
            let has_auto_inline_margin = matches!(style.margin[3], LengthPctAuto::Auto) || matches!(style.margin[1], LengthPctAuto::Auto);
            let width_definite = space.used_inline.is_some() || style.width.resolve(Some(self.content_inline)).filter(|v| v.is_finite()).is_some();
            if has_auto_inline_margin && (kind == BoxKind::Replaced || width_definite) {
                let left = edges.margin[3];
                let right = edges.margin[1];
                let top = edges.margin[0].unwrap_or(0.0);
                let bottom = edges.margin[2].unwrap_or(0.0);
                let (ml, mr) = match (left, right) {
                    (Some(l), Some(r)) => (l, r),
                    _ => {
                        let free = self.content_inline - border_rect.width - left.unwrap_or(0.0) - right.unwrap_or(0.0);
                        solve_auto_margins(left, right, free, self.direction)
                    }
                };
                margin = PhysicalEdges { top, right: mr, bottom, left: ml };
                self.ctx.fragments.set_margin(fragment, margin);
            }
            let outer_w = (border_rect.width + margin.left + margin.right).max(0.0);
            let outer_h = (border_rect.height + margin.top + margin.bottom).max(0.0);
            let mut combined_pending = base_pending;
            combined_pending.append(margin.top);
            let pre_clear_top = self.cursor + combined_pending.sum();
            let mut border_top = pre_clear_top;
            let (clear_left, clear_right) = clear_flags(style.clear);
            if clear_left || clear_right {
                border_top = self.exclusions.clearance_offset(clear_left, clear_right, self.bfc_block_offset + border_top) - self.bfc_block_offset;
            }
            let has_clearance = border_top > pre_clear_top;
            let self_collapsing = matches!(kind, BoxKind::Block | BoxKind::AnonymousBlock) && is_self_collapsing(style, &border_rect, &edges);
            let mut placed_border_top = border_top;
            let mut inline_shift = 0.0;
            if avoid_floats {
                let mb_top = border_top - margin.top;
                let (band_y_bfc, band_start_bfc, _) = self.exclusions.find_band_for_box(self.bfc_block_offset + mb_top, outer_w, outer_h, self.bfc_container_inline);
                placed_border_top = (band_y_bfc - self.bfc_block_offset) + margin.top;
                inline_shift = (band_start_bfc - self.bfc_inline_offset).max(0.0);
            }
            let mut advance_cursor = true;
            if has_clearance {
                self.collapse_top_open = false;
            } else if self.collapse_top_open {
                if self_collapsing {
                    self.pending = combined_pending;
                    self.pending.append(margin.bottom);
                    placed_border_top = 0.0;
                    advance_cursor = false;
                } else {
                    self.collapsed_top.combine(combined_pending);
                    self.pending = MarginStrut::default();
                    self.collapse_top_open = false;
                    if !avoid_floats {
                        placed_border_top = 0.0;
                    } else {
                        placed_border_top -= margin.top;
                    }
                }
            }
            let (rel_x, rel_y) = relative_offset(style, self.content_inline, self.definite_content_block);
            let (x, y) = (self.content_origin_x + inline_shift + margin.left + rel_x, self.content_origin_y + placed_border_top + rel_y);
            let x_rel_padding = self.padding_left + inline_shift + margin.left + rel_x;
            let y_rel_padding = self.padding_top + placed_border_top + rel_y;
            self.translate_oof_candidates(oof_mark, border_edges, border_rect.width, x_rel_padding, y_rel_padding);
            place_fragment(self.ctx, fragment, x, y);
            self.ctx.fragments.append_child(self.container_frag, fragment);
            if advance_cursor {
                if self_collapsing {
                    self.pending = combined_pending;
                    self.pending.append(margin.bottom);
                } else {
                    self.cursor = placed_border_top + border_rect.height.max(0.0);
                    self.pending = MarginStrut::default();
                    self.pending.append(margin.bottom);
                }
            }
            if style.position == PositionKind::Sticky {
                let cb_rect = container_padding_rect(self.ctx, self.container_frag);
                let scroll = self.ctx.scroll_container_fragment(child);
                crate::fc::replaced_oof::record_sticky_constraint_in(self.ctx, fragment, style, cb_rect, Some(self.container_frag), scroll);
            }
            self.update_baselines(fragment);
            self.include_child(fragment, style.direction);
            if kind == BoxKind::AnonymousBlock {
                let used = inline_line_used_width(self.ctx, fragment).unwrap_or(0.0);
                self.inline_line = Some((placed_border_top, used));
            } else {
                self.inline_line = None;
            }
            let outer_pb = inline_extent(&edges);
            let outer_m = margin.left + margin.right;
            let cmin = intrinsic.min_content.max(0.0) + outer_pb + outer_m;
            let cmax = intrinsic.max_content.max(intrinsic.min_content).max(0.0) + outer_pb + outer_m;
            self.intrinsic.add(style, cmin, cmax);
        }

        fn update_baselines(&mut self, fragment_id: FragmentId) {
            let Some((base, last, y)) = self.ctx.fragments.get(fragment_id).map(|f| {
                (f.first_baseline().or(f.last_baseline()), f.last_baseline().or(f.first_baseline()), f.border_rect.y)
            }) else { return };
            if let Some(base) = base {
                if self.first_baseline.is_none() { self.first_baseline = Some(y + base); }
                self.last_baseline = last.map(|value| y + value);
            }
        }

        fn include_child(&mut self, fragment_id: FragmentId, direction: Direction) {
            let Some(fragment) = self.ctx.fragments.get(fragment_id) else { return };
            let (border, margin, ink, scroll) = (fragment.border_rect, fragment.margin(self.ctx.fragments), fragment.ink_overflow(self.ctx.fragments), fragment.scroll_overflow(self.ctx.fragments));
            let ink_parent = if ink == border { border } else { PhysicalRect { x: border.x + ink.x, y: border.y + ink.y, width: ink.width, height: ink.height } };
            self.ink = union_rect(self.ink, ink_parent);
            let (left, right) = if direction == Direction::Rtl {
                let right = border.x + border.width;
                (right - scroll.width, right)
            } else {
                (border.x, border.x + scroll.width)
            };
            self.min_x = self.min_x.min(left);
            self.max_x = self.max_x.max(right).max(border.x + border.width + margin.right);
            self.max_y = self.max_y.max(border.y + scroll.height).max(border.y + border.height + margin.bottom);
        }
    }

    fn measure_box(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        ctx.measure_intrinsic(box_id, space)
    }

    fn inline_line_used_width(ctx: &LayoutCtx<'_>, fragment: FragmentId) -> Option<f32> {
        let fragment_ref = ctx.fragments.get(fragment)?;
        let line = ctx.fragments.lines_for(fragment_ref).last()?;
        let mut used = 0.0f32;
        for item in ctx.fragments.line_items(line) {
            match item {
                LineItem::TextRun { x, width, .. } => used = used.max(*x + *width),
                LineItem::InlineBoxDecoration { rect, .. } => used = used.max(rect.x + rect.width),
                LineItem::AtomicBox { fragment_id, x, .. } => {
                    let width = ctx.fragments.get(*fragment_id).map_or(0.0, |f| f.border_rect.width);
                    used = used.max(*x + width);
                }
            }
        }
        Some(used)
    }

    fn container_padding_rect(ctx: &LayoutCtx<'_>, frag: FragmentId) -> PhysicalRect {
        ctx.fragments.get(frag).map(|f| {
            let b = f.border(ctx.fragments);
            let p = f.padding_rect(ctx.fragments);
            PhysicalRect { x: b.left, y: b.top, width: p.width, height: p.height }
        }).unwrap_or_default()
    }

    fn is_self_collapsing(style: &BoxStyle, border_rect: &PhysicalRect, edges: &ResolvedEdges) -> bool {
        border_rect.height <= 0.0
            && (style.height.is_auto() || matches!(style.height, LengthPctAuto::Px(px) if px == 0.0))
            && (matches!(style.min_height, LengthPctAuto::Auto)
                || matches!(style.min_height, LengthPctAuto::Px(px) if px == 0.0))
            && edges.border[0] == 0.0 && edges.border[2] == 0.0
            && edges.padding[0] == 0.0 && edges.padding[2] == 0.0
            && !establishes_bfc(style)
            && !matches!(style.display, DisplayMode::Table | DisplayMode::InlineTable | DisplayMode::TableRowGroup | DisplayMode::TableRow | DisplayMode::TableCell)
    }

    fn layout_box_intrinsic(
        ctx: &mut LayoutCtx<'_>,
        box_id: BoxId,
        space: &ConstraintSpace,
        exclusions: &mut ExclusionSpace,
    ) -> (FragmentId, IntrinsicSizes) {
        let fragment = ctx.layout_child(box_id, space, exclusions);
        let w = ctx
            .fragments
            .get(fragment)
            .map_or(0.0, |f| f.border_rect.width);
        (
            fragment,
            IntrinsicSizes {
                min_content: w,
                max_content: w,
            },
        )
    }

    fn overflow_establishes_bfc(mode: OverflowMode) -> bool {
        matches!(mode, OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto)
    }

    fn establishes_bfc(style: &BoxStyle) -> bool {
        if overflow_establishes_bfc(style.overflow_x) || overflow_establishes_bfc(style.overflow_y) { return true; }
        if style.float != FloatSide::None { return true; }
        if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) { return true; }
        if style.has_contain_cb() { return true; }
        matches!(style.display, DisplayMode::InlineBlock | DisplayMode::FlowRoot | DisplayMode::TableCell | DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid | DisplayMode::Table | DisplayMode::InlineTable)
    }

    fn is_root_element_box(ctx: &LayoutCtx<'_>, box_id: BoxId, node_id: Option<wave_dom::NodeId>) -> bool {
        if Some(box_id) == ctx.boxes.root() { return true; }
        let Some(doc) = ctx.doc else { return false };
        node_id.and_then(|id| doc.element(id)).is_some_and(|el| &*el.local_name == "html")
    }

    fn is_oof(style: &BoxStyle) -> bool { matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) }
    fn clips_overflow(style: &BoxStyle) -> bool { style.overflow_x != OverflowMode::Visible || style.overflow_y != OverflowMode::Visible || style.clips_paint_contain() || style.has_contain_cb() }
    fn inline_basis(space: &ConstraintSpace) -> f32 { space.pct_inline.unwrap_or(space.available.inline).max(0.0) }
    fn height_basis(space: &ConstraintSpace) -> Option<f32> { if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { space.pct_block } }

    fn resolve_edges(style: &BoxStyle, basis: f32) -> ResolvedEdges {
        ResolvedEdges {
            padding: style.padding.map(|value| value.resolve_or_zero(Some(basis)).max(0.0)),
            border: style.border.map(|value| value.max(0.0)),
            margin: style.margin.map(|value| value.resolve(Some(basis))),
        }
    }

    fn inline_extent(edges: &ResolvedEdges) -> f32 { edges.padding[1] + edges.padding[3] + edges.border[1] + edges.border[3] }
    fn block_extent(edges: &ResolvedEdges) -> f32 { edges.padding[0] + edges.padding[2] + edges.border[0] + edges.border[2] }

    fn to_content_size(value: f32, extra: f32, sizing: BoxSizing) -> f32 {
        match sizing { BoxSizing::BorderBox => (value.max(0.0) - extra).max(0.0), BoxSizing::ContentBox => value.max(0.0) }
    }

    fn bound_content(value: LengthPctAuto, basis: Option<f32>, extra: f32, sizing: BoxSizing) -> Option<f32> {
        value.resolve(basis).map(|resolved| to_content_size(resolved, extra, sizing))
    }

    fn resolve_inline(style: &BoxStyle, space: &ConstraintSpace, edges: &ResolvedEdges, forced: Option<f32>, intrinsic: Option<IntrinsicSizes>) -> InlinePlan {
        let basis = inline_basis(space);
        let pb_inline = inline_extent(edges);
        let min = bound_content(style.min_width, Some(basis), pb_inline, style.box_sizing).unwrap_or(0.0).max(0.0);
        let max = bound_content(style.max_width, Some(basis), pb_inline, style.box_sizing).unwrap_or(f32::INFINITY).max(min);
        if let Some(content) = forced {
            return InlinePlan { content: content.max(min).min(max).max(0.0), margin_left: edges.margin[3].unwrap_or(0.0), margin_right: edges.margin[1].unwrap_or(0.0) };
        }
        let (left, right) = (edges.margin[3], edges.margin[1]);
        let intrinsic_keyword = matches!(style.width, LengthPctAuto::MinContent | LengthPctAuto::MaxContent | LengthPctAuto::FitContent);
        let Some(explicit) = bound_content(style.width, Some(basis), pb_inline, style.box_sizing) else {
            let available = (basis - left.unwrap_or(0.0) - right.unwrap_or(0.0) - pb_inline).max(0.0);
            let content = match (style.width, intrinsic) {
                (LengthPctAuto::MinContent, Some(sizes)) => sizes.min_content,
                (LengthPctAuto::MaxContent, Some(sizes)) => sizes.max_content,
                (LengthPctAuto::FitContent, Some(sizes)) => sizes.max_content.min(available).max(sizes.min_content),
                _ => available,
            };
            let content = content.max(min).min(max).max(0.0);
            if intrinsic_keyword {
                let free = basis - (content + pb_inline) - left.unwrap_or(0.0) - right.unwrap_or(0.0);
                let (margin_left, margin_right) = solve_auto_margins(left, right, free, space.direction);
                return InlinePlan { content, margin_left, margin_right };
            }
            return InlinePlan { content, margin_left: left.unwrap_or(0.0), margin_right: right.unwrap_or(0.0) };
        };
        let content = explicit.max(min).min(max).max(0.0);
        let free = basis - (content + pb_inline) - left.unwrap_or(0.0) - right.unwrap_or(0.0);
        let (margin_left, margin_right) = solve_auto_margins(left, right, free, space.direction);
        InlinePlan { content, margin_left, margin_right }
    }

    pub(crate) fn ratio_border_box(style: &BoxStyle) -> bool {
        style.box_sizing == BoxSizing::BorderBox && !style.aspect_ratio_auto()
    }

    pub(crate) fn ratio_inline_from_block(ratio: f32, block: f32, pb_inline: f32, pb_block: f32, vertical: bool, border_box: bool) -> f32 {
        if border_box {
            let inline = if vertical { (block + pb_block) / ratio } else { (block + pb_block) * ratio };
            (inline - pb_inline).max(0.0)
        } else if vertical {
            block / ratio
        } else {
            block * ratio
        }
    }

    pub(crate) fn ratio_block_from_inline(ratio: f32, inline: f32, pb_inline: f32, pb_block: f32, vertical: bool, border_box: bool) -> f32 {
        if border_box {
            let block = if vertical { (inline + pb_inline) * ratio } else { (inline + pb_inline) / ratio };
            (block - pb_block).max(0.0)
        } else if vertical {
            inline * ratio
        } else {
            inline / ratio
        }
    }

    pub(crate) fn solve_auto_margins(left: Option<f32>, right: Option<f32>, free: f32, direction: Direction) -> (f32, f32) {
        match (left, right) {
            (None, None) if free >= 0.0 => (free * 0.5, free * 0.5),
            (None, None) if direction == Direction::Rtl => (free, 0.0),
            (None, None) => (0.0, free),
            (None, Some(value)) => (free, value),
            (Some(value), None) => (value, free),
            (Some(left), Some(right)) if direction == Direction::Rtl => (left + free, right),
            (Some(left), Some(right)) => (left, right + free),
        }
    }

    fn finalize_intrinsic(style: &BoxStyle, basis: Option<f32>, pb_inline: f32, accum: IntrinsicAccum) -> IntrinsicSizes {
        let explicit = bound_content(style.width, basis, pb_inline, style.box_sizing);
        let (mut min, mut max) = match explicit { Some(width) => (width, width), None => (accum.min, accum.max.max(accum.min)) };
        let min_w = bound_content(style.min_width, basis, pb_inline, style.box_sizing).unwrap_or(0.0).max(0.0);
        let max_w = bound_content(style.max_width, basis, pb_inline, style.box_sizing).unwrap_or(f32::INFINITY).max(min_w);
        min = min.max(min_w).min(max_w).max(0.0);
        max = max.max(min).max(min_w).min(max_w).max(min);
        IntrinsicSizes { min_content: min, max_content: max }
    }

    fn clear_flags(clear: ClearSide) -> (bool, bool) {
        match clear { ClearSide::Left => (true, false), ClearSide::Right => (false, true), ClearSide::Both => (true, true), ClearSide::None => (false, false) }
    }

    fn relative_offset(style: &BoxStyle, cb_inline: f32, cb_block: Option<f32>) -> (f32, f32) {
        if style.position != PositionKind::Relative { return (0.0, 0.0); }
        let [top, right, bottom, left] = style.inset;
        let (left, right) = (left.resolve(Some(cb_inline)), right.resolve(Some(cb_inline)));
        let (top, bottom) = (top.resolve(cb_block), bottom.resolve(cb_block));
        let x = match style.direction { Direction::Ltr => left.or(right.map(|value| -value)), Direction::Rtl => right.map(|value| -value).or(left) }.unwrap_or(0.0);
        let y = top.or(bottom.map(|value| -value)).unwrap_or(0.0);
        (x, y)
    }

    fn place_fragment(ctx: &mut LayoutCtx<'_>, fragment_id: FragmentId, x: f32, y: f32) {
        let Some(fragment) = ctx.fragments.get(fragment_id) else { return };
        let old = fragment.border_rect;
        let ink = fragment.ink_overflow(ctx.fragments);
        let local_ink = if ink == old { PhysicalRect { x: 0.0, y: 0.0, width: old.width, height: old.height } } else { ink };
        if let Some(fragment) = ctx.fragments.get_mut(fragment_id) {
            fragment.border_rect.x = x;
            fragment.border_rect.y = y;
        }
        ctx.fragments.set_ink_overflow(fragment_id, local_ink);
    }

    fn edges_to_physical([top, right, bottom, left]: [f32; 4]) -> PhysicalEdges { PhysicalEdges { top, right, bottom, left } }

    fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
        let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
        let (x1, y1) = ((a.x + a.width).max(b.x + b.width), (a.y + a.height).max(b.y + b.height));
        PhysicalRect { x: x0, y: y0, width: (x1 - x0).max(0.0), height: (y1 - y0).max(0.0) }
    }

    #[cfg(test)]
    #[rustfmt::skip]
    mod tests {
        use super::*;
        use crate::box_tree::BoxTree;
        use crate::fragment::{Fragment, FragmentTree, LayoutCache};
        use crate::geometry::WritingMode;
        use crate::style_extract::LengthPct;
        use wave_text::TextContext;

        macro_rules! style { ($($field:ident: $value:expr),* $(,)?) => { BoxStyle { $($field: $value,)* ..BoxStyle::default() } }; }
        fn p(value: f32) -> LengthPctAuto { LengthPctAuto::Px(value) }
        fn lp(value: f32) -> LengthPct { LengthPct::Px(value) }
        fn alloc(tree: &mut BoxTree, parent: Option<BoxId>, kind: BoxKind, style: BoxStyle) -> BoxId {
            let id = tree.alloc_box_with_style(kind, None, style);
            if let Some(parent) = parent { tree.append_child(parent, id); }
            id
        }
        fn viewport() -> ConstraintSpace { ConstraintSpace::for_viewport(800.0, 600.0, WritingMode::HorizontalTb, Direction::Ltr, false) }
        struct Run { fragments: FragmentTree, root: FragmentId, oof: Vec<OofCandidate> }
        fn run(boxes: &BoxTree, root_box: BoxId, space: &ConstraintSpace) -> Run {
            let (mut text, mut fragments, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
            let mut exclusions = ExclusionSpace::new();
            let mut ctx = LayoutCtx::new(None, boxes, &mut text, &mut fragments, &mut cache);
            let root = layout_block(&mut ctx, root_box, space, &mut exclusions);
            let oof = ctx.oof_candidates.clone();
            drop(ctx);
            Run { fragments, root, oof }
        }
        fn find(fragments: &FragmentTree, root: FragmentId, box_id: BoxId) -> Fragment {
            let mut stack = vec![root];
            while let Some(id) = stack.pop() {
                let fragment = *fragments.get(id).expect("fragment");
                if fragment.box_id == box_id { return fragment; }
                stack.extend(fragments.children(id));
            }
            panic!("missing fragment for box");
        }
        fn close(actual: f32, expected: f32) { assert!((actual - expected).abs() < 1e-3, "expected {expected}, got {actual}"); }
        fn rect(fragment: Fragment, x: f32, y: f32, width: f32, height: f32) {
            close(fragment.border_rect.x, x); close(fragment.border_rect.y, y);
            close(fragment.border_rect.width, width); close(fragment.border_rect.height, height);
        }

        #[test]
        fn auto_width_and_border_box_auto_margins_center() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! {
                width: p(200.0), height: p(50.0), box_sizing: BoxSizing::BorderBox,
                padding: [lp(10.0); 4], border: [5.0; 4],
                margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto]
            });
            let result = run(&tree, root, &viewport());
            let fragment = find(&result.fragments, result.root, root);
            rect(fragment, 300.0, 0.0, 200.0, 50.0);
            let margin = fragment.margin(&result.fragments);
            close(margin.left, 300.0); close(margin.right, 300.0);
            close(fragment.content_rect(&result.fragments).width, 170.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! {
                width: LengthPctAuto::Auto, height: p(20.0), padding: [lp(10.0); 4],
                border: [5.0; 4], margin: [p(0.0), p(10.0), p(0.0), p(20.0)]
            });
            let result = run(&tree, root, &viewport());
            let fragment = find(&result.fragments, result.root, root);
            rect(fragment, 20.0, 0.0, 770.0, 50.0);
            close(fragment.content_rect(&result.fragments).width, 740.0);
            close(fragment.content_rect(&result.fragments).height, 20.0);
        }

        #[test]
        fn vertical_margins_collapse_positive_negative_and_mixed() {
            let cases = [(20.0, 30.0, 30.0), (-10.0, -20.0, -20.0), (20.0, -8.0, 12.0)];
            for (bottom, top, gap) in cases {
                let mut tree = BoxTree::new();
                let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(300.0) });
                let first = alloc(&mut tree, Some(root), BoxKind::Block, style! { height: p(10.0), margin: [p(0.0), p(0.0), p(bottom), p(0.0)] });
                let second = alloc(&mut tree, Some(root), BoxKind::Block, style! { height: p(10.0), margin: [p(top), p(0.0), p(0.0), p(0.0)] });
                let result = run(&tree, root, &viewport());
                close(find(&result.fragments, result.root, first).border_rect.y, 0.0);
                close(find(&result.fragments, result.root, second).border_rect.y, 10.0 + gap);
                close(find(&result.fragments, result.root, root).border_rect.height, (20.0 + gap).max(0.0));
            }
        }

        #[test]
        fn left_and_right_floats_clearance_and_bfc_enclosure() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(300.0) });
            let left = alloc(&mut tree, Some(root), BoxKind::Block, style! { float: FloatSide::Left, width: p(80.0), height: p(40.0) });
            let right = alloc(&mut tree, Some(root), BoxKind::Block, style! { float: FloatSide::Right, width: p(60.0), height: p(30.0) });
            let cleared = alloc(&mut tree, Some(root), BoxKind::Block, style! { clear: ClearSide::Both, width: p(50.0), height: p(10.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, left), 0.0, 0.0, 80.0, 40.0);
            rect(find(&result.fragments, result.root, right), 240.0, 0.0, 60.0, 30.0);
            rect(find(&result.fragments, result.root, cleared), 0.0, 40.0, 50.0, 10.0);
            rect(find(&result.fragments, result.root, root), 0.0, 0.0, 300.0, 50.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0), overflow_y: OverflowMode::Hidden });
            alloc(&mut tree, Some(root), BoxKind::Block, style! { float: FloatSide::Left, width: p(80.0), height: p(40.0) });
            let result = run(&tree, root, &viewport());
            close(find(&result.fragments, result.root, root).border_rect.height, 40.0);
        }

        #[test]
        fn replaced_block_avoids_float_overlap() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            alloc(&mut tree, Some(root), BoxKind::Block, style! { float: FloatSide::Left, width: p(120.0), height: p(100.0) });
            let replaced = alloc(&mut tree, Some(root), BoxKind::Replaced, style! { width: p(80.0), height: p(50.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, replaced), 120.0, 0.0, 80.0, 50.0);
            rect(find(&result.fragments, result.root, root), 0.0, 0.0, 200.0, 100.0);
        }

        #[test]
        fn relative_shifts_but_sticky_does_not_and_oof_is_deferred() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let relative = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                position: PositionKind::Relative, width: p(50.0), height: p(20.0),
                inset: [p(5.0), LengthPctAuto::Auto, LengthPctAuto::Auto, p(7.0)]
            });
            let sticky = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                position: PositionKind::Sticky, width: p(50.0), height: p(20.0),
                inset: [p(10.0), LengthPctAuto::Auto, LengthPctAuto::Auto, p(10.0)]
            });
            let absolute = alloc(&mut tree, Some(root), BoxKind::Block, style! { position: PositionKind::Absolute, width: p(30.0), height: p(10.0) });
            let fixed = alloc(&mut tree, Some(root), BoxKind::Block, style! { position: PositionKind::Fixed, width: p(30.0), height: p(10.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, relative), 7.0, 5.0, 50.0, 20.0);
            rect(find(&result.fragments, result.root, sticky), 0.0, 20.0, 50.0, 20.0);
            rect(find(&result.fragments, result.root, root), 0.0, 0.0, 200.0, 40.0);
            assert_eq!(result.oof.len(), 2);
            assert_eq!(result.oof[0].box_id, absolute);
            assert!(!result.oof[0].is_fixed);
            assert_eq!(result.oof[1].box_id, fixed);
            assert!(result.oof[1].is_fixed);
        }

        #[test]
        fn measure_block_sums_floats_and_resets_on_clear() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: LengthPctAuto::Auto });
            alloc(&mut tree, Some(root), BoxKind::Block, style! { float: FloatSide::Left, width: p(50.0), height: p(10.0) });
            alloc(&mut tree, Some(root), BoxKind::Block, style! { float: FloatSide::Left, width: p(30.0), height: p(10.0) });
            alloc(&mut tree, Some(root), BoxKind::Block, style! { float: FloatSide::Left, clear: ClearSide::Both, width: p(40.0), height: p(10.0) });
            let (mut text, mut fragments, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
            let space = viewport();
            let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
            let intrinsic = measure_block(&mut ctx, root, &space);
            close(intrinsic.max_content, 80.0);
            close(intrinsic.min_content, 50.0);

            let mut tree = BoxTree::new();
            let box_id = alloc(&mut tree, None, BoxKind::Block, style! {
                width: p(100.0), box_sizing: BoxSizing::BorderBox, padding: [lp(10.0); 4], border: [5.0; 4]
            });
            let (mut text, mut fragments, mut cache) = (TextContext::new(), FragmentTree::new(), LayoutCache::new());
            let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
            let intrinsic = measure_block(&mut ctx, box_id, &space);
            close(intrinsic.min_content, 70.0);
            close(intrinsic.max_content, 70.0);
        }

        #[test]
        fn parent_and_first_child_top_margins_collapse() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let parent = alloc(&mut tree, Some(root), BoxKind::Block, style! { margin: [p(10.0), p(0.0), p(0.0), p(0.0)] });
            let child = alloc(&mut tree, Some(parent), BoxKind::Block, style! {
                margin: [p(30.0), p(0.0), p(0.0), p(0.0)], height: p(20.0)
            });
            let result = run(&tree, root, &viewport());
            let parent_frag = find(&result.fragments, result.root, parent);
            let child_frag = find(&result.fragments, result.root, child);
            close(parent_frag.border_rect.y, 30.0);
            close(child_frag.border_rect.y, 0.0);
            close(parent_frag.border_rect.height, 20.0);
            close(find(&result.fragments, result.root, root).border_rect.height, 50.0);
        }

        #[test]
        fn empty_self_collapsing_block_propagates_margin_strut() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let first = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                height: p(10.0), margin: [p(0.0), p(0.0), p(20.0), p(0.0)]
            });
            let empty = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                margin: [p(10.0), p(0.0), p(30.0), p(0.0)]
            });
            let last = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                height: p(10.0), margin: [p(5.0), p(0.0), p(0.0), p(0.0)]
            });
            let result = run(&tree, root, &viewport());
            close(find(&result.fragments, result.root, first).border_rect.y, 0.0);
            close(find(&result.fragments, result.root, last).border_rect.y, 40.0);
            close(find(&result.fragments, result.root, root).border_rect.height, 50.0);
            assert!(find(&result.fragments, result.root, empty).border_rect.height <= 0.0);
        }

        #[test]
        fn replaced_block_auto_margins_center() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let replaced = alloc(&mut tree, Some(root), BoxKind::Replaced, style! {
                width: p(40.0), height: p(20.0),
                margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto]
            });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, replaced), 80.0, 0.0, 40.0, 20.0);
        }

        #[test]
        fn float_with_inline_text_lays_out_text_and_encloses_height() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let float = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                float: FloatSide::Left, width: p(80.0)
            });
            let sid = tree.push_style(style! { font_size: 10.0, line_height: Some(12.0) });
            let text = tree.alloc_synthetic_text("hello".into(), sid);
            tree.append_child(float, text);
            let result = run(&tree, root, &viewport());
            let float_frag = find(&result.fragments, result.root, float);
            assert!(float_frag.border_rect.height > 0.0, "float height={}", float_frag.border_rect.height);
            assert!(find(&result.fragments, result.root, root).border_rect.height >= float_frag.border_rect.height);
            assert!(!result.fragments.glyphs().is_empty());
        }

        #[test]
        fn float_clear_moves_below_previous_float() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            alloc(&mut tree, Some(root), BoxKind::Block, style! {
                float: FloatSide::Left, width: p(80.0), height: p(30.0)
            });
            let cleared = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                float: FloatSide::Left, clear: ClearSide::Both, width: p(40.0), height: p(10.0)
            });
            let result = run(&tree, root, &viewport());
            close(find(&result.fragments, result.root, cleared).border_rect.y, 30.0);
        }

        #[test]
        fn nested_non_bfc_floats_use_bfc_coordinates() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! {
                width: p(300.0), display: DisplayMode::Block
            });
            let nested = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                width: p(200.0), margin: [p(20.0), p(0.0), p(0.0), p(10.0)], display: DisplayMode::Block
            });
            alloc(&mut tree, Some(nested), BoxKind::Block, style! {
                float: FloatSide::Left, width: p(80.0), height: p(40.0), display: DisplayMode::Block
            });
            let avoids = alloc(&mut tree, Some(root), BoxKind::Replaced, style! {
                width: p(50.0), height: p(20.0)
            });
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
            let parent = alloc(&mut tree, Some(root), BoxKind::Block, style! { height: p(20.0) });
            alloc(&mut tree, Some(parent), BoxKind::Block, style! { height: p(10.0), margin: [p(0.0), p(0.0), p(30.0), p(0.0)] });
            let sibling = alloc(&mut tree, Some(root), BoxKind::Block, style! { height: p(10.0) });
            let result = run(&tree, root, &viewport());
            close(find(&result.fragments, result.root, parent).border_rect.height, 20.0);
            close(find(&result.fragments, result.root, sibling).border_rect.y, 20.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let parent = alloc(&mut tree, Some(root), BoxKind::Block, style! { min_height: p(40.0) });
            alloc(&mut tree, Some(parent), BoxKind::Block, style! { height: p(10.0), margin: [p(0.0), p(0.0), p(30.0), p(0.0)] });
            let sibling = alloc(&mut tree, Some(root), BoxKind::Block, style! { height: p(10.0) });
            let result = run(&tree, root, &viewport());
            close(find(&result.fragments, result.root, parent).border_rect.height, 40.0);
            close(find(&result.fragments, result.root, sibling).border_rect.y, 40.0);
        }

        #[test]
        fn explicit_zero_height_empty_block_self_collapses() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            alloc(&mut tree, Some(root), BoxKind::Block, style! { height: p(10.0), margin: [p(0.0), p(0.0), p(20.0), p(0.0)] });
            alloc(&mut tree, Some(root), BoxKind::Block, style! { height: p(0.0), margin: [p(10.0), p(0.0), p(30.0), p(0.0)] });
            let last = alloc(&mut tree, Some(root), BoxKind::Block, style! { height: p(10.0), margin: [p(5.0), p(0.0), p(0.0), p(0.0)] });
            let result = run(&tree, root, &viewport());
            close(find(&result.fragments, result.root, last).border_rect.y, 40.0);
            close(find(&result.fragments, result.root, root).border_rect.height, 50.0);
        }

        #[test]
        fn overflow_clip_does_not_establish_a_bfc() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let nested = alloc(&mut tree, Some(root), BoxKind::Block, style! { width: p(150.0), overflow_x: OverflowMode::Clip });
            alloc(&mut tree, Some(nested), BoxKind::Block, style! { float: FloatSide::Left, width: p(80.0), height: p(40.0) });
            let result = run(&tree, root, &viewport());
            close(find(&result.fragments, result.root, nested).border_rect.height, 0.0);
            close(find(&result.fragments, result.root, root).border_rect.height, 40.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let nested = alloc(&mut tree, Some(root), BoxKind::Block, style! { width: p(150.0), overflow_x: OverflowMode::Hidden });
            alloc(&mut tree, Some(nested), BoxKind::Block, style! { float: FloatSide::Left, width: p(80.0), height: p(40.0) });
            let result = run(&tree, root, &viewport());
            close(find(&result.fragments, result.root, nested).border_rect.height, 40.0);
        }

        #[test]
        fn oof_static_position_bubbles_translated_and_mirrors_rtl() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0), height: p(100.0), position: PositionKind::Relative, overflow_y: OverflowMode::Hidden });
            let wrapper = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                margin: [p(30.0), p(0.0), p(0.0), p(20.0)], padding: [lp(7.0), lp(0.0), lp(0.0), lp(5.0)],
                border: [2.0, 0.0, 0.0, 3.0], height: p(50.0)
            });
            let abs = alloc(&mut tree, Some(wrapper), BoxKind::Block, style! { position: PositionKind::Absolute, width: p(10.0), height: p(10.0) });
            let result = run(&tree, root, &viewport());
            assert_eq!(result.oof.len(), 1);
            assert_eq!(result.oof[0].box_id, abs);
            close(result.oof[0].static_pos.inline_offset, 28.0);
            close(result.oof[0].static_pos.block_offset, 39.0);

            for (direction, expected) in [(Direction::Ltr, 6.0), (Direction::Rtl, 4.0)] {
                let mut tree = BoxTree::new();
                let root = alloc(&mut tree, None, BoxKind::Block, style! {
                    width: p(200.0), height: p(100.0), position: PositionKind::Relative, overflow_y: OverflowMode::Hidden,
                    direction: direction, padding: [lp(0.0), lp(4.0), lp(0.0), lp(6.0)]
                });
                alloc(&mut tree, Some(root), BoxKind::Block, style! { position: PositionKind::Absolute, width: p(30.0), height: p(10.0) });
                let result = run(&tree, root, &viewport());
                assert_eq!(result.oof.len(), 1);
                close(result.oof[0].static_pos.inline_offset, expected);
            }
        }

        #[test]
        fn non_replaced_aspect_ratio_transfers_content_box_axis() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, style! { width: p(100.0), aspect_ratio: Some(2.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 100.0, 50.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, style! { height: p(60.0), aspect_ratio: Some(2.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 120.0, 60.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, style! { width: p(100.0), max_height: p(30.0), aspect_ratio: Some(2.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 100.0, 30.0);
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
                let child = alloc(&mut tree, Some(root), kind, style! {
                    display: display, width: p(80.0), height: p(20.0),
                    margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto]
                });
                let result = run(&tree, root, &viewport());
                let fragment = find(&result.fragments, result.root, child);
                close(fragment.border_rect.x, 60.0);
                close(fragment.border_rect.width, 80.0);
            }
        }

        #[test]
        fn float_after_anonymous_inline_block_starts_at_line_top_beside_content() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let anon = alloc(&mut tree, Some(root), BoxKind::AnonymousBlock, style! { font_size: 10.0, line_height: Some(12.0) });
            let sid = tree.push_style(style! { font_size: 10.0, line_height: Some(12.0) });
            let text = tree.alloc_synthetic_text("hi".into(), sid);
            tree.append_child(anon, text);
            let float = alloc(&mut tree, Some(root), BoxKind::Block, style! { float: FloatSide::Left, width: p(50.0), height: p(10.0) });
            let result = run(&tree, root, &viewport());
            let fragment = find(&result.fragments, result.root, float);
            close(fragment.border_rect.y, 0.0);
            close(fragment.border_rect.x, 12.0);
        }

        #[test]
        fn aspect_ratio_auto_height_grows_to_content_before_bounds() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, style! { width: p(10.0), aspect_ratio: Some(2.0) });
            alloc(&mut tree, Some(child), BoxKind::Block, style! { height: p(40.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 10.0, 40.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                width: p(10.0), aspect_ratio: Some(2.0), max_height: p(20.0)
            });
            alloc(&mut tree, Some(child), BoxKind::Block, style! { height: p(40.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 10.0, 20.0);
        }

        #[test]
        fn block_width_and_margins_use_containing_block_direction() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(300.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                width: p(200.0), height: p(10.0), direction: Direction::Rtl,
                margin: [p(0.0); 4]
            });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 200.0, 10.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(300.0) });
            let mid = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                width: p(300.0), height: p(10.0), direction: Direction::Rtl,
                margin: [p(0.0); 4]
            });
            let leaf = alloc(&mut tree, Some(mid), BoxKind::Block, style! {
                width: p(200.0), height: p(10.0), margin: [p(0.0); 4]
            });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, leaf), 100.0, 0.0, 200.0, 10.0);
        }

        #[test]
        fn replaced_auto_margin_overflow_uses_containing_block_direction() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! {
                width: p(200.0), direction: Direction::Rtl
            });
            let child = alloc(&mut tree, Some(root), BoxKind::Replaced, style! {
                width: p(250.0), height: p(20.0), margin: [LengthPctAuto::Auto; 4]
            });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), -50.0, 0.0, 250.0, 20.0);
        }

        #[test]
        fn block_clips_paint_contain_sets_clips_overflow() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! {
                width: p(200.0), flags: crate::style_extract::FLAG_CLIPS_PAINT_CONTAIN
            });
            let result = run(&tree, root, &viewport());
            assert!(find(&result.fragments, result.root, root).clips_overflow());
        }

        #[test]
        fn non_replaced_aspect_ratio_border_box_uses_border_edges() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                width: p(100.0), border: [20.0; 4], box_sizing: BoxSizing::BorderBox, aspect_ratio: Some(2.0)
            });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 100.0, 50.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                width: p(100.0), border: [20.0; 4], box_sizing: BoxSizing::BorderBox,
                aspect_ratio: Some(2.0), flags: crate::style_extract::FLAG_ASPECT_RATIO_AUTO
            });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 100.0, 70.0);
        }

        #[test]
        fn aspect_ratio_auto_block_min_honors_overflow_and_min_height() {
            let run_child = |extra: &str| {
                let mut tree = BoxTree::new();
                let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
                let child = match extra {
                    "hidden" => alloc(&mut tree, Some(root), BoxKind::Block, style! {
                        width: p(100.0), aspect_ratio: Some(1.0), overflow_y: OverflowMode::Hidden
                    }),
                    "min-zero" => alloc(&mut tree, Some(root), BoxKind::Block, style! {
                        width: p(100.0), aspect_ratio: Some(1.0), min_height: p(0.0)
                    }),
                    _ => alloc(&mut tree, Some(root), BoxKind::Block, style! {
                        width: p(100.0), aspect_ratio: Some(1.0)
                    }),
                };
                alloc(&mut tree, Some(child), BoxKind::Block, style! { height: p(600.0) });
                let result = run(&tree, root, &viewport());
                find(&result.fragments, result.root, child).border_rect.height
            };
            close(run_child("hidden"), 100.0);
            close(run_child("min-zero"), 100.0);
            close(run_child("visible"), 600.0);
        }

        #[test]
        fn aspect_ratio_re_solves_auto_margins_and_transfers_max_height() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                height: p(100.0), aspect_ratio: Some(1.0),
                margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto]
            });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 50.0, 0.0, 100.0, 100.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                width: LengthPctAuto::MaxContent, max_height: p(100.0), aspect_ratio: Some(1.0)
            });
            alloc(&mut tree, Some(child), BoxKind::Block, style! { width: p(200.0), height: p(200.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 100.0, 100.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                width: LengthPctAuto::MaxContent, min_height: p(100.0), aspect_ratio: Some(1.0)
            });
            alloc(&mut tree, Some(child), BoxKind::Block, style! { width: p(50.0), height: p(50.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 100.0, 100.0);
        }
    }
}
