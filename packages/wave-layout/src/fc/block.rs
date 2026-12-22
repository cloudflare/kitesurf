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
    Direction, IntrinsicSizes, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges,
    PhysicalRect, PhysicalSize, WritingMode,
};
use crate::style_extract::{
    AlignValue, BoxSizing, BoxStyle, ClearSide, DisplayMode, FloatSide, LengthPctAuto,
    OverflowMode, PositionKind, TextAlign,
};
use crate::{BoxId, FragmentId};

pub use inner::{layout_block, measure_block};
pub(crate) use inner::{
    intrinsic_block_basis, clear_flags, logical_place, ratio_block_from_inline, ratio_border_box,
    ratio_inline_from_block, relative_offset, reproject_space, root_effective_mode_dir,
    solve_auto_margins,
};

#[rustfmt::skip]
mod inner {
    use super::*;

    #[derive(Clone, Copy, Debug, Default)]
    struct LogicalMargins { inline_start: Option<f32>, inline_end: Option<f32>, block_start: Option<f32>, block_end: Option<f32> }

    #[derive(Clone, Copy, Debug, Default)]
    struct LogicalResolved { padding: LogicalEdges, border: LogicalEdges, margin: LogicalMargins }

    #[derive(Clone, Copy, Debug, Default)]
    struct ResolvedEdges { padding: [f32; 4], border: [f32; 4], logical: LogicalResolved }

    fn margin_side_indices(mode: WritingMode, dir: Direction) -> (usize, usize, usize, usize) {
        let probe = PhysicalEdges { top: 0.0, right: 1.0, bottom: 2.0, left: 3.0 }.to_logical(mode, dir);
        (probe.inline_start as usize, probe.inline_end as usize, probe.block_start as usize, probe.block_end as usize)
    }

    fn physical_edges_to_logical(edges: PhysicalEdges, mode: WritingMode, dir: Direction) -> LogicalEdges {
        edges.to_logical(mode, dir)
    }

    pub(crate) fn reproject_space(space: &ConstraintSpace, mode: WritingMode, dir: Direction) -> ConstraintSpace {
        if space.writing_mode == mode && space.direction == dir {
            let mut out = space.clone();
            out.orthogonal = false;
            return out;
        }
        let src = space.writing_mode;
        let pick = |width: Option<f32>, height: Option<f32>| {
            if mode.is_vertical() { (height, width) } else { (width, height) }
        };
        let src_phys = |inline: Option<f32>, block: Option<f32>| {
            if src.is_vertical() { (block, inline) } else { (inline, block) }
        };
        let avail = if src.is_vertical() {
            PhysicalSize { width: space.available.block, height: space.available.inline }
        } else {
            PhysicalSize { width: space.available.inline, height: space.available.block }
        };
        let mut out = space.clone();
        out.writing_mode = mode;
        out.direction = dir;
        out.stretch_collapses = (false, false);
        out.quirk_pct_block = false;
        out.orthogonal = mode.is_vertical() != src.is_vertical();
        out.available = avail.to_logical(mode);
        let (pw, ph) = src_phys(space.pct_inline, space.pct_block);
        (out.pct_inline, out.pct_block) = pick(pw, ph);
        let (fw, fh) = src_phys(space.fixed_inline, space.fixed_block);
        (out.fixed_inline, out.fixed_block) = pick(fw, fh);
        let (uw, uh) = src_phys(space.used_inline, space.used_block);
        (out.used_inline, out.used_block) = pick(uw, uh);
        out
    }

    pub(crate) fn logical_place(content_phys: PhysicalSize, origin: (f32, f32), mode: WritingMode, dir: Direction, inline_origin: f32, block_origin: f32, inline_size: f32, block_size: f32) -> PhysicalRect {
        let logical = LogicalRect {
            origin: LogicalPoint { inline: inline_origin, block: block_origin },
            size: LogicalSize { inline: inline_size.max(0.0), block: block_size.max(0.0) },
        };
        let r = logical.to_physical(content_phys, mode, dir);
        PhysicalRect { x: origin.0 + r.x, y: origin.1 + r.y, width: r.width, height: r.height }
    }

    fn physical_shift(block_delta: f32, mode: WritingMode) -> (f32, f32) {
        match mode {
            WritingMode::HorizontalTb => (0.0, block_delta),
            WritingMode::VerticalRl | WritingMode::SidewaysRl => (-block_delta, 0.0),
            WritingMode::VerticalLr | WritingMode::SidewaysLr => (block_delta, 0.0),
        }
    }

    #[derive(Clone, Copy, Debug, Default)]
    struct InlinePlan { content: f32, margin_inline_start: f32, margin_inline_end: f32 }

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

    fn explicit_block_size(style: &BoxStyle, space: &ConstraintSpace, pb_block: f32, mode: WritingMode) -> Option<f32> {
        let basis = height_basis(space);
        let (size, min, max) = if mode.is_vertical() {
            (style.width, style.min_width, style.max_width)
        } else {
            (style.height, style.min_height, style.max_height)
        };
        let min = bound_content(min, basis, pb_block, style.box_sizing).unwrap_or(0.0).max(0.0);
        let max = bound_content(max, basis, pb_block, style.box_sizing).unwrap_or(f32::INFINITY).max(min);
        bound_content(size, basis, pb_block, style.box_sizing).map(|size| size.max(min).min(max))
    }

    /// What percentage heights in a box resolve against while its inline sizes are measured: its
    /// own height, or its container's for an anonymous box, which has no height of its own.
    pub(crate) fn intrinsic_block_basis(kind: BoxKind, style: &BoxStyle, space: &ConstraintSpace, pb_block: f32, mode: WritingMode) -> Option<f32> {
        if kind == BoxKind::AnonymousBlock { return space.pct_block; }
        let from_space = (space.definite_block || space.quirks_mode).then(|| space.pct_block.or(space.fixed_block)).flatten();
        explicit_block_size(style, space, pb_block, mode).or(from_space)
    }

    /// Measure the content-box min-content and max-content inline sizes of a block.
    pub fn measure_block(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        let boxes = ctx.boxes;
        let Some(node) = boxes.get(box_id) else { return IntrinsicSizes::default() };
        let node_style = boxes.style_by_id(node.style_id);
        let mode = node_style.writing_mode;
        let dir = node_style.direction;
        let local_space;
        let space = if space.writing_mode != mode || space.direction != dir {
            local_space = reproject_space(space, mode, dir); &local_space
        } else { space };
        let basis = inline_basis(space);
        let edges = resolve_edges(node_style, basis, mode, dir);
        let pb_inline = logical_inline_extent(&edges);
        let pb_block = logical_block_extent(&edges);
        let explicit_block = explicit_block_size(node_style, space, pb_block, mode);
        let mut child_space = space.clone();
        child_space.pct_block = intrinsic_block_basis(node.kind, node_style, space, pb_block, mode);
        child_space.definite_block = false;
        child_space.orthogonal = false;
        child_space.ignore_preferred_inline = false;
        let mut accum = IntrinsicAccum::default();
        for child in boxes.children(box_id) {
            let Some(child_node) = boxes.get(child) else { continue };
            let child_style = boxes.style_by_id(child_node.style_id);
            if is_oof(child_style) { continue; }
            let intrinsic = measure_box(ctx, child, &child_space);
            let child_edges = resolve_edges(child_style, basis, mode, dir);
            let outer_pb = logical_inline_extent(&child_edges);
            let outer_m = child_edges.logical.margin.inline_start.unwrap_or(0.0) + child_edges.logical.margin.inline_end.unwrap_or(0.0);
            let min = intrinsic.min_content.max(0.0) + outer_pb + outer_m;
            let max = intrinsic.max_content.max(intrinsic.min_content).max(0.0) + outer_pb + outer_m;
            accum.add(child_style, min, max);
        }
        let inline_style = if mode.is_vertical() { node_style.height } else { node_style.width };
        if let (true, Some(ratio), Some(block)) = (inline_style.is_auto(), node_style.aspect_ratio, explicit_block) {
            let border_box = ratio_border_box(node_style);
            let inline = ratio_inline_from_block(ratio, block, pb_inline, pb_block, mode.is_vertical(), border_box);
            (accum.min, accum.max) = (inline, inline);
        }
        finalize_intrinsic(node_style, space.pct_inline, pb_inline, accum, mode, space.ignore_preferred_inline)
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
        let is_root_box = ctx.boxes.root() == Some(box_id) || node.parent.is_none() || is_root_element_box(ctx, box_id, node_id);
        let ignore_table_internal = matches!(
            node.kind,
            BoxKind::TableRowGroup
                | BoxKind::TableHeaderGroup
                | BoxKind::TableFooterGroup
                | BoxKind::TableRow
                | BoxKind::TableColumn
                | BoxKind::TableColumnGroup
        ) || (node.kind == BoxKind::TableCell && node.node_id.is_none());
        let (mode, box_dir) = if ignore_table_internal {
            (space.writing_mode, space.direction)
        } else if is_root_box {
            root_effective_mode_dir(ctx, box_id, style)
        } else {
            (style.writing_mode, style.direction)
        };
        let cb_dir = if is_root_box { box_dir } else { space.direction };
        let mut local_space;
        let space = if space.writing_mode != mode || space.direction != cb_dir {
            local_space = reproject_space(space, mode, cb_dir);
            if is_root_box { local_space.orthogonal = false; }
            &local_space
        } else { space };
        let basis = inline_basis(space);
        let mut edges = resolve_edges(style, basis, mode, cb_dir);
        if let (Some(border), BoxKind::TableCell) = (space.border_override, node.kind) {
            edges.border = border;
            edges.logical.border = physical_edges_to_logical(edges_to_physical(border), mode, cb_dir);
        }
        let (padding, border) = (edges.padding, edges.border);
        let (pb_inline, pb_block) = (logical_inline_extent(&edges), logical_block_extent(&edges));
        let inline_style = if mode.is_vertical() { style.height } else { style.width };
        let block_style = if mode.is_vertical() { style.width } else { style.height };
        let min_inline_style = if mode.is_vertical() { style.min_height } else { style.min_width };
        let max_inline_style = if mode.is_vertical() { style.max_height } else { style.max_width };
        let min_block_style = if mode.is_vertical() { style.min_width } else { style.min_height };
        let max_block_style = if mode.is_vertical() { style.max_width } else { style.max_height };
        let overflow_inline = if mode.is_vertical() { style.overflow_y } else { style.overflow_x };
        let width_intrinsic = matches!(inline_style, LengthPctAuto::MinContent | LengthPctAuto::MaxContent | LengthPctAuto::FitContent);
        let intrinsic_inline = (width_intrinsic || (inline_style.is_auto() && space.orthogonal)).then(|| ctx.measure_intrinsic(box_id, space));
        let (mut content_inline, mut margin_inline_start, mut margin_inline_end) = if let Some(used) = space.used_inline {
            (used.max(0.0), edges.logical.margin.inline_start.unwrap_or(0.0), edges.logical.margin.inline_end.unwrap_or(0.0))
        } else {
            let plan = resolve_inline(style, space, &edges, forced_inline, intrinsic_inline, mode);
            (plan.content, plan.margin_inline_start, plan.margin_inline_end)
        };
        let margin_block_start_initial = edges.logical.margin.block_start.unwrap_or(0.0);
        let margin_block_end_initial = edges.logical.margin.block_end.unwrap_or(0.0);
        let block_basis = height_basis(space);
        let stretch_basis = block_basis.filter(|_| !space.quirk_pct_block);
        let block_margins = (margin_block_start_initial, margin_block_end_initial);
        let (min_h, max_h, mut explicit_content) = if let Some(used) = space.used_block {
            (0.0, f32::INFINITY, Some(used.max(0.0)))
        } else {
            let min_h = block_bound(min_block_style, block_basis, stretch_basis, block_margins, space.stretch_collapses, pb_block, style.box_sizing).unwrap_or(0.0).max(0.0);
            let max_h = block_bound(max_block_style, block_basis, stretch_basis, block_margins, space.stretch_collapses, pb_block, style.box_sizing).unwrap_or(f32::INFINITY).max(min_h);
            let explicit = block_bound(block_style, block_basis, stretch_basis, block_margins, space.stretch_collapses, pb_block, style.box_sizing).map(|height| height.max(min_h).min(max_h));
            (min_h, max_h, explicit)
        };
        let block_auto = block_style.is_auto()
            || (block_style == LengthPctAuto::Stretch && explicit_content.is_none());
        let elem_named = |name: &str| node_id.and_then(|id| ctx.doc.and_then(|d| d.element(id))).is_some_and(|el| &*el.local_name == name);
        let is_html = elem_named("html");
        let is_body = elem_named("body");
        let body_fill = is_body
            && space.quirks_mode
            && block_auto
            && style.float == FloatSide::None
            && matches!(style.display, DisplayMode::Block | DisplayMode::FlowRoot)
            && matches!(style.position, PositionKind::Static | PositionKind::Relative);
        let html_fill = is_html && space.quirks_mode && block_auto;
        if html_fill && space.used_block.is_none() && explicit_content.is_none() {
            let basis = space.pct_block.or(space.fixed_block).unwrap_or(space.available.block);
            let fill = (basis - margin_block_start_initial - margin_block_end_initial - pb_block).max(0.0);
            explicit_content = Some(fill.max(min_h).min(max_h));
        }
        let fill_basis = (body_fill && space.used_block.is_none() && explicit_content.is_none())
            .then(|| space.pct_block.or(space.fixed_block).unwrap_or(space.available.block));
        let vertical = mode.is_vertical();
        let width_definite = space.used_inline.is_some()
            || width_intrinsic
            || bound_content(inline_style, Some(basis), pb_inline, style.box_sizing).is_some();
        let min_w = bound_content(min_inline_style, Some(basis), pb_inline, style.box_sizing).unwrap_or(0.0).max(0.0);
        let max_w = bound_content(max_inline_style, Some(basis), pb_inline, style.box_sizing).unwrap_or(f32::INFINITY).max(min_w);
        let mut ratio_derived_block = None;
        let mut inline_derived = false;
        if let Some(ratio) = style.aspect_ratio.filter(|r| r.is_finite() && *r > 0.0) {
            let border_box = ratio_border_box(style);
            if let Some(block_size) = explicit_content {
                if !width_definite {
                    let mut derived = ratio_inline_from_block(ratio, block_size, pb_inline, pb_block, vertical, border_box);
                    if min_inline_style.is_auto() && matches!(overflow_inline, OverflowMode::Visible | OverflowMode::Clip) {
                        derived = derived.max(ctx.measure_intrinsic(box_id, space).min_content);
                    }
                    content_inline = derived.max(min_w).min(max_w).max(0.0);
                    inline_derived = true;
                }
            } else {
                let inline_auto = matches!(inline_style, LengthPctAuto::Auto | LengthPctAuto::Stretch | LengthPctAuto::MinContent | LengthPctAuto::MaxContent | LengthPctAuto::FitContent);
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
            let (start, end) = (edges.logical.margin.inline_start, edges.logical.margin.inline_end);
            let free = basis - (content_inline + pb_inline) - start.unwrap_or(0.0) - end.unwrap_or(0.0);
            let (ms, me) = solve_logical_margins(start, end, free);
            margin_inline_start = ms;
            margin_inline_end = me;
        }
        let border_inline = content_inline + pb_inline;
        let establishes = establishes_bfc_ctx(ctx, box_id, style) || space.is_new_bfc || is_root_element_box(ctx, box_id, node_id);
        let mut local_exclusions = ExclusionSpace::new();
        let exclusions: &mut ExclusionSpace = if establishes { &mut local_exclusions } else { parent_exclusions };
        let (content_origin_x, content_origin_y) = (border[3] + padding[3], border[0] + padding[0]);
        let quirks_inherited = if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { None };
        let definite_from_space = if space.definite_block { space.pct_block.or(space.fixed_block) } else { None };
        let child_pct_block = explicit_content.or(definite_from_space).or(quirks_inherited);
        let margin = logical_to_physical_margins(LogicalMargins {
            inline_start: Some(margin_inline_start), inline_end: Some(margin_inline_end),
            block_start: Some(margin_block_start_initial), block_end: Some(margin_block_end_initial),
        }, mode, cb_dir);
        let stacking = ctx.creates_stacking_context(box_id);
        let fragment_id = ctx.fragments.alloc_fragment(
            FragmentInit::new(
                box_id,
                node_id,
                PhysicalRect::default(),
            )
            .padding(edges_to_physical(padding))
            .border(edges_to_physical(border))
            .margin(margin)
            .z_index(style.z_index)
            .stacking_context(stacking)
            .positioned(style.position != PositionKind::Static)
            .float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !is_oof(style))
            .clips_overflow(clips_overflow_ctx(ctx, box_id, style)),
        );
        let collapse_top = !establishes && edges.logical.border.block_start == 0.0 && edges.logical.padding.block_start == 0.0;
        let collapse_bottom = !establishes && edges.logical.border.block_end == 0.0 && edges.logical.padding.block_end == 0.0;
        let (bfc_inline_offset, bfc_block_offset, bfc_container_inline) = if establishes {
            (0.0, 0.0, content_inline)
        } else {
            // `edges` follow the parent's direction, and the offset runs from this box's own start,
            // which is the parent's inline end when the two directions differ.
            let (start_border, start_padding) = if box_dir == cb_dir {
                (edges.logical.border.inline_start, edges.logical.padding.inline_start)
            } else {
                (edges.logical.border.inline_end, edges.logical.padding.inline_end)
            };
            (space.bfc_inline_offset + start_border + start_padding, space.fragmentainer_offset + edges.logical.border.block_start + edges.logical.padding.block_start, if space.bfc_container_inline > 0.0 { space.bfc_container_inline } else { content_inline })
        };
        let mut collapsed_top = MarginStrut::default();
        collapsed_top.append(margin_block_start_initial);
        let oof_mark = ctx.oof_candidates.len();
        let provisional_block = explicit_content.unwrap_or(0.0);
        let provisional_phys = if vertical { PhysicalSize { width: provisional_block, height: content_inline } } else { PhysicalSize { width: content_inline, height: provisional_block } };
        let reverse_x = if vertical {
            matches!(mode, WritingMode::VerticalRl | WritingMode::SidewaysRl)
        } else {
            box_dir == Direction::Rtl
        };
        let reverse_y = vertical && ((box_dir == Direction::Rtl) != (mode == WritingMode::SidewaysLr));
        let scroll_end = if body_overflow_propagates(ctx, box_id) {
            crate::fc::ScrollEnd::default()
        } else {
            let x = if reverse_x { padding[3] } else { padding[1] };
            let y = if reverse_y { padding[0] } else { padding[2] };
            crate::fc::ScrollEnd::new(style, x, y)
        };
        if !collapse_top && !establishes {
            exclusions.settle(space.top_strut.sum());
        }
        // Children are placed from this box's own inline start; `edges` follow the parent's
        // direction, which puts the inline-start padding on the wrong side when they differ.
        let own_padding = physical_edges_to_logical(edges_to_physical(padding), mode, box_dir);
        let mut walker = Walker {
            marker: ctx.line_marker(box_id),
            ctx, exclusions, space, content_inline, content_phys: provisional_phys,
            definite_content_block: explicit_content, child_pct_block,
            mode, dir: box_dir, content_origin_x, content_origin_y,
            logical_padding: own_padding,
            border_block_start: edges.logical.border.block_start,
            scroll_end, reverse_x, reverse_y,
            inline_line: None,
            container_frag: fragment_id, cursor: 0.0, pending: MarginStrut::default(),
            collapse_top_open: collapse_top, collapse_bottom_allowed: collapse_bottom, collapsed_top,
            stretch_collapses: (collapse_top, collapse_bottom),
            quirk_pct_block: explicit_content.or(definite_from_space).is_none(),
            open_strut: if collapse_top { space.top_strut } else { MarginStrut::default() },
            parent_margin_bottom: margin_block_end_initial,
            bfc_inline_offset, bfc_block_offset, bfc_container_inline,
            first_baseline: None, last_baseline: None,
            ink: PhysicalRect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 },
            max_x: 0.0, max_y: 0.0, min_x: 0.0, min_y: 0.0, intrinsic: IntrinsicAccum::default(),
            has_solid_child: false,
        };
        walker.walk(box_id);
        walker.finish_marker();
        let Walker { ctx, exclusions, cursor, pending, first_baseline, last_baseline, ink, max_x, max_y, min_x, min_y, intrinsic, has_solid_child, collapse_bottom_allowed, collapsed_top, parent_margin_bottom, .. } = walker;
        let used_height_zero = explicit_content.unwrap_or(0.0).max(min_h).min(max_h).max(0.0) <= 0.0;
        let self_collapsing_parent = !establishes
            && edges.logical.border.block_start == 0.0 && edges.logical.padding.block_start == 0.0 && edges.logical.border.block_end == 0.0 && edges.logical.padding.block_end == 0.0
            && used_height_zero && cursor <= 0.0 && !has_solid_child
            && !matches!(style.display, DisplayMode::Table | DisplayMode::InlineTable | DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid | DisplayMode::InlineBlock | DisplayMode::FlowRoot);
        let collapse_bottom_allowed = collapse_bottom_allowed && block_auto && explicit_content.is_none()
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
        let ratio_auto_min = if min_block_style.is_auto() && matches!(style.overflow_y, OverflowMode::Visible | OverflowMode::Clip) { auto_min } else { 0.0 };
        let mut content_block = if block_auto {
            ratio_derived_block.map_or_else(
                || explicit_content.unwrap_or(auto_min),
                |derived| derived.max(ratio_auto_min),
            )
        } else {
            explicit_content.unwrap_or(auto_min)
        };
        if let Some(fill_basis) = fill_basis {
            if explicit_content.is_none() && ratio_derived_block.is_none() {
                let fill = (fill_basis - effective_margin_top - effective_margin_bottom - pb_block).max(0.0);
                content_block = content_block.max(fill);
            }
        }
        content_block = content_block.max(min_h).min(max_h).max(0.0);
        let border_block = content_block + pb_block;
        let intrinsic = finalize_intrinsic(style, Some(basis), pb_inline, intrinsic, mode, false);
        let (rel_x, rel_y) = relative_offset(style, basis, height_basis(space));
        let border_phys = if vertical { PhysicalSize { width: border_block, height: border_inline } } else { PhysicalSize { width: border_inline, height: border_block } };
        let effective_logical_margins = LogicalMargins {
            inline_start: Some(margin_inline_start), inline_end: Some(margin_inline_end),
            block_start: Some(effective_margin_top), block_end: Some(effective_margin_bottom),
        };
        let effective_margin = logical_to_physical_margins(effective_logical_margins, mode, cb_dir);
        ctx.fragments.set_margin(fragment_id, effective_margin);
        let containing_phys = if space.writing_mode.is_vertical() {
            PhysicalSize { width: space.available.block, height: space.available.inline }
        } else {
            PhysicalSize { width: space.available.inline, height: space.available.block }
        };
        let mut border_rect = if is_root_box {
            let placed = logical_place(containing_phys, (0.0, 0.0), mode, cb_dir, margin_inline_start, effective_margin_top, border_inline, border_block);
            PhysicalRect { x: placed.x + rel_x, y: placed.y + rel_y, width: placed.width, height: placed.height }
        } else {
            PhysicalRect { x: 0.0, y: 0.0, width: border_phys.width, height: border_phys.height }
        };
        if vertical && matches!(mode, WritingMode::VerticalRl | WritingMode::SidewaysRl) {
            let delta = content_block - provisional_block;
            if delta.abs() > 1e-4 {
                let children: Vec<FragmentId> = ctx.fragments.children(fragment_id).collect();
                for child in children {
                    if let Some(fragment) = ctx.fragments.get_mut(child) {
                        fragment.border_rect.x += delta;
                    }
                }
            }
        }
        let align_shift = align_content_shift(style, content_block, border_block, pb_block, cursor.max(0.0));
        if align_shift != 0.0 {
            let (dx, dy) = physical_shift(align_shift, mode);
            let children: Vec<FragmentId> = ctx.fragments.children(fragment_id).collect();
            for child in children {
                if let Some(fragment) = ctx.fragments.get_mut(child) {
                    fragment.border_rect.x += dx;
                    fragment.border_rect.y += dy;
                }
            }
            for candidate in ctx.oof_candidates.iter_mut().skip(oof_mark) {
                if candidate.inline_cb_owner.is_none() {
                    candidate.static_pos.block_offset += align_shift;
                }
            }
            border_rect.x += dx;
            border_rect.y += dy;
        }
        let border_local = PhysicalRect { x: 0.0, y: 0.0, width: border_phys.width, height: border_phys.height };
        let ink_overflow = union_rect(border_local, ink);
        let scroll_width = max_x.max(border_phys.width) - min_x.min(0.0);
        let scroll_height = max_y.max(border_phys.height) - min_y.min(0.0);
        let scroll_overflow = if style.has_contain_cb() {
            border_phys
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
        ctx.last_block_is_solid = has_solid_child;
        (fragment_id, intrinsic)
    }

    /// How an in-flow child is laid out, resolved before the recursion.
    struct InFlowPlan {
        edges: ResolvedEdges,
        space: ConstraintSpace,
        /// Margins adjoining the child's top edge.
        top_strut: MarginStrut,
        avoid_floats: bool,
        child_bfc: bool,
        /// Number of exclusions present before the child's layout.
        floats_before: usize,
        mirrored: bool,
    }

    struct Walker<'a, 'b> {
        marker: Option<BoxId>,
        ctx: &'a mut LayoutCtx<'b>, exclusions: &'a mut ExclusionSpace, space: &'a ConstraintSpace,
        content_inline: f32, content_phys: PhysicalSize, definite_content_block: Option<f32>, child_pct_block: Option<f32>,
        content_origin_x: f32, content_origin_y: f32, logical_padding: LogicalEdges,
        border_block_start: f32,
        scroll_end: crate::fc::ScrollEnd, reverse_x: bool, reverse_y: bool,
        mode: WritingMode, dir: Direction, inline_line: Option<(f32, f32)>,
        container_frag: FragmentId, cursor: f32, pending: MarginStrut,
        collapse_top_open: bool, collapse_bottom_allowed: bool, collapsed_top: MarginStrut,
        stretch_collapses: (bool, bool),
        quirk_pct_block: bool,
        /// Margins already counted in `bfc_block_offset` while the top edge can still collapse.
        open_strut: MarginStrut,
        parent_margin_bottom: f32,
        bfc_inline_offset: f32, bfc_block_offset: f32, bfc_container_inline: f32,
        first_baseline: Option<f32>, last_baseline: Option<f32>,
        ink: PhysicalRect, max_x: f32, max_y: f32, min_x: f32, min_y: f32, intrinsic: IntrinsicAccum,
        has_solid_child: bool,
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
            if is_oof(style) {
                if !node.is_outside_marker() { self.push_oof(child, style); }
                return;
            }
            if matches!(style.float, FloatSide::Left | FloatSide::Right) { self.layout_float(child, style); return; }
            self.layout_in_flow(child, style, node.kind);
        }

        fn push_oof(&mut self, child: BoxId, style: &BoxStyle) {
            let mut inline_offset = self.logical_padding.inline_start;
            if style.original_inline_level() {
                let bfc_block = self.bfc_block_offset + self.cursor + self.pending.sum();
                let (band_start, band_end) = self.exclusions.available_band(bfc_block, 1.0, self.bfc_container_inline);
                let local_start = (band_start - self.bfc_inline_offset).clamp(0.0, self.content_inline);
                let local_end = (band_end - self.bfc_inline_offset).clamp(local_start, self.content_inline);
                let indent = if self.cursor == 0.0 { style.text_indent.resolve_or_zero(Some(self.content_inline)) } else { 0.0 };
                let free = (local_end - local_start - indent).max(0.0);
                let align = match style.text_align {
                    TextAlign::Center => free * 0.5,
                    TextAlign::End => free,
                    TextAlign::Left if self.dir == Direction::Rtl => free,
                    TextAlign::Right if self.dir == Direction::Ltr => free,
                    _ => 0.0,
                };
                inline_offset = self.logical_padding.inline_start + local_start + indent + align;
            }
            let static_pos = OofStaticPosition {
                inline_offset,
                block_offset: self.logical_padding.block_start + self.cursor + self.pending.sum(),
                inline_cb_rect: None,
                inline_end: false,
            };
            self.ctx.oof_candidates.push(OofCandidate { box_id: child, static_pos, is_fixed: style.position == PositionKind::Fixed, inline_cb_owner: None });
        }

        fn mirror_oof_candidates(&mut self, mark: usize, child: &BoxStyle, border: PhysicalEdges, child_inline: f32) {
            if child.direction == self.dir || child.writing_mode != self.mode { return; }
            let border_logical = physical_edges_to_logical(border, self.mode, self.dir);
            let padding_inline = child_inline - border_logical.inline_start - border_logical.inline_end;
            let boxes = self.ctx.boxes;
            for candidate in self.ctx.oof_candidates.iter_mut().skip(mark) {
                // Grid writes its children's static positions in the containing block's direction
                // already; every other producer measures from its own inline start.
                let owner = candidate.inline_cb_owner.and_then(|owner| boxes.get(owner));
                if owner.is_some_and(|node| node.kind == BoxKind::Grid) { continue; }
                candidate.static_pos.inline_offset = padding_inline - candidate.static_pos.inline_offset;
                candidate.static_pos.inline_end = !candidate.static_pos.inline_end;
            }
        }

        fn translate_oof_candidates(&mut self, mark: usize, border: PhysicalEdges, inline_origin: f32, block_origin: f32, rel_inline: f32, rel_block: f32) {
            if mark >= self.ctx.oof_candidates.len() { return; }
            let border_logical = physical_edges_to_logical(border, self.mode, self.dir);
            let inline_base = self.logical_padding.inline_start + inline_origin + rel_inline + border_logical.inline_start;
            let block_base = self.logical_padding.block_start + block_origin + rel_block + border_logical.block_start;
            let (dx, dy) = if self.mode.is_vertical() {
                let dy = match (self.mode, self.dir) {
                    (WritingMode::SidewaysLr, Direction::Ltr) => -inline_base,
                    (_, Direction::Ltr) => inline_base,
                    (WritingMode::SidewaysLr, Direction::Rtl) => inline_base,
                    (_, Direction::Rtl) => -inline_base,
                };
                let dx = match self.mode {
                    WritingMode::VerticalRl | WritingMode::SidewaysRl => -block_base,
                    _ => block_base,
                };
                (dx, dy)
            } else {
                let dx = match self.dir {
                    Direction::Ltr => inline_base,
                    Direction::Rtl => -inline_base,
                };
                (dx, block_base)
            };
            let boxes = self.ctx.boxes;
            for candidate in self.ctx.oof_candidates.iter_mut().skip(mark) {
                let child_vertical = boxes
                    .get(candidate.box_id)
                    .is_some_and(|node| boxes.style_by_id(node.style_id).writing_mode.is_vertical());
                let (ci, cb) = if child_vertical == self.mode.is_vertical() {
                    (inline_base, block_base)
                } else if child_vertical {
                    (dy, dx)
                } else {
                    (dx, dy)
                };
                candidate.static_pos.inline_offset += ci;
                candidate.static_pos.block_offset += cb;
            }
        }

        fn child_space(&self, child_style: &BoxStyle) -> ConstraintSpace {
            let mut space = self.space.clone();
            space.writing_mode = self.mode;
            space.direction = self.dir;
            space.stretch_collapses = self.stretch_collapses;
            space.quirk_pct_block = self.quirk_pct_block;
            space.orthogonal = false;
            space.ignore_preferred_inline = false;
            space.available.inline = self.content_inline;
            if self.mode.is_vertical() {
                space.available.block = self.definite_content_block.unwrap_or(self.content_phys.width);
            } else if let Some(block) = self.definite_content_block {
                space.available.block = block;
            }
            space.pct_inline = Some(self.content_inline);
            space.fixed_inline = Some(self.content_inline);
            space.pct_block = self.child_pct_block;
            space.fixed_block = None;
            space.definite_block = false;
            space.is_new_bfc = false;
            space.used_inline = None;
            space.used_block = None;
            space.border_override = None;
            space.abs_block_y = self.space.abs_block_y + self.logical_padding.block_start + self.cursor + self.pending.sum();
            if child_style.writing_mode != self.mode {
                reproject_space(&space, child_style.writing_mode, self.dir)
            } else {
                space
            }
        }

        /// Find where a box fits beside the floats, as its block position and local inline band.
        /// `margins` may overlap floats, so each only counts where it reaches past them.
        fn local_float_band(&self, start_block: f32, inline: f32, block: f32, margins: (f32, f32)) -> (f32, f32, f32) {
            let container = (self.bfc_inline_offset + self.content_inline).max(0.0);
            let max_end = self.exclusions.max_float_block_end();
            let mut at = self.bfc_block_offset + start_block;
            loop {
                let (y, gs, ge) = self.exclusions.find_band_for_box(at, inline, block, container);
                let (local_start, local_end) = self.margin_band(gs, ge, margins);
                if local_end - local_start >= inline - FIT_SLACK || inline + margins.0 + margins.1 > self.content_inline || y >= max_end {
                    return (y, local_start, local_end);
                }
                let width = (ge - gs).max(0.0);
                let (next_y, _, _) = self.exclusions.find_band_for_box(y + FIT_SLACK, width + FIT_SLACK, block, container);
                if next_y <= y + FIT_SLACK {
                    let (fallback, _, _) = self.exclusions.find_band_for_box(max_end, inline, block, container);
                    let (fg_s, fg_e) = self.exclusions.available_band(fallback, block, container);
                    let (fs, fe) = self.margin_band(fg_s, fg_e, margins);
                    return (fallback, fs, fe);
                }
                at = next_y;
            }
        }

        /// The part of a formatting-context band inside this block and its child's inline margins.
        /// Negative margins reach outside this block, but only where no float narrows it.
        fn margin_band(&self, start: f32, end: f32, margins: (f32, f32)) -> (f32, f32) {
            let start = (start - self.bfc_inline_offset).clamp(0.0, self.content_inline);
            let end = (end - self.bfc_inline_offset).min(self.content_inline);
            if start <= 0.0 && end >= self.content_inline {
                return (margins.0, (self.content_inline - margins.1).max(margins.0));
            }
            let start = start.max(margins.0);
            (start, end.min(self.content_inline - margins.1).max(start))
        }

        fn layout_float(&mut self, child: BoxId, style: &BoxStyle) {
            let boxes = self.ctx.boxes;
            let Some(node) = boxes.get(child) else { return };
            let kind = node.kind;
            let edges = resolve_edges(style, self.content_inline, self.mode, self.dir);
            let margins = edges.logical.margin;
            let pb_inline = logical_inline_extent(&edges);
            let inline_style = if self.mode.is_vertical() { style.height } else { style.width };
            let min_style = if self.mode.is_vertical() { style.min_height } else { style.min_width };
            let max_style = if self.mode.is_vertical() { style.max_height } else { style.max_width };
            let min_w = bound_content(min_style, Some(self.content_inline), pb_inline, style.box_sizing).unwrap_or(0.0).max(0.0);
            let max_w = bound_content(max_style, Some(self.content_inline), pb_inline, style.box_sizing).unwrap_or(f32::INFINITY).max(min_w);
            let explicit = bound_content(inline_style, Some(self.content_inline), pb_inline, style.box_sizing);
            let space = self.child_space(style);
            let orthogonal = style.writing_mode.is_vertical() != self.mode.is_vertical();
            let content_width = match explicit {
                Some(width) => width.max(min_w).min(max_w).max(0.0),
                None => {
                    if orthogonal {
                        let block = measure_orthogonal_block(self.ctx, child, style, &space);
                        (block - pb_inline).max(0.0).max(min_w).min(max_w)
                    } else {
                        let intrinsic = measure_box(self.ctx, child, &space);
                        let available = (self.content_inline - margins.inline_start.unwrap_or(0.0) - margins.inline_end.unwrap_or(0.0) - pb_inline).max(0.0);
                        let shrink = intrinsic.max_content.max(intrinsic.min_content).min(available).max(intrinsic.min_content);
                        shrink.max(min_w).min(max_w).max(0.0)
                    }
                }
            };
            let oof_mark = self.ctx.oof_candidates.len();
            let (fragment, intrinsic) = self.layout_float_box(child, kind, &space, content_width, pb_inline, orthogonal);
            let physical_margin = logical_to_physical_margins(margins, self.mode, self.dir);
            self.ctx.fragments.set_margin(fragment, physical_margin);
            if let Some(fragment) = self.ctx.fragments.get_mut(fragment) {
                fragment.set_float(true);
            }
            let Some((border_rect, border_edges)) = self.ctx.fragments.get(fragment).map(|f| (f.border_rect, f.border(self.ctx.fragments))) else { return };
            let child_inline = if self.mode.is_vertical() { border_rect.height } else { border_rect.width };
            let child_block = if self.mode.is_vertical() { border_rect.width } else { border_rect.height };
            let outer_inline = (child_inline + margins.inline_start.unwrap_or(0.0) + margins.inline_end.unwrap_or(0.0)).max(0.0);
            let outer_block = (child_block + margins.block_start.unwrap_or(0.0) + margins.block_end.unwrap_or(0.0)).max(0.0);
            let inline_line = self.inline_line;
            let place_on_line = inline_line.is_some_and(|(_, used)| style.clear == ClearSide::None && self.exclusions.is_empty() && used + outer_inline <= self.content_inline + FIT_SLACK);
            // While the top edge is open the pending margins move this block, not the float in it.
            let open_strut = self.strut_before_child();
            let top_shift = if self.collapse_top_open { open_strut.sum() - self.open_strut.sum() } else { 0.0 };
            let flow_block = self.cursor + if self.collapse_top_open { top_shift } else { self.pending.sum() };
            let mut start_block = if place_on_line { inline_line.map_or(flow_block, |(top, _)| top) } else { flow_block };
            let (clear_start, clear_end) = clear_flags(style.clear, self.dir);
            if clear_start || clear_end {
                start_block = self.exclusions.clearance_offset(clear_start, clear_end, self.bfc_block_offset + start_block) - self.bfc_block_offset;
            }
            start_block = start_block.max(self.exclusions.max_float_block_start() - self.bfc_block_offset);
            let (band_y_bfc, local_start, local_end) = self.local_float_band(start_block, outer_inline, outer_block, (0.0, 0.0));
            let band_y = (band_y_bfc - self.bfc_block_offset - top_shift).max(0.0);
            let at_inline_end = (style.float == FloatSide::Right) == (self.dir == Direction::Ltr);
            let side = if at_inline_end { FloatBandSide::Right } else { FloatBandSide::Left };
            let line_offset = if place_on_line { inline_line.map_or(0.0, |(_, used)| used) } else { 0.0 };
            let inline_pos = match side { FloatBandSide::Left => local_start.max(line_offset), FloatBandSide::Right => (local_end - outer_inline).max(local_start) };
            let rect = LogicalRect { origin: LogicalPoint { inline: self.bfc_inline_offset + inline_pos, block: band_y_bfc }, size: LogicalSize { inline: outer_inline, block: outer_block } };
            if self.collapse_top_open {
                self.exclusions.add_open_float(FloatExclusion { rect, side }, open_strut.sum());
            } else {
                self.exclusions.add_float(FloatExclusion { rect, side });
            }
            let (rel_x, rel_y) = relative_offset(style, self.content_inline, self.definite_content_block);
            let (rel_inline, rel_block) = physical_delta_to_logical(rel_x, rel_y, self.mode, self.dir);
            let inline_origin = inline_pos + margins.inline_start.unwrap_or(0.0);
            let block_origin = band_y + margins.block_start.unwrap_or(0.0);
            let target = logical_place(self.content_phys, (self.content_origin_x, self.content_origin_y), self.mode, self.dir, inline_origin, block_origin, child_inline, child_block);
            let (x, y) = (target.x + rel_x, target.y + rel_y);
            self.mirror_oof_candidates(oof_mark, style, border_edges, child_inline);
            self.translate_oof_candidates(oof_mark, border_edges, inline_origin, block_origin, rel_inline, rel_block);
            self.inline_line = None;
            place_fragment(self.ctx, fragment, x, y);
            self.ctx.fragments.append_child(self.container_frag, fragment);
            if style.position == PositionKind::Sticky {
                let cb_rect = container_padding_rect(self.ctx, self.container_frag);
                let scroll = self.ctx.scroll_container_fragment(child);
                crate::fc::replaced_oof::record_sticky_constraint_in(self.ctx, fragment, style, cb_rect, Some(self.container_frag), scroll);
            }
            let outer_m = margins.inline_start.unwrap_or(0.0) + margins.inline_end.unwrap_or(0.0);
            let cmin = intrinsic.min_content.max(0.0) + pb_inline + outer_m;
            let cmax = intrinsic.max_content.max(intrinsic.min_content).max(0.0) + pb_inline + outer_m;
            self.intrinsic.add(style, cmin, cmax);
            self.include_child(fragment, physical_margin);
        }

        fn layout_float_box(&mut self, child: BoxId, kind: BoxKind, space: &ConstraintSpace, content_width: f32, pb_inline: f32, orthogonal: bool) -> (FragmentId, IntrinsicSizes) {
            if kind == BoxKind::Replaced {
                // A replaced float has its own size, not a shrink-to-fit one.
                return layout_box_intrinsic(self.ctx, child, space, self.exclusions);
            }
            let mut space = space.clone();
            let border_width = (content_width + pb_inline).max(0.0);
            if orthogonal {
                space.available.block = border_width;
                space.pct_block = Some(border_width);
                space.fixed_block = Some(border_width);
                space.used_block = Some(content_width.max(0.0));
            } else {
                space.available.inline = border_width;
                space.pct_inline = Some(border_width);
                space.fixed_inline = Some(border_width);
                space.used_inline = Some(content_width.max(0.0));
            }
            layout_box_intrinsic(self.ctx, child, &space, self.exclusions)
        }

        // A child of the opposite direction measures back from the context's end edge, or from its
        // own if that lies further out. Its lines and floats need this before its width is known.
        fn mirror_child_space(&mut self, child: BoxId, style: &BoxStyle, space: &mut ConstraintSpace, edges: &ResolvedEdges) {
            let inline_style = if self.mode.is_vertical() { style.height } else { style.width };
            let keyword = matches!(inline_style, LengthPctAuto::MinContent | LengthPctAuto::MaxContent | LengthPctAuto::FitContent);
            let intrinsic = keyword.then(|| measure_box(self.ctx, child, space));
            let plan = resolve_inline(style, space, edges, None, intrinsic, self.mode);
            let far_edge = self.bfc_inline_offset + plan.margin_inline_start + plan.content + logical_inline_extent(edges);
            let axis = if self.exclusions.is_mirrored() { self.bfc_container_inline } else { self.bfc_container_inline.max(far_edge) };
            space.bfc_inline_offset = axis - far_edge;
            space.bfc_container_inline = axis;
        }

        fn layout_in_flow(&mut self, child: BoxId, style: &BoxStyle, kind: BoxKind) {
            let plan = self.plan_in_flow(child, style, kind);
            let oof_mark = self.ctx.oof_candidates.len();
            if plan.mirrored {
                self.exclusions.toggle_mirror(plan.space.bfc_container_inline);
            }
            let (mut fragment, mut intrinsic) = layout_box_intrinsic(self.ctx, child, &plan.space, self.exclusions);
            if self.collapse_top_open && kind == BoxKind::AnonymousBlock && self.settle_before_lines(style, fragment, &plan) {
                self.ctx.oof_candidates.truncate(oof_mark);
                (fragment, intrinsic) = layout_box_intrinsic(self.ctx, child, &plan.space, self.exclusions);
            }
            if plan.mirrored {
                self.exclusions.toggle_mirror(self.bfc_container_inline);
            }
            self.place_in_flow(child, style, kind, &plan, oof_mark, fragment, intrinsic);
        }

        /// Margins adjoining this block's top edge, without the ones of the child being placed.
        fn strut_before_child(&self) -> MarginStrut {
            let mut strut = self.open_strut;
            strut.combine(self.pending);
            strut
        }

        /// Lines close the block's top edge. Returns whether that moved floats the lines avoid.
        #[inline(never)]
        fn settle_before_lines(&mut self, style: &BoxStyle, fragment: FragmentId, plan: &InFlowPlan) -> bool {
            let has_lines = self.ctx.fragments.get(fragment).is_some_and(|f| !is_self_collapsing(style, &f.border_rect, &plan.edges));
            has_lines && self.exclusions.settle(plan.top_strut.sum())
        }

        /// Resolve the constraints an in-flow child is laid out with. Kept out of the recursive
        /// frame, as is `place_in_flow`, so deep trees use less stack.
        #[inline(never)]
        fn plan_in_flow(&mut self, child: BoxId, style: &BoxStyle, kind: BoxKind) -> InFlowPlan {
            let floats_before = self.exclusions.len();
            let edges = resolve_edges(style, self.content_inline, self.mode, self.dir);
            let margin_block_start = edges.logical.margin.block_start.unwrap_or(0.0);
            let margin_inline_start = edges.logical.margin.inline_start.unwrap_or(0.0);
            let margin_inline_end = edges.logical.margin.inline_end.unwrap_or(0.0);
            let mut provisional_pending = self.pending;
            provisional_pending.append(margin_block_start);
            let (clear_start, clear_end) = clear_flags(style.clear, self.dir);
            let mut top_strut = self.open_strut;
            top_strut.combine(provisional_pending);
            // Clearing a float at this block's top edge keeps the child's margin from moving it.
            let clears_open = self.exclusions.clears_open_float(clear_start, clear_end);
            let top_margin = if clears_open { self.strut_before_child() } else { top_strut };
            let provisional_top = self.cursor + top_margin.sum() - self.open_strut.sum();
            let child_bfc = establishes_bfc_ctx(self.ctx, child, style);
            let avoid_floats = kind == BoxKind::Replaced || child_bfc;
            if self.collapse_top_open && (avoid_floats || clear_start || clear_end) {
                self.exclusions.move_open_floats(top_margin.sum());
            }
            let provisional_border_top = if clear_start || clear_end {
                self.exclusions.clearance_offset(clear_start, clear_end, self.bfc_block_offset + provisional_top) - self.bfc_block_offset
            } else {
                provisional_top
            };
            let mut space = self.child_space(style);
            space.fragmentainer_offset = self.bfc_block_offset + provisional_border_top;
            space.top_strut = if provisional_border_top > provisional_top { MarginStrut::default() } else { top_strut };
            space.bfc_inline_offset = self.bfc_inline_offset + margin_inline_start;
            space.bfc_container_inline = self.bfc_container_inline;
            if child_bfc && style.writing_mode == self.mode && !self.exclusions.is_empty() {
                let (band_start, band_end) = self.exclusions.available_band(self.bfc_block_offset + provisional_border_top, 1.0, self.bfc_container_inline);
                let (local_start, local_end) = self.margin_band(band_start, band_end, (margin_inline_start, margin_inline_end));
                // The child subtracts its own margins from the available size.
                let available = local_end - local_start + margin_inline_start + margin_inline_end;
                space.available.inline = available;
                space.fixed_inline = Some(available);
                // An auto size fills the band; any other size still resolves against this block.
                let inline_style = if self.mode.is_vertical() { style.height } else { style.width };
                if inline_style.is_auto() {
                    space.pct_inline = Some(available);
                }
            }
            let mirrored = style.direction != self.dir && style.writing_mode == self.mode && !avoid_floats;
            if mirrored {
                self.mirror_child_space(child, style, &mut space, &edges);
            }
            InFlowPlan { edges, space, top_strut, avoid_floats, child_bfc, floats_before, mirrored }
        }

        #[inline(never)]
        #[allow(clippy::too_many_arguments)]
        fn place_in_flow(&mut self, child: BoxId, style: &BoxStyle, kind: BoxKind, plan: &InFlowPlan, oof_mark: usize, fragment: FragmentId, intrinsic: IntrinsicSizes) {
            let child_is_solid = self.ctx.last_block_is_solid;
            let InFlowPlan { edges, space, avoid_floats, child_bfc, floats_before, .. } = plan;
            let (avoid_floats, child_bfc) = (*avoid_floats, *child_bfc);
            let base_pending = self.pending;
            let (clear_start, clear_end) = clear_flags(style.clear, self.dir);
            let Some(fragment_ref) = self.ctx.fragments.get(fragment) else { return };
            let mut margin = fragment_ref.margin(self.ctx.fragments);
            let border_rect = fragment_ref.border_rect;
            let border_edges = fragment_ref.border(self.ctx.fragments);
            let orthogonal = style.writing_mode != self.mode;
            let mut margin_logical = if orthogonal {
                edges.logical.margin
            } else {
                logical_margins_from_physical([Some(margin.top), Some(margin.right), Some(margin.bottom), Some(margin.left)], self.mode, self.dir)
            };
            let child_inline = if self.mode.is_vertical() { border_rect.height } else { border_rect.width };
            let child_block = if self.mode.is_vertical() { border_rect.width } else { border_rect.height };
            let (is_idx, ie_idx, _, _) = margin_side_indices(self.mode, self.dir);
            let has_auto_inline_margin = matches!(style.margin[is_idx], LengthPctAuto::Auto) || matches!(style.margin[ie_idx], LengthPctAuto::Auto);
            let inline_style = if self.mode.is_vertical() { style.height } else { style.width };
            let width_definite = space.used_inline.is_some() || inline_style.resolve(Some(self.content_inline)).filter(|v| v.is_finite()).is_some();
            if has_auto_inline_margin && (kind == BoxKind::Replaced || width_definite) {
                let start = edges.logical.margin.inline_start;
                let end = edges.logical.margin.inline_end;
                let (ms, me) = match (start, end) {
                    (Some(s), Some(e)) => (s, e),
                    _ => {
                        let free = self.content_inline - child_inline - start.unwrap_or(0.0) - end.unwrap_or(0.0);
                        solve_logical_margins(start, end, free)
                    }
                };
                margin_logical.inline_start = Some(ms);
                margin_logical.inline_end = Some(me);
                margin = logical_to_physical_margins(margin_logical, self.mode, self.dir);
                self.ctx.fragments.set_margin(fragment, margin);
            }
            let mut combined_pending = base_pending;
            combined_pending.append(margin_logical.block_start.unwrap_or(0.0));
            let clears_open = self.exclusions.clears_open_float_before(clear_start, clear_end, *floats_before);
            let pre_clear_top = if clears_open {
                self.strut_before_child().sum() - self.open_strut.sum()
            } else {
                self.cursor + combined_pending.sum()
            };
            let mut border_top = pre_clear_top;
            if clear_start || clear_end {
                border_top = self.exclusions.clearance_offset_before(clear_start, clear_end, self.bfc_block_offset + border_top, *floats_before) - self.bfc_block_offset;
            }
            let has_clearance = clears_open || border_top > pre_clear_top;
            let self_collapsing = matches!(kind, BoxKind::Block | BoxKind::AnonymousBlock) && !child_bfc && !child_is_solid && is_self_collapsing(style, &border_rect, edges);
            if !self_collapsing { self.has_solid_child = true; }
            let mut placed_border_top = border_top;
            // How far the child's margins move this block when they collapse through its top edge.
            let mut closed_strut = self.open_strut;
            closed_strut.combine(combined_pending);
            let mut top_shift = closed_strut.sum() - self.open_strut.sum();
            let mut inline_shift = 0.0;
            if avoid_floats {
                // Only the border box avoids floats, so moving past one absorbs the start margin.
                let collapses = self.collapse_top_open && !has_clearance;
                let search_top = if collapses { top_shift } else { border_top };
                // An over-constrained end margin was already solved against this block, so use the
                // specified ones. Auto margins split what is left of the band.
                let (start, end) = (edges.logical.margin.inline_start, edges.logical.margin.inline_end);
                let inline_margins = (start.unwrap_or(0.0), end.unwrap_or(0.0));
                let mut band = self.local_float_band(search_top, child_inline, child_block, inline_margins);
                if collapses && band.0 > self.bfc_block_offset + search_top {
                    // Pushed down by a float, so the start margin no longer reaches the top edge.
                    combined_pending = base_pending;
                    closed_strut = self.strut_before_child();
                    top_shift = closed_strut.sum() - self.open_strut.sum();
                    self.exclusions.move_open_floats(closed_strut.sum());
                    band = self.local_float_band(top_shift, child_inline, child_block, inline_margins);
                }
                let (band_y_bfc, local_start, local_end) = band;
                placed_border_top = band_y_bfc - self.bfc_block_offset;
                let used_start = margin_logical.inline_start.unwrap_or(0.0);
                if start.is_some() {
                    inline_shift = local_start - used_start;
                } else if !self.exclusions.is_empty() {
                    let free = (local_end - local_start - child_inline).max(0.0);
                    inline_shift = local_start + if end.is_none() { free / 2.0 } else { free } - used_start;
                }
            }
            let mut advance_cursor = true;
            if has_clearance {
                if self.collapse_top_open {
                    let before = self.strut_before_child().sum();
                    self.exclusions.settle(before);
                    let shift = before - self.open_strut.sum();
                    self.collapsed_top.combine(base_pending);
                    self.bfc_block_offset += shift;
                    placed_border_top -= shift;
                }
                self.collapse_top_open = false;
                self.open_strut = MarginStrut::default();
            } else if self.collapse_top_open {
                if self_collapsing {
                    self.pending = combined_pending;
                    self.pending.append(margin_logical.block_end.unwrap_or(0.0));
                    placed_border_top = 0.0;
                    advance_cursor = false;
                } else {
                    self.collapsed_top.combine(combined_pending);
                    self.pending = MarginStrut::default();
                    self.collapse_top_open = false;
                    // The child's margins moved this block, so later floats use its final offset.
                    self.exclusions.settle(closed_strut.sum());
                    self.bfc_block_offset += top_shift;
                    self.open_strut = MarginStrut::default();
                    if !avoid_floats {
                        placed_border_top = 0.0;
                    } else {
                        placed_border_top -= top_shift;
                    }
                }
            }
            placed_border_top += self.marker_push(fragment, child_block, self_collapsing);
            let (rel_x, rel_y) = relative_offset(style, self.content_inline, self.definite_content_block);
            let (rel_inline, rel_block) = physical_delta_to_logical(rel_x, rel_y, self.mode, self.dir);
            let inline_origin = inline_shift + margin_logical.inline_start.unwrap_or(0.0);
            let target = logical_place(self.content_phys, (self.content_origin_x, self.content_origin_y), self.mode, self.dir, inline_origin, placed_border_top, child_inline, child_block);
            let (x, y) = (target.x + rel_x, target.y + rel_y);
            self.mirror_oof_candidates(oof_mark, style, border_edges, child_inline);
            self.translate_oof_candidates(oof_mark, border_edges, inline_origin, placed_border_top, rel_inline, rel_block);
            place_fragment(self.ctx, fragment, x, y);
            self.ctx.fragments.append_child(self.container_frag, fragment);
            if advance_cursor {
                if self_collapsing {
                    self.pending = combined_pending;
                    self.pending.append(margin_logical.block_end.unwrap_or(0.0));
                } else {
                    self.cursor = placed_border_top + child_block.max(0.0);
                    self.pending = MarginStrut::default();
                    self.pending.append(margin_logical.block_end.unwrap_or(0.0));
                }
            }
            if style.position == PositionKind::Sticky {
                let cb_rect = container_padding_rect(self.ctx, self.container_frag);
                let scroll = self.ctx.scroll_container_fragment(child);
                crate::fc::replaced_oof::record_sticky_constraint_in(self.ctx, fragment, style, cb_rect, Some(self.container_frag), scroll);
            }
            self.update_baselines(fragment, placed_border_top);
            // Solving an over-constrained width can turn a zero end margin
            // negative. That adjustment only positions the box, not its overflow.
            let scroll_margin = logical_to_physical_margins(edges.logical.margin, self.mode, self.dir);
            self.include_child(fragment, scroll_margin);
            if kind == BoxKind::AnonymousBlock {
                let used = inline_line_used_width(self.ctx, fragment).unwrap_or(0.0);
                self.inline_line = Some((placed_border_top, used));
            } else {
                self.inline_line = None;
            }
            let outer_pb = logical_inline_extent(edges);
            let outer_m = margin_logical.inline_start.unwrap_or(0.0) + margin_logical.inline_end.unwrap_or(0.0);
            let cmin = intrinsic.min_content.max(0.0) + outer_pb + outer_m;
            let cmax = intrinsic.max_content.max(intrinsic.min_content).max(0.0) + outer_pb + outer_m;
            self.intrinsic.add(style, cmin, cmax);
        }

        /// How far a child moves so that the line of this item's marker, which shares the child's
        /// first baseline, starts no higher than the child. Zero for a child without a line.
        fn marker_push(&mut self, fragment: FragmentId, child_block: f32, self_collapsing: bool) -> f32 {
            let Some(marker) = self.marker else { return 0.0 };
            let Some(line) = self.ctx.first_marker_line(fragment, self.mode, self.dir) else { return 0.0 };
            self.marker = None;
            let fits = line.strut_of.is_some_and(|owner| self.ctx.shares_strut(marker, owner));
            if fits || self_collapsing { return 0.0; }
            let from_end = matches!(self.mode, WritingMode::VerticalRl | WritingMode::SidewaysRl);
            let ascent = if from_end { child_block - line.baseline } else { line.baseline };
            (self.ctx.marker_strut(marker).ascent - ascent).max(0.0)
        }

        /// A marker that no child took forms the only line of the item. It gives the item a height
        /// and keeps the margins from collapsing through it.
        fn finish_marker(&mut self) {
            let Some(marker) = self.marker else { return };
            if self.collapse_top_open { self.collapsed_top.combine(std::mem::take(&mut self.pending)); }
            let margin = if self.collapse_bottom_allowed { 0.0 } else { self.pending.sum() };
            self.cursor = self.cursor.max(self.ctx.marker_strut(marker).size - margin);
        }

        fn update_baselines(&mut self, fragment_id: FragmentId, block_offset: f32) {
            if self.mode.is_vertical() {
                let probed = self.ctx.measure_fragment(fragment_id);
                let base = probed.block_baseline(self.mode, false);
                let last = probed.block_baseline(self.mode, true);
                let offset = self.border_block_start + self.logical_padding.block_start + block_offset;
                if let Some(base) = base {
                    if self.first_baseline.is_none() { self.first_baseline = Some(offset + base); }
                    self.last_baseline = last.map(|value| offset + value);
                }
                return;
            }
            let Some((base, last, y)) = self.ctx.fragments.get(fragment_id).map(|f| {
                (f.first_baseline().or(f.last_baseline()), f.last_baseline().or(f.first_baseline()), f.border_rect.y)
            }) else { return };
            if let Some(base) = base {
                if self.first_baseline.is_none() { self.first_baseline = Some(y + base); }
                self.last_baseline = last.map(|value| y + value);
            }
        }

        fn include_child(&mut self, fragment_id: FragmentId, margin: PhysicalEdges) {
            let Some(fragment) = self.ctx.fragments.get(fragment_id) else { return };
            let border = fragment.border_rect;
            let ink = fragment.ink_overflow(self.ctx.fragments);
            let ink_parent = if ink == border { border } else { PhysicalRect { x: border.x + ink.x, y: border.y + ink.y, width: ink.width, height: ink.height } };
            self.ink = union_rect(self.ink, ink_parent);
            // A whitespace-only anonymous line after a collapsed margin has
            // a position, but no line box to contribute to scrollable overflow.
            if fragment.node_id.is_none() && (border.width == 0.0 || border.height == 0.0)
                && fragment.scroll_overflow(self.ctx.fragments) == (PhysicalSize { width: border.width, height: border.height }) {
                return;
            }
            let margin_x = if self.reverse_x { margin.left } else { margin.right };
            let margin_y = if self.reverse_y { margin.top } else { margin.bottom };
            let size = self.scroll_end.child_size(fragment, self.ctx.fragments, margin_x, margin_y);
            if self.reverse_x {
                self.min_x = self.min_x.min(border.x + border.width - size.width);
            } else {
                self.max_x = self.max_x.max(border.x + size.width);
            }
            if self.reverse_y {
                self.min_y = self.min_y.min(border.y + border.height - size.height);
            } else {
                self.max_y = self.max_y.max(border.y + size.height);
            }
        }
    }

    fn measure_box(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        ctx.measure_intrinsic(box_id, space)
    }

    fn measure_orthogonal_block(ctx: &mut LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle, space: &ConstraintSpace) -> f32 {
        let intrinsic = ctx.measure_intrinsic(box_id, space);
        let inline = intrinsic.max_content.max(intrinsic.min_content).max(0.0);
        let mut cs = space.clone();
        cs.writing_mode = style.writing_mode;
        cs.direction = style.direction;
        cs.available = LogicalSize { inline, block: space.available.block.max(0.0) };
        cs.pct_inline = Some(inline);
        cs.pct_block = None;
        cs.fixed_inline = Some(inline);
        cs.fixed_block = None;
        cs.used_inline = Some(inline);
        cs.used_block = None;
        cs.definite_block = false;
        cs.is_new_bfc = true;
        cs.orthogonal = false;
        cs.ignore_preferred_inline = false;
        cs.subgrid_cols = None;
        cs.subgrid_rows = None;
        ctx.probe(box_id, &cs).block_size(style.writing_mode)
    }

    fn inline_line_used_width(ctx: &LayoutCtx<'_>, fragment: FragmentId) -> Option<f32> {
        let fragment_ref = ctx.fragments.get(fragment)?;
        let line = ctx.fragments.lines_for(fragment_ref).last()?;
        let mut used = 0.0f32;
        for item in ctx.fragments.line_items(line) {
            match item {
                LineItem::TextRun { x, width, .. } => used = used.max(*x + *width),
                LineItem::InlineBoxDecoration { node_id: None, .. } => {}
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
        let vertical = style.writing_mode.is_vertical();
        let block_size = if vertical { border_rect.width } else { border_rect.height };
        let block_style = if vertical { style.width } else { style.height };
        let min_block = if vertical { style.min_width } else { style.min_height };
        block_size <= 0.0
            && (block_style.is_auto() || matches!(block_style, LengthPctAuto::Px(px) if px == 0.0))
            && (matches!(min_block, LengthPctAuto::Auto)
                || matches!(min_block, LengthPctAuto::Px(px) if px == 0.0))
            && edges.logical.border.block_start == 0.0 && edges.logical.border.block_end == 0.0
            && edges.logical.padding.block_start == 0.0 && edges.logical.padding.block_end == 0.0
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
        if style.has_contain_cb() || style.is_size_container() { return true; }
        if style.align_content != AlignValue::Normal { return true; }
        matches!(style.display, DisplayMode::InlineBlock | DisplayMode::FlowRoot | DisplayMode::TableCell | DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid | DisplayMode::Table | DisplayMode::InlineTable)
    }

    fn body_overflow_propagates(ctx: &LayoutCtx<'_>, box_id: BoxId) -> bool {
        let Some(node) = ctx.boxes.get(box_id) else { return false };
        let (Some(node_id), Some(doc), Some(parent)) = (node.node_id, ctx.doc, node.parent) else { return false };
        if !doc.element(node_id).is_some_and(|el| &*el.local_name == "body") { return false; }
        let Some(parent_node) = ctx.boxes.get(parent) else { return false };
        let parent_is_root = Some(parent) == ctx.boxes.root() || parent_node.node_id.and_then(|id| doc.element(id)).is_some_and(|el| &*el.local_name == "html");
        if !parent_is_root { return false; }
        let s = ctx.boxes.style_by_id(parent_node.style_id);
        s.overflow_x == OverflowMode::Visible && s.overflow_y == OverflowMode::Visible
    }

    fn establishes_bfc_ctx(ctx: &LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle) -> bool {
        if body_overflow_propagates(ctx, box_id) {
            let mut effective = style.clone();
            effective.overflow_x = OverflowMode::Visible;
            effective.overflow_y = OverflowMode::Visible;
            return establishes_bfc(&effective);
        }
        establishes_bfc(style)
    }

    fn clips_overflow_ctx(ctx: &LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle) -> bool {
        if body_overflow_propagates(ctx, box_id) {
            style.clips_paint_contain() || style.has_contain_cb()
        } else {
            clips_overflow(style)
        }
    }

    fn is_root_element_box(ctx: &LayoutCtx<'_>, box_id: BoxId, node_id: Option<wave_dom::NodeId>) -> bool {
        if Some(box_id) == ctx.boxes.root() { return true; }
        let Some(doc) = ctx.doc else { return false };
        node_id.and_then(|id| doc.element(id)).is_some_and(|el| &*el.local_name == "html")
    }

    fn is_table_internal_display(display: DisplayMode) -> bool {
        matches!(
            display,
            DisplayMode::TableRowGroup
                | DisplayMode::TableHeaderGroup
                | DisplayMode::TableFooterGroup
                | DisplayMode::TableRow
                | DisplayMode::TableCell
                | DisplayMode::TableColumn
                | DisplayMode::TableColumnGroup
                | DisplayMode::TableCaption
        )
    }

    pub(crate) fn root_effective_mode_dir(ctx: &LayoutCtx<'_>, root_box: BoxId, root_style: &BoxStyle) -> (WritingMode, Direction) {
        let mut mode = root_style.writing_mode;
        let mut dir = root_style.direction;
        let Some(root_node) = ctx.boxes.get(root_box) else { return (mode, dir) };
        let (Some(root_node_id), Some(doc)) = (root_node.node_id, ctx.doc) else { return (mode, dir) };
        if !doc.element(root_node_id).is_some_and(|el| &*el.local_name == "html") { return (mode, dir); }
        let Ok(Some(body_node_id)) = doc.query_selector(doc.root(), "body") else { return (mode, dir) };
        let mut stack = vec![root_box];
        let mut body_box = None;
        while let Some(id) = stack.pop() {
            let Some(node) = ctx.boxes.get(id) else { continue };
            if node.node_id == Some(body_node_id) { body_box = Some(id); break; }
            stack.extend(ctx.boxes.children(id));
        }
        let Some(body_box) = body_box else { return (mode, dir) };
        let Some(body_node) = ctx.boxes.get(body_box) else { return (mode, dir) };
        let body_style = ctx.boxes.style_by_id(body_node.style_id);
        if body_style.display == DisplayMode::None || body_style.display == DisplayMode::Contents { return (mode, dir); }
        if root_style.is_size_container() || body_style.is_size_container() { return (mode, dir); }
        dir = body_style.direction;
        if !is_table_internal_display(body_style.display) {
            mode = body_style.writing_mode;
        }
        (mode, dir)
    }

    fn is_oof(style: &BoxStyle) -> bool { matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) }
    fn clips_overflow(style: &BoxStyle) -> bool { style.overflow_x != OverflowMode::Visible || style.overflow_y != OverflowMode::Visible || style.clips_paint_contain() || style.has_contain_cb() }
    fn inline_basis(space: &ConstraintSpace) -> f32 { space.pct_inline.unwrap_or(space.available.inline).max(0.0) }
    fn height_basis(space: &ConstraintSpace) -> Option<f32> { if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { space.pct_block } }

    fn resolve_edges(style: &BoxStyle, basis: f32, mode: WritingMode, dir: Direction) -> ResolvedEdges {
        let padding = style.padding.map(|value| value.resolve_or_zero(Some(basis)).max(0.0));
        let border = style.border.map(|value| value.max(0.0));
        let margin = style.margin.map(|value| value.resolve(Some(basis)));
        let logical_padding = physical_edges_to_logical(edges_to_physical(padding), mode, dir);
        let logical_border = physical_edges_to_logical(edges_to_physical(border), mode, dir);
        let logical_margin = logical_margins_from_physical(margin, mode, dir);
        ResolvedEdges {
            padding,
            border,
            logical: LogicalResolved { padding: logical_padding, border: logical_border, margin: logical_margin },
        }
    }

    fn logical_margins_from_physical(values: [Option<f32>; 4], mode: WritingMode, dir: Direction) -> LogicalMargins {
        let (is, ie, bs, be) = margin_side_indices(mode, dir);
        LogicalMargins { inline_start: values[is], inline_end: values[ie], block_start: values[bs], block_end: values[be] }
    }

    fn logical_to_physical_margins(margins: LogicalMargins, mode: WritingMode, dir: Direction) -> PhysicalEdges {
        let (is, ie, bs, be) = margin_side_indices(mode, dir);
        let mut values = [0.0f32; 4];
        values[is] = margins.inline_start.unwrap_or(0.0);
        values[ie] = margins.inline_end.unwrap_or(0.0);
        values[bs] = margins.block_start.unwrap_or(0.0);
        values[be] = margins.block_end.unwrap_or(0.0);
        PhysicalEdges { top: values[0], right: values[1], bottom: values[2], left: values[3] }
    }

    fn physical_delta_to_logical(dx: f32, dy: f32, mode: WritingMode, dir: Direction) -> (f32, f32) {
        if mode.is_vertical() {
            let block = match mode {
                WritingMode::VerticalRl | WritingMode::SidewaysRl => -dx,
                _ => dx,
            };
            let inline_start_top = match mode {
                WritingMode::SidewaysLr => dir == Direction::Rtl,
                _ => dir == Direction::Ltr,
            };
            let inline = if inline_start_top { dy } else { -dy };
            (inline, block)
        } else {
            let inline = if dir == Direction::Ltr { dx } else { -dx };
            (inline, dy)
        }
    }

    fn logical_inline_extent(edges: &ResolvedEdges) -> f32 {
        edges.logical.padding.inline_start + edges.logical.padding.inline_end + edges.logical.border.inline_start + edges.logical.border.inline_end
    }
    fn logical_block_extent(edges: &ResolvedEdges) -> f32 {
        edges.logical.padding.block_start + edges.logical.padding.block_end + edges.logical.border.block_start + edges.logical.border.block_end
    }

    fn solve_logical_margins(start: Option<f32>, end: Option<f32>, free: f32) -> (f32, f32) {
        match (start, end) {
            (None, None) if free >= 0.0 => (free * 0.5, free * 0.5),
            (None, None) => (0.0, free),
            (None, Some(e)) => (free, e),
            (Some(s), None) => (s, free),
            (Some(s), Some(e)) => (s, e + free),
        }
    }

    fn align_content_shift(style: &BoxStyle, content_block: f32, border_block: f32, pb_block: f32, cursor: f32) -> f32 {
        let free = (border_block - pb_block - cursor).max(0.0);
        let _ = content_block;
        match style.align_content {
            AlignValue::Center | AlignValue::SpaceAround | AlignValue::SpaceEvenly => free * 0.5,
            AlignValue::End | AlignValue::FlexEnd | AlignValue::SelfEnd => free,
            _ => 0.0,
        }
    }

    fn to_content_size(value: f32, extra: f32, sizing: BoxSizing) -> f32 {
        match sizing { BoxSizing::BorderBox => (value.max(0.0) - extra).max(0.0), BoxSizing::ContentBox => value.max(0.0) }
    }

    fn bound_content(value: LengthPctAuto, basis: Option<f32>, extra: f32, sizing: BoxSizing) -> Option<f32> {
        value.resolve(basis).map(|resolved| to_content_size(resolved, extra, sizing))
    }

    /// `stretch` fills the containing block; a collapsing margin counts as zero.
    fn stretch_block(basis: Option<f32>, margins: (f32, f32), collapses: (bool, bool), pb_block: f32) -> Option<f32> {
        let start = if collapses.0 { 0.0 } else { margins.0 };
        let end = if collapses.1 { 0.0 } else { margins.1 };
        basis.map(|basis| (basis - start - end - pb_block).max(0.0))
    }

    fn block_bound(value: LengthPctAuto, basis: Option<f32>, stretch_basis: Option<f32>, margins: (f32, f32), collapses: (bool, bool), pb_block: f32, sizing: BoxSizing) -> Option<f32> {
        if value == LengthPctAuto::Stretch {
            return stretch_block(stretch_basis, margins, collapses, pb_block);
        }
        bound_content(value, basis, pb_block, sizing)
    }

    fn resolve_inline(style: &BoxStyle, space: &ConstraintSpace, edges: &ResolvedEdges, forced: Option<f32>, intrinsic: Option<IntrinsicSizes>, mode: WritingMode) -> InlinePlan {
        let basis = inline_basis(space);
        let pb_inline = logical_inline_extent(edges);
        let inline_style = match if mode.is_vertical() { style.height } else { style.width } {
            LengthPctAuto::Stretch => LengthPctAuto::Auto,
            value => value,
        };
        let min_inline = if mode.is_vertical() { style.min_height } else { style.min_width };
        let max_inline = if mode.is_vertical() { style.max_height } else { style.max_width };
        let min = bound_content(min_inline, Some(basis), pb_inline, style.box_sizing).unwrap_or(0.0).max(0.0);
        let max = bound_content(max_inline, Some(basis), pb_inline, style.box_sizing).unwrap_or(f32::INFINITY).max(min);
        let (start, end) = (edges.logical.margin.inline_start, edges.logical.margin.inline_end);
        if let Some(content) = forced {
            return InlinePlan { content: content.max(min).min(max).max(0.0), margin_inline_start: start.unwrap_or(0.0), margin_inline_end: end.unwrap_or(0.0) };
        }
        let orthogonal_auto = inline_style.is_auto() && space.orthogonal;
        let intrinsic_keyword = matches!(inline_style, LengthPctAuto::MinContent | LengthPctAuto::MaxContent | LengthPctAuto::FitContent) || orthogonal_auto;
        let Some(explicit) = bound_content(inline_style, Some(basis), pb_inline, style.box_sizing) else {
            let available = (basis - start.unwrap_or(0.0) - end.unwrap_or(0.0) - pb_inline).max(0.0);
            let content = match (inline_style, intrinsic) {
                (LengthPctAuto::MinContent, Some(sizes)) => sizes.min_content,
                (LengthPctAuto::MaxContent, Some(sizes)) => sizes.max_content,
                (LengthPctAuto::FitContent, Some(sizes)) => sizes.max_content.min(available).max(sizes.min_content),
                (LengthPctAuto::Auto, Some(sizes)) if orthogonal_auto => sizes.max_content.min(available).max(sizes.min_content),
                _ => available,
            };
            let content = content.max(min).min(max).max(0.0);
            if intrinsic_keyword {
                let free = basis - (content + pb_inline) - start.unwrap_or(0.0) - end.unwrap_or(0.0);
                let (margin_inline_start, margin_inline_end) = solve_logical_margins(start, end, free);
                return InlinePlan { content, margin_inline_start, margin_inline_end };
            }
            return InlinePlan { content, margin_inline_start: start.unwrap_or(0.0), margin_inline_end: end.unwrap_or(0.0) };
        };
        let content = explicit.max(min).min(max).max(0.0);
        let free = basis - (content + pb_inline) - start.unwrap_or(0.0) - end.unwrap_or(0.0);
        let (margin_inline_start, margin_inline_end) = solve_logical_margins(start, end, free);
        InlinePlan { content, margin_inline_start, margin_inline_end }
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

    fn finalize_intrinsic(style: &BoxStyle, basis: Option<f32>, pb_inline: f32, accum: IntrinsicAccum, mode: WritingMode, ignore_inline_style: bool) -> IntrinsicSizes {
        let inline_style = if mode.is_vertical() { style.height } else { style.width };
        let min_inline = if mode.is_vertical() { style.min_height } else { style.min_width };
        let max_inline = if mode.is_vertical() { style.max_height } else { style.max_width };
        let explicit = if ignore_inline_style || inline_style.has_percentage() { None } else { bound_content(inline_style, basis, pb_inline, style.box_sizing) };
        let (mut min, mut max) = match explicit { Some(width) => (width, width), None => (accum.min, accum.max.max(accum.min)) };
        let min_w = if min_inline.has_percentage() { 0.0 } else { bound_content(min_inline, basis, pb_inline, style.box_sizing).unwrap_or(0.0).max(0.0) };
        let max_w = if max_inline.has_percentage() { f32::INFINITY } else { bound_content(max_inline, basis, pb_inline, style.box_sizing).unwrap_or(f32::INFINITY).max(min_w) };
        min = min.max(min_w).min(max_w).max(0.0);
        max = max.max(min).max(min_w).min(max_w).max(min);
        IntrinsicSizes { min_content: min, max_content: max }
    }

    // `float` and `clear` name physical sides, but exclusions and placement run from the inline
    // start, so the sides swap in a right-to-left container.
    pub(crate) fn clear_flags(clear: ClearSide, dir: Direction) -> (bool, bool) {
        let (left, right) = match clear { ClearSide::Left => (true, false), ClearSide::Right => (false, true), ClearSide::Both => (true, true), ClearSide::None => (false, false) };
        if dir == Direction::Rtl { (right, left) } else { (left, right) }
    }

    pub(crate) fn relative_offset(style: &BoxStyle, cb_inline: f32, cb_block: Option<f32>) -> (f32, f32) {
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
        fn float_starts_below_the_pending_margin_of_the_previous_sibling() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0), overflow_x: OverflowMode::Hidden, overflow_y: OverflowMode::Hidden });
            alloc(&mut tree, Some(root), BoxKind::Block, style! { height: p(20.0), margin: [p(0.0), p(0.0), p(16.0), p(0.0)] });
            let float = alloc(&mut tree, Some(root), BoxKind::Block, style! { float: FloatSide::Left, width: p(50.0), height: p(10.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, float), 0.0, 36.0, 50.0, 10.0);
            rect(find(&result.fragments, result.root, root), 0.0, 0.0, 200.0, 46.0);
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
        fn float_and_clear_sides_stay_physical_in_rtl() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(300.0), direction: Direction::Rtl });
            let left = alloc(&mut tree, Some(root), BoxKind::Block, style! { float: FloatSide::Left, width: p(80.0), height: p(40.0) });
            let right = alloc(&mut tree, Some(root), BoxKind::Block, style! { float: FloatSide::Right, width: p(60.0), height: p(30.0) });
            let cleared = alloc(&mut tree, Some(root), BoxKind::Block, style! { clear: ClearSide::Right, width: p(50.0), height: p(10.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, left), 0.0, 0.0, 80.0, 40.0);
            rect(find(&result.fragments, result.root, right), 240.0, 0.0, 60.0, 30.0);
            rect(find(&result.fragments, result.root, cleared), 250.0, 30.0, 50.0, 10.0);
        }

        #[test]
        fn float_sides_stay_physical_in_vertical_rtl() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { height: p(100.0), writing_mode: WritingMode::VerticalRl, direction: Direction::Rtl });
            let float = |side| style! { float: side, width: p(20.0), height: p(10.0), writing_mode: WritingMode::VerticalRl, direction: Direction::Rtl };
            let left = alloc(&mut tree, Some(root), BoxKind::Block, float(FloatSide::Left));
            let right = alloc(&mut tree, Some(root), BoxKind::Block, float(FloatSide::Right));
            let result = run(&tree, root, &viewport());
            close(find(&result.fragments, result.root, left).border_rect.y, 0.0);
            close(find(&result.fragments, result.root, right).border_rect.y, 90.0);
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
        fn oof_static_position_mirrors_across_direction_changes() {
            let abs = || style! { position: PositionKind::Absolute, width: p(30.0), height: p(10.0) };
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(300.0) });
            let rtl = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                direction: Direction::Rtl, width: p(200.0),
                margin: [p(0.0), p(0.0), p(0.0), p(20.0)], padding: [lp(0.0), lp(10.0), lp(0.0), lp(0.0)]
            });
            alloc(&mut tree, Some(rtl), BoxKind::Block, abs());
            let ltr = alloc(&mut tree, Some(rtl), BoxKind::Block, style! { padding: [lp(0.0), lp(0.0), lp(0.0), lp(7.0)] });
            alloc(&mut tree, Some(ltr), BoxKind::Block, abs());
            let result = run(&tree, root, &viewport());
            assert_eq!(result.oof.len(), 2);
            close(result.oof[0].static_pos.inline_offset, 220.0);
            assert!(result.oof[0].static_pos.inline_end);
            close(result.oof[1].static_pos.inline_offset, 27.0);
            assert!(!result.oof[1].static_pos.inline_end);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(320.0) });
            alloc(&mut tree, Some(root), BoxKind::Block, style! { float: FloatSide::Left, width: p(150.0), height: p(10.0) });
            let rtl_float = alloc(&mut tree, Some(root), BoxKind::Block, style! {
                float: FloatSide::Left, direction: Direction::Rtl, width: p(50.0), height: p(10.0),
                padding: [lp(0.0), lp(100.0), lp(0.0), lp(0.0)]
            });
            alloc(&mut tree, Some(rtl_float), BoxKind::Block, abs());
            let result = run(&tree, root, &viewport());
            assert_eq!(result.oof.len(), 1);
            close(result.oof[0].static_pos.inline_offset, 200.0);
            assert!(result.oof[0].static_pos.inline_end);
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
