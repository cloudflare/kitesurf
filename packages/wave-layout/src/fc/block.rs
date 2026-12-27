// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Block formatting context layout: intrinsic sizing, margin collapse, floats, and BFCs.

use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{
    ConstraintSpace, ExclusionSpace, FloatBandSide, FloatExclusion, MarginStrut, OofCandidate,
    OofStaticPosition,
};
use crate::fc::block_flow::{FlowEnds, FlowStart, FlowState, FEW_CHILDREN};
use crate::fc::inline_block_baseline::{baseline_source, hides_baselines, BaselineSource};
use crate::fc::multicol::ColumnTrial;
use crate::fc::waiting::{Waiting, MAX_WAITING};
use crate::fc::{LayoutCtx, LayoutMark};
use crate::fragment::{FragmentInit, FragmentPayload};
use crate::geometry::{
    Direction, IntrinsicSizes, LogicalEdges, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges,
    PhysicalRect, PhysicalSize, WritingMode,
};
use crate::style_extract::{
    AlignValue, BoxSizing, BoxStyle, ClearSide, ColumnFill, DisplayMode, FloatSide, LengthPct,
    LengthPctAuto, OverflowMode, PositionKind, TextAlign,
};
use std::rc::Rc;

use wave_dom::{Document, NodeId};

use crate::{BoxId, FragmentId};

pub use inner::{layout_block, measure_block};
pub(crate) use inner::style_uses_room;

pub(crate) use inner::{
    align_content_shift, align_inline_margins, beside_floats_of, bound_content, cell_block_sizing,
    establishes_bfc, explicit_block_size, finalize_intrinsic, fits_content, intrinsic_block_basis,
    is_oof, logical_block_extent, logical_inline_extent, resolve_edges, IntrinsicAccum,
    ResolvedEdges, clear_flags, finished_block_init, logical_place, measure_orthogonal_block,
    ratio_block_from_inline, ratio_border_box, ratio_inline_from_block, record_sticky,
    relative_offset, reproject_space, root_effective_mode_dir, solve_auto_margins,
};

/// How long the lines of a box on the other axis are. `room` is what its container has there.
pub(crate) fn orthogonal_fit(ctx: &LayoutCtx<'_>, sizes: IntrinsicSizes, vertical: bool, room: Option<f32>, outer: f32) -> f32 {
    let room = (room.unwrap_or_else(|| screen_extent(ctx, vertical)) - outer).max(0.0);
    sizes.max_content.min(room).max(sizes.min_content).max(0.0)
}

pub(crate) fn screen_extent(ctx: &LayoutCtx<'_>, vertical: bool) -> f32 {
    let screen = ctx.doc.map(|doc| doc.viewport());
    screen.map_or(f32::INFINITY, |size| if vertical { size.height } else { size.width })
}

#[rustfmt::skip]
mod inner {
    use super::*;

    fn append_start_margin(strut: &mut MarginStrut, doc: Option<&Document>, node: Option<NodeId>, margin: f32) {
        if strut.ignores_quirky && node.is_some_and(|node| doc.is_some_and(|doc| doc.has_default_margin(node, false))) {
            strut.append_quirky(margin);
        } else {
            strut.append(margin);
        }
    }

    fn append_end_margin(strut: &mut MarginStrut, doc: Option<&Document>, node: Option<NodeId>, margin: f32) {
        if strut.ignores_quirky && node.is_some_and(|node| doc.is_some_and(|doc| doc.has_default_margin(node, true))) {
            strut.append_quirky(margin);
        } else {
            strut.append(margin);
        }
    }

    fn last_in_flow_child(boxes: &BoxTree, box_id: BoxId) -> Option<BoxId> {
        let mut last = None;
        let mut child = boxes.get(box_id).and_then(|node| node.first_child);
        while let Some(id) = child {
            let Some(node) = boxes.get(id) else { break };
            let style = boxes.style_by_id(node.style_id);
            if !is_oof(style) && style.float == FloatSide::None && !node.is_outside_marker() {
                last = Some(id);
            }
            child = node.next_sibling;
        }
        last
    }

    fn quirky_cell_end(ctx: &LayoutCtx<'_>, boxes: &BoxTree, cell: BoxId, basis: f32, mode: WritingMode, dir: Direction) -> MarginStrut {
        let mut strut = MarginStrut::default();
        strut.ignores_quirky = true;
        let doc = ctx.doc;
        let mut current = last_in_flow_child(boxes, cell);
        while let Some(box_id) = current {
            let Some(node) = boxes.get(box_id) else { break };
            let style = boxes.style_by_id(node.style_id);
            let edges = resolve_edges(style, basis, mode, dir);
            append_end_margin(&mut strut, doc, node.node_id, edges.logical.margin.block_end.unwrap_or(0.0));
            let block_style = if mode.is_vertical() { style.width } else { style.height };
            let open_bottom = matches!(node.kind, BoxKind::Block | BoxKind::AnonymousBlock)
                && edges.logical.border.block_end == 0.0
                && edges.logical.padding.block_end == 0.0
                && block_style.is_auto_sizing()
                && !establishes_bfc_ctx(ctx, box_id, style, style.is_multicol());
            if !open_bottom { break; }
            current = last_in_flow_child(boxes, box_id);
        }
        strut
    }

    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct LogicalMargins { pub(crate) inline_start: Option<f32>, pub(crate) inline_end: Option<f32>, pub(crate) block_start: Option<f32>, pub(crate) block_end: Option<f32> }

    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct LogicalResolved { pub(crate) padding: LogicalEdges, pub(crate) border: LogicalEdges, pub(crate) margin: LogicalMargins }

    #[derive(Clone, Copy, Debug, Default)]
    pub(crate) struct ResolvedEdges { pub(crate) padding: [f32; 4], pub(crate) border: [f32; 4], pub(crate) logical: LogicalResolved }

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
        if space.pct_block_from_cell && !src.is_vertical() && mode.is_vertical() {
            out.pct_inline = None;
            out.fixed_inline = None;
            out.pct_block_from_cell = false;
        }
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
    pub(crate) struct IntrinsicAccum {
        pub(crate) min: f32,
        pub(crate) max: f32,
        floats: [f32; 2],
        /// Smallest and largest size of the children that span all columns.
        spanning: [f32; 2],
    }

    impl IntrinsicAccum {
        /// Add a child whose content and edges are `min` and `max` wide between its `margins`.
        pub(crate) fn add(&mut self, style: &BoxStyle, margins: [f32; 2], min: f32, max: f32, beside: BesideFloats, dir: Direction) {
            let outer = margins[0] + margins[1];
            if style.spans_columns() {
                self.clear(ClearSide::Both);
                let [least, most] = self.spanning;
                self.spanning = [least.max(min + outer), most.max(max + outer)];
                return;
            }
            self.min = self.min.max(min + outer);
            if style.clear != ClearSide::None { self.clear(style.clear); }
            let side = match style.float {
                FloatSide::None => None,
                FloatSide::Left => Some(0),
                FloatSide::Right => Some(1),
            }.filter(|_| !is_oof(style));
            if let Some(side) = side {
                self.floats[side] += max + outer;
                self.max = self.max.max(self.floats[0] + self.floats[1]);
                return;
            }
            // Spaces between floats make no line, so the floats after them stay on the same one.
            if matches!(beside, BesideFloats::Line) && max + outer <= 0.0 { return; }
            let [left, right] = self.floats;
            let [start, end] = if dir == Direction::Rtl { [right, left] } else { [left, right] };
            let width = match beside {
                BesideFloats::Line => start + end + max,
                BesideFloats::Context => {
                    let negative = margins[0].min(0.0) + margins[1].min(0.0);
                    margins[0].max(start) + margins[1].max(end) + negative + max
                }
                BesideFloats::Overlap => max + outer,
            };
            self.max = self.max.max(width);
            self.floats = [0.0; 2];
        }

        /// Add inline content that was measured beside the floats before it. `run` is how wide
        /// the floats are that share a line with what comes next.
        fn add_lines(&mut self, sizes: IntrinsicSizes, run: f32) {
            self.min = self.min.max(sizes.min_content);
            self.max = self.max.max(sizes.max_content);
            self.floats = [run, 0.0];
        }

        fn clear(&mut self, side: ClearSide) {
            self.max = self.max.max(self.floats[0] + self.floats[1]);
            if side != ClearSide::Right { self.floats[0] = 0.0; }
            if side != ClearSide::Left { self.floats[1] = 0.0; }
        }
    }

    /// How a child of a block sits next to the floats before it: its lines follow them, its own
    /// formatting context keeps clear of them, or its box runs under them.
    #[derive(Clone, Copy)]
    pub(crate) enum BesideFloats { Line, Context, Overlap }

    pub(crate) fn beside_floats(ctx: &LayoutCtx<'_>, box_id: BoxId, kind: BoxKind, style: &BoxStyle) -> BesideFloats {
        match kind {
            BoxKind::AnonymousBlock => BesideFloats::Line,
            BoxKind::Block if crate::fc::fieldset::is_fieldset(ctx, box_id) => BesideFloats::Context,
            _ => beside_floats_of(kind, style),
        }
    }
    pub(crate) fn beside_floats_of(kind: BoxKind, style: &BoxStyle) -> BesideFloats {
        match kind {
            BoxKind::Block if !establishes_bfc(style, style.is_multicol()) => BesideFloats::Overlap,
            _ => BesideFloats::Context,
        }
    }

    pub(crate) fn align_content_shift(style: &BoxStyle, free: f32) -> f32 {
        let free = if style.align_content_unsafe() { free } else { free.max(0.0) };
        match style.align_content() {
            AlignValue::Center | AlignValue::SpaceAround | AlignValue::SpaceEvenly => free * 0.5,
            AlignValue::End | AlignValue::FlexEnd | AlignValue::SelfEnd => free,
            _ => 0.0,
        }
    }

    /// Quirks mode counts the padding and border of a table cell in its height.
    pub(crate) fn cell_block_sizing(kind: BoxKind, style: &BoxStyle, space: &ConstraintSpace) -> BoxSizing {
        if kind == BoxKind::TableCell && space.quirks_mode { BoxSizing::BorderBox } else { style.box_sizing }
    }

    pub(crate) fn explicit_block_size(style: &BoxStyle, space: &ConstraintSpace, pb_block: f32, mode: WritingMode) -> Option<f32> {
        let basis = height_basis(space);
        let (size, min, max) = if mode.is_vertical() {
            (style.width, style.min_width(), style.max_width())
        } else {
            (style.height, style.min_height(), style.max_height())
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

    pub(crate) fn style_uses_room(style: &BoxStyle) -> bool {
        let room = |value: LengthPctAuto| {
            value.has_percentage() || matches!(value, LengthPctAuto::CalcSize { .. })
        };
        style.writing_mode.is_vertical()
            || style.padding().iter().any(|value| !matches!(value, LengthPct::Px(_)))
            || style.margin.iter().any(|value| value.has_percentage())
            || room(style.width)
            || room(style.min_width())
            || room(style.max_width())
            || room(style.height)
            || room(style.min_height())
            || room(style.max_height())
    }

    /// Measure the content-box min-content and max-content inline sizes of a block.
    pub fn measure_block(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
        let boxes = ctx.boxes;
        let Some(node) = boxes.get(box_id) else { return IntrinsicSizes::default() };
        let node_style = boxes.style_by_id(node.style_id);
        let mode = node_style.writing_mode;
        let dir = node_style.direction;
        if style_uses_room(node_style)
            || (space.quirks_mode && crate::fc::given_height::follows_container(node_style))
        {
            ctx.reads_room = true;
        }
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
        if node_style.has_inline_size_containment() {
            let intrinsic = node_style.contain_intrinsic_inline(mode);
            accum.min = intrinsic;
            accum.max = intrinsic;
        } else {
            for child in boxes.children(box_id) {
                let Some(child_node) = boxes.get(child) else { continue };
                let child_style = boxes.style_by_id(child_node.style_id);
                if is_oof(child_style) { continue; }
                if matches!(child_style.float, FloatSide::Left | FloatSide::Right)
                    || child_style.writing_mode.is_vertical() != mode.is_vertical()
                    || child_style.padding().iter().any(|value| !matches!(value, LengthPct::Px(_)))
                    || child_style.margin.iter().any(|value| value.has_percentage())
                {
                    ctx.reads_room = true;
                }
                // Their percentages count from the width being measured, so they add nothing.
                let child_edges = resolve_edges(child_style, 0.0, mode, dir);
                let outer_pb = logical_inline_extent(&child_edges);
                let margin = child_edges.logical.margin;
                let margins = [margin.inline_start.unwrap_or(0.0), margin.inline_end.unwrap_or(0.0)];
                let floats = accum.floats[0] + accum.floats[1];
                if floats > 0.0 && child_node.kind == BoxKind::AnonymousBlock && ctx.has_only_inline_children(child) {
                    let (sizes, run) = crate::fc::inline::measure_beside_floats(ctx, child, &child_space, floats);
                    // Content without a width keeps the floats around it on one line.
                    if run != floats || sizes.max_content > floats { accum.add_lines(sizes, run); }
                    continue;
                }
                let (min, max) = if child_style.writing_mode.is_vertical() != mode.is_vertical() {
                    let block = orthogonal_inline_contribution(ctx, child, child_style, &child_space);
                    (block, block)
                } else {
                    let intrinsic = measure_box(ctx, child, &child_space);
                    (
                        intrinsic.min_content.max(0.0) + outer_pb,
                        intrinsic.max_content.max(intrinsic.min_content).max(0.0) + outer_pb,
                    )
                };
                accum.add(child_style, margins, min, max, beside_floats(ctx, child, child_node.kind, child_style), dir);
            }
        }
        let inline_style = if mode.is_vertical() { node_style.height } else { node_style.width };
        if let (true, Some(ratio), Some(block)) = (inline_style.is_auto_sizing(), node_style.aspect_ratio(), explicit_block) {
            let border_box = ratio_border_box(node_style);
            let inline = ratio_inline_from_block(ratio, block, pb_inline, pb_block, mode.is_vertical(), border_box);
            (accum.min, accum.max) = (inline, inline);
        }
        finalize_intrinsic(node_style, space.pct_inline, pb_inline, accum, mode, space.ignore_preferred_inline)
    }

    /// The height that the parent sets for a box. One that comes from a cell ends at its children.
    fn definite_basis(space: &ConstraintSpace, kind: BoxKind) -> Option<f32> {
        let applies = kind == BoxKind::TableCell || !space.pct_block_from_cell;
        space.pct_block.or(space.fixed_block).filter(|_| space.definite_block && applies)
    }

    /// What percentage heights in a box refer to. `own` is the height that the box has itself.
    #[inline(never)]
    fn percent_basis(space: &ConstraintSpace, kind: BoxKind, own: Option<f32>, quirks_body: Option<f32>) -> Option<f32> {
        let definite = definite_basis(space, kind);
        // The height of a cell is only a minimum, and percentages in it refer to the used one.
        let of_cell = definite.filter(|_| kind == BoxKind::TableCell);
        let given = space.pct_block.or(space.fixed_block);
        let inherited = given.filter(|_| space.quirks_mode && !space.pct_block_from_cell);
        of_cell.or(own).or(definite).or(quirks_body).or(inherited)
    }

    /// Lay out a block box in `space` and return its allocated fragment id.
    pub fn layout_block(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace, parent_exclusions: &mut ExclusionSpace) -> FragmentId {
        let is_balanced = ctx.column_trial.is_none() && ctx.boxes.get(box_id).is_some_and(|node| {
            let style = ctx.boxes.style_by_id(node.style_id);
            style.is_multicol() && style.column_fill() == ColumnFill::Balance
        });
        if is_balanced {
            return layout_balanced_columns(ctx, box_id, space, parent_exclusions);
        }
        layout_block_inner(ctx, box_id, space, parent_exclusions, None).0
    }

    /// How often the content of balanced columns is laid out again for the height they got.
    const MAX_COLUMN_TRIALS: usize = 4;

    /// Lay out a balanced multi-column box. Columns inside it are as high as its own, which are
    /// only known once the content is balanced, so the content is laid out until they agree.
    /// The first layout has no limit and balances the columns inside, whatever their fill. When
    /// none of them is cut, it is repeated with their own fill.
    #[inline(never)]
    fn layout_balanced_columns(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace, exclusions: &mut ExclusionSpace) -> FragmentId {
        let mark = ctx.fragments.mark();
        let oof_mark = ctx.oof_candidates.len();
        ctx.ignored_column_fill = false;
        let mut trial = ColumnTrial { box_id, height: f32::INFINITY, too_low: 0.0 };
        ctx.column_trial = Some(trial);
        let mut fragment = layout_block_inner(ctx, box_id, space, exclusions, None).0;
        ctx.column_trial = None;
        for _ in 0..MAX_COLUMN_TRIALS {
            let height = match around_columns(ctx, fragment) {
                height if height > 0.0 => height,
                _ if std::mem::take(&mut ctx.ignored_column_fill) => f32::NEG_INFINITY,
                _ => break,
            };
            if (height - trial.height).abs() < 1.0 / 32.0 {
                break;
            }
            if height > trial.height {
                trial.too_low = trial.too_low.max(trial.height);
            }
            trial.height = height;
            ctx.fragments.rollback(mark);
            ctx.oof_candidates.truncate(oof_mark);
            forget_layouts(ctx, box_id);
            ctx.column_trial = Some(trial);
            fragment = layout_block_inner(ctx, box_id, space, exclusions, None).0;
            ctx.column_trial = None;
        }
        fragment
    }

    /// Drop the cached layouts inside a box whose fragments were rolled back.
    fn forget_layouts(ctx: &mut LayoutCtx<'_>, box_id: BoxId) {
        let mut stack = vec![box_id];
        while let Some(id) = stack.pop() {
            ctx.cache.invalidate_box(id);
            stack.extend(ctx.boxes.children(id));
        }
    }

    fn around_columns(ctx: &LayoutCtx<'_>, fragment: FragmentId) -> f32 {
        match ctx.fragments.get(fragment).map(|fragment| fragment.payload()) {
            Some(FragmentPayload::Columns(index)) => ctx.fragments.column_info(index).map_or(0.0, |info| info.around_columns),
            _ => 0.0,
        }
    }

    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    fn layout_block_inner(ctx: &mut LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace, parent_exclusions: &mut ExclusionSpace, forced_inline: Option<f32>) -> (FragmentId, IntrinsicSizes) {
        let boxes = ctx.boxes;
        let Some(node) = boxes.get(box_id) else { return (ctx.alloc_empty_fragment(box_id), IntrinsicSizes::default()) };
        let style = boxes.style_by_id(node.style_id);
        let content_sized = space.content_sized_box(box_id, style);
        let (style, space) = content_sized.as_deref().map_or((style, space), |own| (&own.0, &own.1));
        let limited = ctx.own_limits(box_id, style, space);
        let style = limited.as_deref().unwrap_or(style);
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
        // A margin that leaves the box moves it only along the block axis of its container.
        let has_same_axis = is_root_box || space.cb_writing_mode == mode;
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
        let block_sizing = cell_block_sizing(node.kind, style, space);
        let inline_style = if mode.is_vertical() { style.height } else { style.width };
        let block_style = if mode.is_vertical() { style.width } else { style.height };
        let min_inline_style = if mode.is_vertical() { style.min_height() } else { style.min_width() };
        let max_inline_style = if mode.is_vertical() { style.max_height() } else { style.max_width() };
        let min_block_style = if mode.is_vertical() { style.min_width() } else { style.min_height() };
        let max_block_style = if mode.is_vertical() { style.max_width() } else { style.max_height() };
        let overflow_inline = if mode.is_vertical() { style.overflow_y } else { style.overflow_x };
        let justify_block = space.used_inline.is_none()
            && forced_inline.is_none()
            && !space.orthogonal
            && matches!(style.position, PositionKind::Static | PositionKind::Relative)
            && style.float == FloatSide::None
            && matches!(style.display, DisplayMode::Block | DisplayMode::FlowRoot | DisplayMode::ListItem);
        let (justify, justify_safe) = if justify_block {
            block_justify(ctx, box_id, style)
        } else {
            (AlignValue::Stretch, false)
        };
        let inline_auto = inline_style.is_auto_sizing() || matches!(inline_style, LengthPctAuto::Stretch);
        let block_fit = inline_auto && if justify_block && !matches!(justify, AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch) {
            true
        } else {
            fits_content(ctx, box_id, space)
        };
        let width_intrinsic = inline_style.is_intrinsic_size();
        let intrinsic_inline = (width_intrinsic || (inline_style.is_auto_sizing() && space.orthogonal) || block_fit).then(|| ctx.measure_for_width(box_id, space, inline_style));
        let (mut content_inline, mut margin_inline_start, mut margin_inline_end) = if let Some(used) = space.used_inline {
            (used.max(0.0), edges.logical.margin.inline_start.unwrap_or(0.0), edges.logical.margin.inline_end.unwrap_or(0.0))
        } else {
            let mut plan = resolve_inline(style, space, &edges, forced_inline, intrinsic_inline, mode, justify, justify_safe);
            if justify_block && matches!(justify, AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch) {
                align_in_parent(ctx, box_id, space, &edges, pb_inline, &mut plan);
            }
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
            let sizing = block_sizing;
            let min_h = block_bound(min_block_style, block_basis, stretch_basis, block_margins, space.stretch_collapses, pb_block, sizing)
                .unwrap_or_else(|| min_block_style.calc_size_auto_limit(0.0, pb_block, sizing, block_basis)).max(0.0);
            let max_h = block_bound(max_block_style, block_basis, stretch_basis, block_margins, space.stretch_collapses, pb_block, sizing)
                .unwrap_or_else(|| max_block_style.calc_size_auto_limit(f32::INFINITY, pb_block, sizing, block_basis)).max(min_h);
            // Limits on the height of a table cell do nothing.
            let (min_h, max_h) = if node.kind == BoxKind::TableCell { (0.0, f32::INFINITY) } else { (min_h, max_h) };
            let explicit = block_bound(block_style, block_basis, stretch_basis, block_margins, space.stretch_collapses, pb_block, sizing).map(|height| height.max(min_h).min(max_h));
            (min_h, max_h, explicit)
        };
        let block_auto = block_style.is_auto_sizing()
            || (block_style == LengthPctAuto::Stretch && explicit_content.is_none());
        let elem_named = |name: &str| node_id.and_then(|id| ctx.doc.and_then(|d| d.element(id))).is_some_and(|el| &*el.local_name == name);
        let is_fieldset = elem_named("fieldset");
        let rendered_legend = is_fieldset
            .then(|| crate::fc::fieldset::rendered_legend_child(ctx, box_id))
            .flatten();
        let is_html = elem_named("html");
        let is_body = elem_named("body");
        let body_fill = is_body
            && space.quirks_mode
            && block_auto
            && style.float == FloatSide::None
            && matches!(style.display, DisplayMode::Block | DisplayMode::FlowRoot)
            && matches!(style.position, PositionKind::Static | PositionKind::Relative);
        let html_fill = is_html && space.quirks_mode && block_auto;
        let html_fill_content = (html_fill && space.used_block.is_none() && explicit_content.is_none())
            .then(|| {
                let basis = space.pct_block.or(space.fixed_block).unwrap_or(space.available.block);
                let fill = (basis - margin_block_start_initial - margin_block_end_initial - pb_block).max(0.0);
                fill.max(min_h).min(max_h)
            });
        let fill_basis = (body_fill && space.used_block.is_none() && explicit_content.is_none())
            .then_some(space.available.block);
        let vertical = mode.is_vertical();
        let width_definite = space.used_inline.is_some()
            || width_intrinsic
            || bound_content(inline_style, Some(basis), pb_inline, style.box_sizing).is_some();
        let min_w = bound_content(min_inline_style, Some(basis), pb_inline, style.box_sizing).unwrap_or(0.0).max(0.0);
        let max_w = bound_content(max_inline_style, Some(basis), pb_inline, style.box_sizing).unwrap_or(f32::INFINITY).max(min_w);
        let mut ratio_derived_block = None;
        let mut inline_derived = false;
        if let Some(ratio) = style.aspect_ratio().filter(|r| r.is_finite() && *r > 0.0) {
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
                let inline_auto = matches!(inline_style, LengthPctAuto::Auto | LengthPctAuto::Stretch | LengthPctAuto::MinContent | LengthPctAuto::MaxContent | LengthPctAuto::FitContent | LengthPctAuto::CalcSize { .. });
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
        let multicol = style.is_multicol();
        let multicol_spec = crate::fc::multicol::column_spec(style, content_inline, multicol);
        let layout_inline = multicol_spec.map_or(content_inline, |spec| spec.width);
        let establishes = establishes_bfc_ctx(ctx, box_id, style, multicol) || space.is_new_bfc || is_root_element_box(ctx, box_id, node_id);
        let mut local_exclusions = ExclusionSpace::new();
        let exclusions: &mut ExclusionSpace = if establishes { &mut local_exclusions } else { parent_exclusions };
        let (content_origin_x, content_origin_y) = (border[3] + padding[3], border[0] + padding[0]);
        let look_through = if node.kind == BoxKind::AnonymousBlock { block_basis } else { None };
        // Percentages reach past every auto height, up to the space that the body fills.
        let quirks_body = (body_fill && space.used_block.is_none())
            .then(|| (space.available.block - margin_block_start_initial - margin_block_end_initial - pb_block).max(0.0));
        let percent_content = if block_style.is_auto_basis_calc() { None } else { explicit_content.filter(|_| space.grown_box != Some(box_id)) };
        let child_pct_block = if block_style.is_auto_basis_calc() { None } else { percent_basis(space, node.kind, percent_content.or(look_through), quirks_body) };
        let margin = logical_to_physical_margins(LogicalMargins {
            inline_start: Some(margin_inline_start), inline_end: Some(margin_inline_end),
            block_start: Some(margin_block_start_initial), block_end: Some(margin_block_end_initial),
        }, mode, cb_dir);
        let stacking = ctx.creates_stacking_context(box_id);
        let (known_fragment, flow_start) = ctx.take_flow_start(box_id).unzip();
        let clips = clips_overflow_ctx(ctx, box_id, style);
        let fragment_id = known_fragment.unwrap_or_else(|| ctx.fragments.alloc_fragment(
            finished_block_init(box_id, node_id, PhysicalRect::default(), padding, border, margin, style, stacking, clips),
        ));
        if known_fragment.is_some() {
            ctx.fragments.clear_collapsed_margin(fragment_id);
            // What reads the block before it has its size must find what a new fragment has.
            // Sticky boxes in it take the size of their scroll container like that.
            if let Some(fragment) = ctx.fragments.get_mut(fragment_id) { fragment.border_rect = PhysicalRect::default(); }
        }
        let collapse_top = !establishes && has_same_axis && edges.logical.border.block_start == 0.0 && edges.logical.padding.block_start == 0.0;
        let collapse_bottom = !establishes && has_same_axis && edges.logical.border.block_end == 0.0 && edges.logical.padding.block_end == 0.0;
        let (bfc_inline_offset, bfc_block_offset, bfc_container_inline) = if establishes {
            (0.0, 0.0, layout_inline)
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
        let quirks_edges = space.quirks_mode && !ctx.doc.is_some_and(|doc| doc.is_terminal_mode());
        let quirks_container = quirks_edges && (is_body || node.kind == BoxKind::TableCell);
        let top_edge_quirky = quirks_container || space.top_strut.ignores_quirky;
        let walker_quirky = quirks_container || (collapse_top && space.top_strut.ignores_quirky);
        let mut collapsed_top = MarginStrut::default();
        collapsed_top.ignores_quirky = top_edge_quirky;
        append_start_margin(&mut collapsed_top, ctx.doc, node_id, margin_block_start_initial);
        let mut pending = MarginStrut::default();
        pending.ignores_quirky = walker_quirky;
        let mut open_strut = if collapse_top { space.top_strut } else { MarginStrut::default() };
        open_strut.ignores_quirky |= walker_quirky;
        let oof_mark = ctx.oof_candidates.len();
        let provisional_block = explicit_content.unwrap_or(0.0);
        let provisional_phys = if vertical { PhysicalSize { width: provisional_block, height: layout_inline } } else { PhysicalSize { width: layout_inline, height: provisional_block } };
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
        let content_block_origin = edges.logical.border.block_start + own_padding.block_start;
        let column_block = match ctx.column_trial {
            Some(trial) if trial.box_id == box_id => Some(trial.height).filter(|height| height.is_finite()),
            _ => explicit_content,
        };
        let doc = ctx.doc;
        let (mut ask_start, mut ask_end) = crate::fc::text_box::asks(style, space);
        if crate::fc::text_box::ignores(ctx, box_id) {
            ask_start = false;
            ask_end = false;
        }
        let start_receiver = ask_start
            .then(|| crate::fc::text_box::receiver(ctx.boxes, doc, box_id, false))
            .flatten();
        let end_receiver = ask_end
            .then(|| crate::fc::text_box::receiver(ctx.boxes, doc, box_id, true))
            .flatten();
        let mut walker = Walker {
            marker: ctx.line_marker(box_id),
            trim_start: ask_start,
            trim_end: ask_end,
            start_receiver,
            end_receiver,
            ctx, exclusions, space, content_inline: layout_inline, content_phys: provisional_phys,
            span_inline: multicol_spec.map(|_| content_inline).or(space.span_inline.filter(|_| !establishes && !style.is_fixed_cb())),
            definite_content_block: percent_content.or(look_through).or(html_fill_content), child_pct_block,
            multicol_block: multicol_spec.and(column_block),
            mode, dir: box_dir, content_origin_x, content_origin_y,
            logical_padding: own_padding,
            border_start: LogicalPoint { inline: edges.logical.border.inline_start, block: edges.logical.border.block_start },
            scroll_end, reverse_x, reverse_y,
            container_frag: fragment_id, cursor: 0.0, pending, column_start: 0.0, column_ended: false,
            collapse_top_open: collapse_top, collapse_bottom_allowed: collapse_bottom, collapsed_top,
            stretch_collapses: (collapse_top, collapse_bottom),
            quirk_pct_block: explicit_content.or(definite_basis(space, node.kind)).is_none(),
            pct_block_from_cell: node.kind == BoxKind::TableCell,
            open_strut,
            parent_margin_bottom: margin_block_end_initial,
            bfc_inline_offset, bfc_block_offset, bfc_container_inline,
            first_baseline: None, last_baseline: None,
            baseline_in_children: false,
            ink: PhysicalRect { x: 0.0, y: 0.0, width: 0.0, height: 0.0 },
            max_x: 0.0, max_y: 0.0, min_x: 0.0, min_y: 0.0, intrinsic: IntrinsicAccum::default(),
            has_solid_child: false,
            cleared_end: false,
            waiting: Vec::new(),
            skip_child: None,
            fieldset_content: if is_fieldset { crate::fc::fieldset::content_container(boxes, box_id) } else { None },
            fieldset_limit: max_h,
            prev_border_bottom: None, prev_gap: 0.0, moved_by_child: 0.0,
        };
        let legend_border_block = if vertical { if mode.starts_right() { border[1] } else { border[3] } } else { border[0] };
        let legend_inline_start = if vertical { border[0] + padding[0] } else { border[3] + padding[3] };
        let legend_layout = rendered_legend.and_then(|legend| walker.lay_out_legend(legend, legend_border_block, explicit_content, max_h, mode));
        let flow_ends = walker.walk(box_id, flow_start.flatten());
        walker.finish_marker();
        let Walker { ctx, exclusions, mut cursor, pending, first_baseline, last_baseline, baseline_in_children, ink, max_x, max_y, min_x, min_y, intrinsic, mut has_solid_child, collapse_top_open, cleared_end, collapse_bottom_allowed, mut collapsed_top, parent_margin_bottom, prev_gap, .. } = walker;
        if ctx.boxes.has_ruby() && prev_gap > 0.0 {
            ctx.fragments.set_inline_bottom_gap(fragment_id, prev_gap);
        }
        let legend_inset = legend_layout.map_or(0.0, |legend| legend.inset);
        if let Some(legend) = legend_layout {
            legend.place(ctx, legend_border_block, legend_inline_start, content_inline, box_dir, mode);
            ctx.fragments.append_child(fragment_id, legend.fragment);
            cursor += legend_inset;
            has_solid_child = true;
        }
        let mut pending = if quirks_edges && node.kind == BoxKind::TableCell {
            quirky_cell_end(ctx, boxes, box_id, layout_inline, mode, box_dir)
        } else {
            pending
        };
        let used_height_zero = explicit_content.unwrap_or(0.0).max(min_h).min(max_h).max(0.0) <= 0.0;
        let self_collapsing_parent = !establishes
            && edges.logical.border.block_start == 0.0 && edges.logical.padding.block_start == 0.0 && edges.logical.border.block_end == 0.0 && edges.logical.padding.block_end == 0.0
            && used_height_zero && cursor <= 0.0 && !has_solid_child && !cleared_end
            && !matches!(style.display, DisplayMode::Table | DisplayMode::InlineTable | DisplayMode::Flex | DisplayMode::InlineFlex | DisplayMode::Grid | DisplayMode::InlineGrid | DisplayMode::InlineBlock | DisplayMode::FlowRoot);
        // Margins that went through all children join the ones at the top edge.
        if collapse_top_open && !self_collapsing_parent {
            collapsed_top.combine(std::mem::take(&mut pending));
        }
        let has_open_end = collapse_bottom_allowed && !cleared_end;
        let content_end = cursor.max(0.0);
        let is_within_limits = min_h <= content_end + 1e-4 && content_end <= max_h + 1e-4;
        let collapse_bottom_allowed = has_open_end && block_auto && explicit_content.is_none() && is_within_limits;
        let (auto_content, effective_margin_top, effective_margin_bottom) = if self_collapsing_parent {
            let mut combined = collapsed_top;
            combined.combine(pending);
            let before_end = combined;
            append_end_margin(&mut combined, ctx.doc, node_id, parent_margin_bottom);
            ctx.fragments.set_collapsed_margin(fragment_id, combined, before_end);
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
            let auto = if has_open_end { content_end } else { (cursor + pending.sum()).max(0.0) };
            (auto, top, bottom)
        };
        let auto_min = if style.has_size_containment() {
            style.contain_intrinsic_block(mode)
        } else if establishes {
            auto_content.max(exclusions.max_float_block_end())
        } else {
            auto_content
        };
        let ratio_auto_min = if min_block_style.is_auto_sizing() && matches!(style.overflow_y, OverflowMode::Visible | OverflowMode::Clip) { auto_min } else { 0.0 };
        let mut content_block = if block_auto {
            ratio_derived_block.map_or_else(
                || explicit_content.unwrap_or(auto_min),
                |derived| derived.max(ratio_auto_min),
            )
        } else if node.kind == BoxKind::TableCell && space.used_block.is_none() {
            // The height of a cell never cuts its content.
            explicit_content.unwrap_or(auto_min).max(auto_min)
        } else {
            explicit_content.unwrap_or(auto_min)
        };
        let fragmentainer = space.fragmentainer_block_size.map(|block| {
            let block = block.max(0.0);
            (block, space.fragmentainer_offset.rem_euclid(block.max(1.0)))
        });
        let is_measured = multicol_spec.is_some() && style.column_fill() != ColumnFill::Balance
            && ctx.column_trial.is_some_and(|trial| trial.box_id != box_id && trial.height == f32::INFINITY);
        ctx.ignored_column_fill |= is_measured;
        let fill = if is_measured { ColumnFill::Balance } else { style.column_fill() };
        let multicol_height = multicol_spec.map(|spec| {
            let (height, _) = crate::fc::multicol::layout_columns(
                boxes,
                &mut *ctx.fragments,
                fragment_id,
                &mut ctx.oof_candidates[oof_mark..],
                content_block_origin + legend_inset,
                style,
                fill,
                spec,
                explicit_content.map(|height| (height - legend_inset).max(0.0)),
                cursor - legend_inset + pending.sum(),
                (min_h - legend_inset).max(0.0),
                (max_h - legend_inset).max(0.0),
                content_origin_x,
                content_origin_y + legend_inset,
                fragmentainer,
                ctx.column_trial.filter(|trial| trial.box_id == box_id),
            );
            height + legend_inset
        });
        if let Some(height) = multicol_height {
            content_block = explicit_content.unwrap_or(height);
        }
        if let Some(fill) = html_fill_content {
            if explicit_content.is_none() && ratio_derived_block.is_none() {
                content_block = content_block.max(fill);
            }
        }
        if let Some(fill_basis) = fill_basis {
            if explicit_content.is_none() && ratio_derived_block.is_none() {
                let fill = (fill_basis - effective_margin_top - effective_margin_bottom - pb_block).max(0.0);
                content_block = content_block.max(fill);
            }
        }
        if space.used_block.is_none() {
            content_block = block_style.calc_size_auto(content_block, pb_block, block_sizing, block_basis);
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
                shift_children(ctx, fragment_id, delta, 0.0);
            }
        }
        if let Some(legend) = legend_layout.filter(|_| vertical) {
            if let Some(fragment) = ctx.fragments.get_mut(legend.fragment) {
                fragment.border_rect.x = if mode.starts_right() {
                    (border_block - fragment.border_rect.width).max(0.0)
                } else {
                    0.0
                };
            }
        }
        let align_shift = if multicol_spec.is_some() {
            0.0
        } else {
            let align_extent = auto_content.max(if establishes { exclusions.max_float_block_end() } else { 0.0 });
            align_content_shift(style, content_block - align_extent)
        };
        if align_shift != 0.0 {
            let (dx, dy) = physical_shift(align_shift, mode);
            shift_children(ctx, fragment_id, dx, dy);
            if let Some(legend) = legend_layout.and_then(|legend| ctx.fragments.get_mut(legend.fragment)) {
                legend.border_rect.x -= dx;
                legend.border_rect.y -= dy;
            }
            border_rect.x += dx;
            border_rect.y += dy;
        }
        // Only now is the size known that these positions are converted with.
        resolve_static_positions(ctx.boxes, &mut ctx.oof_candidates[oof_mark..], align_shift, border_phys, mode, style.direction);
        let border_local = PhysicalRect { x: 0.0, y: 0.0, width: border_phys.width, height: border_phys.height };
        // A scroll container shows nothing outside of its box, wherever its content ends. What gets
        // out of it belongs to a containing block further up.
        let ink_overflow = if is_scroll_container(ctx, box_id, style) { border_local } else { union_rect(border_local, ink) };
        let scroll_width = max_x.max(border_phys.width) - min_x.min(0.0);
        let scroll_height = max_y.max(border_phys.height) - min_y.min(0.0);
        let scroll_overflow = PhysicalSize { width: scroll_width, height: scroll_height };
        if let Some(fragment) = ctx.fragments.get_mut(fragment_id) {
            fragment.border_rect = border_rect;
            fragment.set_first_baseline(first_baseline);
            fragment.set_last_baseline(last_baseline);
            fragment.set_baseline_in_children(baseline_in_children);
        }
        if multicol_spec.is_some() {
            crate::fc::multicol::update_baselines(&mut *ctx.fragments, fragment_id, style);
        }
        ctx.fragments.set_ink_overflow(fragment_id, ink_overflow);
        ctx.fragments.set_scroll_overflow(fragment_id, scroll_overflow);
        if style.position == PositionKind::Sticky {
            record_sticky(ctx, box_id, fragment_id, style, PhysicalSize { width: content_inline, height: content_block });
        }
        let is_resumable = !vertical && multicol_spec.is_none() && rendered_legend.is_none() && align_shift == 0.0
            && exclusions.is_empty();
        if is_resumable && !ask_end {
            ctx.keep_flow(box_id, fragment_id, space, flow_ends);
        }
        ctx.last_block_is_solid = has_solid_child;
        (fragment_id, intrinsic)
    }

    // The helpers below stay out of `layout_block_inner`: its frame is repeated for every nested
    // block, and deep trees run out of stack when it holds their temporaries.
    #[inline(never)]
    fn shift_children(ctx: &mut LayoutCtx<'_>, parent: FragmentId, dx: f32, dy: f32) {
        let children: Vec<FragmentId> = ctx.fragments.children(parent).collect();
        for child in children {
            if let Some(fragment) = ctx.fragments.get_mut(child) {
                fragment.border_rect.x += dx;
                fragment.border_rect.y += dy;
            }
        }
    }

    #[inline(never)]
    pub(crate) fn record_sticky(ctx: &mut LayoutCtx<'_>, box_id: BoxId, fragment_id: FragmentId, style: &BoxStyle, content: PhysicalSize) {
        let cb_frag = ctx.ancestor_fragment(box_id);
        let cb_rect = cb_frag.and_then(|id| ctx.fragments.get(id).map(|f| { let b = f.border(ctx.fragments); let p = f.padding_rect(ctx.fragments); PhysicalRect { x: b.left, y: b.top, width: p.width, height: p.height } })).unwrap_or(PhysicalRect { x: 0.0, y: 0.0, width: content.width, height: content.height });
        let scroll = ctx.scroll_container_fragment(box_id);
        crate::fc::replaced_oof::record_sticky_constraint_in(ctx, fragment_id, style, cb_rect, cb_frag, scroll);
    }

    #[inline(never)]
    fn resolve_static_positions(boxes: &BoxTree, candidates: &mut [OofCandidate], align_shift: f32, border_phys: PhysicalSize, mode: WritingMode, direction: Direction) {
        for candidate in candidates.iter_mut().filter(|candidate| candidate.origin.is_none()) {
            let OofStaticPosition { x: inline, y: block, .. } = candidate.static_pos;
            let point = LogicalPoint { inline, block: block + align_shift };
            candidate.static_pos = OofStaticPosition::at_start(point, border_phys, mode, direction);
            if let Some(style) = boxes.style(candidate.box_id) {
                crate::fc::replaced_oof::align_static(&mut candidate.static_pos, style, mode);
            }
        }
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
        trim_start: bool,
        trim_end: bool,
        start_receiver: Option<BoxId>,
        end_receiver: Option<BoxId>,
        ctx: &'a mut LayoutCtx<'b>, exclusions: &'a mut ExclusionSpace, space: &'a ConstraintSpace,
        content_inline: f32, content_phys: PhysicalSize, span_inline: Option<f32>, definite_content_block: Option<f32>, child_pct_block: Option<f32>,
        multicol_block: Option<f32>,
        content_origin_x: f32, content_origin_y: f32, logical_padding: LogicalEdges,
        border_start: LogicalPoint,
        scroll_end: crate::fc::ScrollEnd, reverse_x: bool, reverse_y: bool,
        mode: WritingMode, dir: Direction,
        container_frag: FragmentId, cursor: f32, pending: MarginStrut, column_start: f32, column_ended: bool,
        collapse_top_open: bool, collapse_bottom_allowed: bool, collapsed_top: MarginStrut,
        stretch_collapses: (bool, bool),
        quirk_pct_block: bool,
        pct_block_from_cell: bool,
        /// Margins already counted in `bfc_block_offset` while the top edge can still collapse.
        open_strut: MarginStrut,
        /// How far the margins of the first in-flow child moved this block.
        moved_by_child: f32,
        parent_margin_bottom: f32,
        bfc_inline_offset: f32, bfc_block_offset: f32, bfc_container_inline: f32,
        first_baseline: Option<f32>, last_baseline: Option<f32>,
        baseline_in_children: bool,
        ink: PhysicalRect, max_x: f32, max_y: f32, min_x: f32, min_y: f32, intrinsic: IntrinsicAccum,
        has_solid_child: bool,
        /// Whether the last children collapse through and one of them has clearance.
        cleared_end: bool,
        waiting: Vec<Waiting>,
        skip_child: Option<BoxId>,
        /// The box that fills the height a fieldset has below its legend.
        fieldset_content: Option<BoxId>,
        fieldset_limit: f32,
        /// Border box bottom of the previous in-flow sibling, in this block's content space.
        prev_border_bottom: Option<f32>,
        /// Empty space below the last line of that sibling.
        prev_gap: f32,
    }

    impl Walker<'_, '_> {
        fn walk(&mut self, box_id: BoxId, start: Option<FlowStart>) -> FlowEnds {
            let boxes = self.ctx.boxes;
            let mut ends = FlowEnds::default();
            let mut next = boxes.get(box_id).and_then(|node| node.first_child);
            let mut count = 0;
            if let Some(start) = start {
                self.go_on_from(&start.state);
                (next, count) = (start.next, FEW_CHILDREN);
                ends.end = Some(start.state);
            }
            while let Some(child) = next {
                next = boxes.get(child).and_then(|node| node.next_sibling);
                count += 1;
                let is_end = next.is_none() && count > FEW_CHILDREN;
                if is_end { ends.before_last = self.state(); }
                let queued = self.ctx.oof_candidates.len();
                self.visit(child);
                self.note_waiting(child, queued);
                if is_end { ends.end = self.state(); }
            }
            ends
        }

        fn note_waiting(&mut self, child: BoxId, queued: usize) {
            let Some(&first) = self.ctx.oof_candidates.get(queued) else { return };
            if self.waiting.len() > MAX_WAITING { return; }
            let is_own = first.box_id == child && first.origin.is_none();
            self.waiting.push(if is_own { Waiting::Own(first) } else { Waiting::In(child) });
        }

        #[inline(never)]
        fn state(&self) -> Option<Rc<FlowState>> {
            (self.waiting.len() <= MAX_WAITING).then(|| Rc::new(FlowState {
                cursor: self.cursor, pending: self.pending,
                collapse_top_open: self.collapse_top_open, collapsed_top: self.collapsed_top, open_strut: self.open_strut,
                bfc_block_offset: self.bfc_block_offset,
                first_baseline: self.first_baseline, last_baseline: self.last_baseline, baseline_in_children: self.baseline_in_children,
                ink: self.ink, max: (self.max_x, self.max_y), min: (self.min_x, self.min_y),
                has_solid_child: self.has_solid_child, waiting: self.waiting.clone(),
            }))
        }

        #[inline(never)]
        fn go_on_from(&mut self, state: &FlowState) {
            (self.cursor, self.pending) = (state.cursor, state.pending);
            (self.collapse_top_open, self.collapsed_top, self.open_strut) = (state.collapse_top_open, state.collapsed_top, state.open_strut);
            self.bfc_block_offset = state.bfc_block_offset;
            (self.first_baseline, self.last_baseline, self.baseline_in_children) = (state.first_baseline, state.last_baseline, state.baseline_in_children);
            self.ink = state.ink;
            ((self.max_x, self.max_y), (self.min_x, self.min_y)) = (state.max, state.min);
            self.has_solid_child = state.has_solid_child;
            self.waiting.clone_from(&state.waiting);
            self.ctx.queue_again(&state.waiting);
        }

        fn visit(&mut self, child: BoxId) {
            if Some(child) == self.skip_child { return; }
            let boxes = self.ctx.boxes;
            let Some(node) = boxes.get(child) else { return };
            let style = boxes.style_by_id(node.style_id);
            if is_oof(style) {
                if !node.is_outside_marker() { self.push_oof(child, style); }
                return;
            }
            if matches!(style.float, FloatSide::Left | FloatSide::Right) { self.layout_float(child, style); return; }
            self.layout_in_flow(child, style, node.kind);
            if self.start_receiver == Some(child) && node.kind == BoxKind::AnonymousBlock {
                self.raise_leading_floats(child);
            }
        }

        /// Move the floats before the first line up with that line when its start is trimmed. The
        /// room they take from the lines stays where it was.
        #[inline(never)]
        fn raise_leading_floats(&mut self, holder: BoxId) {
            let mut trim = None;
            for id in self.ctx.fragments.children(self.container_frag) {
                let Some(fragment) = self.ctx.fragments.get(id) else { continue };
                if fragment.box_id == holder {
                    trim = crate::fc::text_box::start_trim_of(self.ctx, id, self.mode);
                    break;
                }
            }
            let Some(trim) = trim.filter(|trim| *trim != 0.0) else { return };
            let mut floats = Vec::new();
            for id in self.ctx.fragments.children(self.container_frag) {
                let Some(fragment) = self.ctx.fragments.get(id) else { continue };
                if fragment.box_id == holder { break; }
                if fragment.is_float() { floats.push(id); }
            }
            let (dx, dy) = physical_shift(-trim, self.mode);
            for id in floats {
                let Some(margin) = self.ctx.fragments.get(id).map(|f| f.margin(self.ctx.fragments)) else { continue };
                if let Some(fragment) = self.ctx.fragments.get_mut(id) {
                    fragment.border_rect.x += dx;
                    fragment.border_rect.y += dy;
                }
                self.include_child(id, margin, (0.0, 0.0));
            }
        }

        #[inline(never)]
        fn lay_out_legend(&mut self, legend: BoxId, border_block: f32, explicit: Option<f32>, max_h: f32, mode: WritingMode) -> Option<crate::fc::fieldset::Legend> {
            let boxes = self.ctx.boxes;
            let mut space = self.child_space(boxes.style_by_id(boxes.get(legend)?.style_id));
            let available = self.span_inline.unwrap_or(self.content_inline);
            space.available.inline = available;
            space.pct_inline = Some(available);
            space.fixed_inline = Some(available);
            let prepared = crate::fc::fieldset::prepare_legend(self.ctx, legend, &mut space, self.exclusions, available, border_block, mode)?;
            // The content starts past the legend and a set size includes both.
            let (dx, dy) = physical_shift(prepared.inset, mode);
            self.content_origin_x += dx;
            self.content_origin_y += dy;
            self.logical_padding.block_start += prepared.inset;
            self.fieldset_limit = max_h - prepared.inset;
            if let Some(height) = explicit {
                let left = Some((height - prepared.inset).max(0.0));
                self.definite_content_block = left;
                self.child_pct_block = left;
                self.multicol_block = self.multicol_block.and(left);
            }
            self.skip_child = Some(legend);
            Some(prepared)
        }

        fn push_oof(&mut self, child: BoxId, style: &BoxStyle) {
            let mut inline_offset = self.logical_padding.inline_start;
            if style.original_inline_level() {
                let bfc_block = self.bfc_block_offset + self.cursor + self.pending.sum();
                let (band_start, band_end) = self.exclusions.available_band(bfc_block, 1.0, self.own_band());
                let local_start = (band_start - self.bfc_inline_offset).clamp(0.0, self.content_inline);
                let local_end = (band_end - self.bfc_inline_offset).clamp(local_start, self.content_inline);
                let indent = if self.cursor == 0.0 { style.text_indent().resolve_or_zero(Some(self.content_inline)) } else { 0.0 };
                let free = (local_end - local_start - indent).max(0.0);
                let align = match style.text_align {
                    TextAlign::Center => free * 0.5,
                    TextAlign::End => free,
                    TextAlign::Left if self.dir == Direction::Rtl => free,
                    TextAlign::Right if self.dir == Direction::Ltr => free,
                    _ => 0.0,
                };
                inline_offset = self.logical_padding.inline_start + local_start + indent + align;
            } else {
                inline_offset += self.content_inline * crate::fc::replaced_oof::static_share(style);
            }
            // Logical until the size of this box is known.
            let static_pos = OofStaticPosition {
                x: self.border_start.inline + inline_offset,
                y: self.border_start.block + self.logical_padding.block_start + self.cursor
                    + if self.collapse_top_open { 0.0 } else { self.pending.sum() },
                ..OofStaticPosition::default()
            };
            self.ctx.oof_candidates.push(OofCandidate::new(child, static_pos, style.position == PositionKind::Fixed));
        }

        fn child_space(&self, child_style: &BoxStyle) -> ConstraintSpace {
            let mut space = self.space.clone();
            space.writing_mode = self.mode;
            space.cb_writing_mode = self.mode;
            space.direction = self.dir;
            space.stretch_collapses = self.stretch_collapses;
            space.quirk_pct_block = self.quirk_pct_block;
            space.set_grown_box(None);
            space.pct_block_from_cell = self.pct_block_from_cell;
            let holds_items = matches!(child_style.display, DisplayMode::Flex | DisplayMode::Grid | DisplayMode::Table);
            let replaced =
                space.replaced_block.filter(|_| self.pct_block_from_cell && !holds_items);
            space.set_replaced_block(replaced);
            space.orthogonal = false;
            space.ignore_preferred_inline = false;
            space.available.inline = self.content_inline;
            if self.mode.is_vertical() {
                // An auto block size has no width yet: a child on the other axis fits the screen.
                space.available.block = match self.definite_content_block {
                    Some(block) => block,
                    None if self.content_phys.width > 0.0 => self.content_phys.width,
                    None => screen_extent(self.ctx, false),
                };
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
            space.set_border_override(None);
            space.empties_scrollers = false;
            if self.space.empties_scrollers && self.pct_block_from_cell && child_style.writing_mode == self.mode && is_percent_scroller(child_style) {
                space.used_block = Some(least_content_height(child_style));
            }
            space.set_subgrid_cols(None);
            space.set_subgrid_rows(None);
            space.set_subgrid_gaps(None);
            space.set_fragmentainer_block_size(None);
            space.set_annotation_space(0.0);
            space.set_trim_start(false);
            space.set_trim_end(false);
            // Columns are cut from one long strip, and vertical text runs sideways, so the block
            // position says nothing about how far down it shows. Keep all of it if the box is near.
            let is_moved = self.span_inline.is_some() || self.mode.is_vertical();
            if is_moved && self.space.abs_block_y <= self.space.keep_inline_band.1 {
                space.keep_inline_band = (f32::NEG_INFINITY, f32::INFINITY);
            }
            space.set_span_inline(self.span_inline);
            space.abs_block_y = self.space.abs_block_y + self.logical_padding.block_start + self.cursor + self.pending.sum();
            if child_style.writing_mode != self.mode {
                reproject_space(&space, child_style.writing_mode, self.dir)
            } else {
                space
            }
        }

        /// The inline range of this block's content in its formatting context.
        fn own_band(&self) -> (f32, f32) {
            (self.bfc_inline_offset, self.bfc_inline_offset + self.content_inline)
        }

        /// Find where a box fits beside the floats, as its block position and local inline band.
        /// `margins` may overlap floats, so each only counts where it reaches past them.
        fn local_float_band(&self, start_block: f32, inline: f32, block: f32, margins: (f32, f32)) -> (f32, f32, f32) {
            let within = self.own_band();
            let max_end = self.exclusions.max_float_block_end();
            let needed = block.max(1.0);
            let mut at = self.bfc_block_offset + start_block;
            loop {
                let (y, gs, ge) = self.exclusions.find_band_for_box(at, inline, needed, within);
                let (local_start, local_end) = self.margin_band(gs, ge, margins);
                if local_end - local_start >= inline - FIT_SLACK || inline + margins.0 + margins.1 > self.content_inline || y >= max_end {
                    return (y, local_start, local_end);
                }
                let width = (ge - gs).max(0.0);
                let (next_y, _, _) = self.exclusions.find_band_for_box(y + FIT_SLACK, width + FIT_SLACK, needed, within);
                if next_y <= y + FIT_SLACK {
                    let (fallback, _, _) = self.exclusions.find_band_for_box(max_end, inline, needed, within);
                    let (fg_s, fg_e) = self.exclusions.available_band(fallback, block, within);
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
            let limited = self.ctx.has_keyword_limits(child, style).then(|| {
                let space = self.child_space(style);
                self.ctx.with_inline_limits(child, style, &space)
            });
            let style = limited.as_deref().unwrap_or(style);
            let edges = resolve_edges(style, self.content_inline, self.mode, self.dir);
            let margins = edges.logical.margin;
            let pb_inline = logical_inline_extent(&edges);
            let inline_style = if self.mode.is_vertical() { style.height } else { style.width };
            let min_style = if self.mode.is_vertical() { style.min_height() } else { style.min_width() };
            let max_style = if self.mode.is_vertical() { style.max_height() } else { style.max_width() };
            let min_w = bound_auto(min_style, Some(self.content_inline), pb_inline, style.box_sizing, 0.0, Some(self.content_inline)).unwrap_or(0.0).max(0.0);
            let max_w = bound_auto(max_style, Some(self.content_inline), pb_inline, style.box_sizing, f32::INFINITY, Some(self.content_inline)).unwrap_or(f32::INFINITY).max(min_w);
            let available = (self.content_inline - margins.inline_start.unwrap_or(0.0) - margins.inline_end.unwrap_or(0.0) - pb_inline).max(0.0);
            let explicit = inline_style.stretch_size(available, Some(self.content_inline))
                .or_else(|| bound_content(inline_style, Some(self.content_inline), pb_inline, style.box_sizing));
            if self.collapse_top_open {
                // The margins since the last float move the ones before this one, too.
                self.exclusions.move_open_floats(self.strut_before_child().sum());
            }
            let mut space = self.child_space(style);
            // No float starts above an earlier one. Taken to be at the start of the block instead,
            // thousands of them would all count as near the screen and keep their lines.
            let first_row = self.exclusions.max_float_block_start() - self.bfc_block_offset;
            space.abs_block_y += (first_row - self.cursor - self.pending.sum()).max(0.0);
            let orthogonal = style.writing_mode.is_vertical() != self.mode.is_vertical();
            let content_width = match explicit {
                Some(width) => width.max(min_w).min(max_w).max(0.0),
                None => {
                    if orthogonal {
                        let block = measure_orthogonal_block(self.ctx, child, style, &space);
                        (block - pb_inline).max(0.0).max(min_w).min(max_w)
                    } else {
                        let intrinsic = self.ctx.measure_for_width(child, &space, inline_style);
                        let available = (self.content_inline - margins.inline_start.unwrap_or(0.0) - margins.inline_end.unwrap_or(0.0) - pb_inline).max(0.0);
                        let max_content = intrinsic.max_content.max(intrinsic.min_content);
                        let shrink = max_content.min(available).max(intrinsic.min_content);
                        let size = if inline_style.is_auto_basis_calc() {
                            inline_style.calc_size_auto(shrink, pb_inline, style.box_sizing, Some(self.content_inline))
                        } else {
                            match inline_style {
                                LengthPctAuto::MinContent => intrinsic.min_content,
                                LengthPctAuto::MaxContent => max_content,
                                LengthPctAuto::CalcSize { .. } => inline_style.calc_size_basis(intrinsic.min_content, max_content, available, Some(self.content_inline)).unwrap_or(shrink),
                                _ => shrink,
                            }
                        };
                        size.max(min_w).min(max_w).max(0.0)
                    }
                }
            };
            let (fragment, intrinsic) = self.layout_float_box(child, kind, &space, content_width, pb_inline, orthogonal);
            let physical_margin = logical_to_physical_margins(margins, self.mode, self.dir);
            self.ctx.fragments.set_margin(fragment, physical_margin);
            if let Some(fragment) = self.ctx.fragments.get_mut(fragment) {
                fragment.set_float(true);
            }
            let Some(border_rect) = self.ctx.fragments.get(fragment).map(|f| f.border_rect) else { return };
            let child_inline = if self.mode.is_vertical() { border_rect.height } else { border_rect.width };
            let child_block = if self.mode.is_vertical() { border_rect.width } else { border_rect.height };
            let outer_inline = (child_inline + margins.inline_start.unwrap_or(0.0) + margins.inline_end.unwrap_or(0.0)).max(0.0);
            let outer_block = (child_block + margins.block_start.unwrap_or(0.0) + margins.block_end.unwrap_or(0.0)).max(0.0);
            // While the top edge is open the pending margins move this block, not the float in it.
            let open_strut = self.strut_before_child();
            let top_shift = if self.collapse_top_open { open_strut.sum() - self.open_strut.sum() } else { 0.0 };
            let flow_block = self.cursor + if self.collapse_top_open { top_shift } else { self.pending.sum() };
            let mut start_block = flow_block;
            let (clear_start, clear_end) = clear_flags(style.clear, self.dir);
            if clear_start || clear_end {
                start_block = self.exclusions.clearance_offset(clear_start, clear_end, self.bfc_block_offset + start_block) - self.bfc_block_offset;
            }
            if !self.exclusions.is_empty() {
                start_block = start_block.max(self.exclusions.max_float_block_start() - self.bfc_block_offset);
            }
            let (band_y_bfc, local_start, local_end) = self.local_float_band(start_block, outer_inline, outer_block, (0.0, 0.0));
            let band_y = band_y_bfc - self.bfc_block_offset - top_shift;
            let at_inline_end = (style.float == FloatSide::Right) == (self.dir == Direction::Ltr);
            let side = if at_inline_end { FloatBandSide::Right } else { FloatBandSide::Left };
            let inline_pos = match side { FloatBandSide::Left => local_start, FloatBandSide::Right => (local_end - outer_inline).max(local_start) };
            let rect = LogicalRect { origin: LogicalPoint { inline: self.bfc_inline_offset + inline_pos, block: band_y_bfc }, size: LogicalSize { inline: outer_inline, block: outer_block } };
            if self.collapse_top_open {
                self.exclusions.add_open_float(FloatExclusion { rect, side }, open_strut.sum());
            } else {
                self.exclusions.add_float(FloatExclusion { rect, side });
            }
            let (rel_x, rel_y) = relative_offset(style, self.content_inline, self.definite_content_block);
            let inline_origin = inline_pos + margins.inline_start.unwrap_or(0.0);
            let block_origin = band_y + margins.block_start.unwrap_or(0.0);
            let target = logical_place(self.content_phys, (self.content_origin_x, self.content_origin_y), self.mode, self.dir, inline_origin, block_origin, child_inline, child_block);
            let (x, y) = (target.x + rel_x, target.y + rel_y);
            place_fragment(self.ctx, fragment, x, y);
            self.ctx.fragments.append_child(self.container_frag, fragment);
            if style.position == PositionKind::Sticky {
                let cb_rect = container_padding_rect(self.ctx, self.container_frag);
                let scroll = self.ctx.scroll_container_fragment(child);
                crate::fc::replaced_oof::record_sticky_constraint_in(self.ctx, fragment, style, cb_rect, Some(self.container_frag), scroll);
            }
            let outer_m = [margins.inline_start.unwrap_or(0.0), margins.inline_end.unwrap_or(0.0)];
            let cmin = intrinsic.min_content.max(0.0) + pb_inline;
            let cmax = intrinsic.max_content.max(intrinsic.min_content).max(0.0) + pb_inline;
            self.intrinsic.add(style, outer_m, cmin, cmax, beside_floats(self.ctx, child, kind, style), self.dir);
            self.include_child(fragment, physical_margin, (rel_x, rel_y));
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
                space.pct_inline = Some(self.content_inline);
                space.fixed_inline = Some(border_width);
                space.used_inline = Some(content_width.max(0.0));
            }
            layout_box_intrinsic(self.ctx, child, &space, self.exclusions)
        }

        // A child of the opposite direction measures back from the context's end edge, or from its
        // own if that lies further out. Its lines and floats need this before its width is known.
        fn mirror_child_space(&mut self, child: BoxId, style: &BoxStyle, space: &mut ConstraintSpace, edges: &ResolvedEdges) {
            let plan = self.child_inline_plan(child, style, space, edges);
            let far_edge = self.bfc_inline_offset + plan.margin_inline_start + plan.content + logical_inline_extent(edges);
            let axis = if self.exclusions.is_mirrored() { self.bfc_container_inline } else { self.bfc_container_inline.max(far_edge) };
            space.bfc_inline_offset = axis - far_edge;
            space.bfc_container_inline = axis;
        }

        /// Whether anything but its own margins can move a child on the inline axis.
        fn moves_child(&self, child: BoxId, style: &BoxStyle, edges: &ResolvedEdges) -> bool {
            let margin = &edges.logical.margin;
            margin.inline_start.is_none() || margin.inline_end.is_none() || alignment_in_parent(self.ctx, child, style).is_some()
        }

        /// Where a child goes on the inline axis, before it is laid out.
        fn child_inline_plan(&mut self, child: BoxId, style: &BoxStyle, space: &ConstraintSpace, edges: &ResolvedEdges) -> InlinePlan {
            let limited = self.ctx.has_keyword_limits(child, style).then(|| self.ctx.with_inline_limits(child, style, space));
            let style = limited.as_deref().unwrap_or(style);
            let inline_style = if self.mode.is_vertical() { style.height } else { style.width };
            let keyword = inline_style.is_intrinsic_size();
            let (justify, justify_safe) = block_justify(self.ctx, child, style);
            let fit = !matches!(justify, AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch)
                && (inline_style.is_auto_sizing() || matches!(inline_style, LengthPctAuto::Stretch));
            let intrinsic = (keyword || fit).then(|| {
                if inline_style.is_auto_basis_calc() {
                    self.ctx.measure_for_width(child, space, inline_style)
                } else {
                    measure_box(self.ctx, child, space)
                }
            });
            let mut plan = resolve_inline(style, space, edges, None, intrinsic, self.mode, justify, justify_safe);
            if matches!(justify, AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch) {
                align_in_parent(self.ctx, child, space, edges, logical_inline_extent(edges), &mut plan);
            }
            plan
        }

        fn layout_in_flow(&mut self, child: BoxId, style: &BoxStyle, kind: BoxKind) {
            let plan = self.plan_in_flow(child, style, kind);
            let mark = self.ctx.mark();
            if plan.mirrored {
                self.exclusions.toggle_mirror(plan.space.bfc_container_inline);
            }
            let (mut fragment, mut intrinsic) = layout_box_intrinsic(self.ctx, child, &plan.space, self.exclusions);
            if self.collapse_top_open && kind == BoxKind::AnonymousBlock && self.settle_before_lines(style, fragment, &plan) {
                self.ctx.take_back(mark);
                (fragment, intrinsic) = layout_box_intrinsic(self.ctx, child, &plan.space, self.exclusions);
            }
            if plan.mirrored {
                self.exclusions.toggle_mirror(self.bfc_container_inline);
            }
            self.place_in_flow(child, style, kind, &plan, mark, fragment, intrinsic);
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
            let has_lines = self.ctx.fragments.get(fragment).is_some_and(|f| !is_self_collapsing(style, self.mode, &f.border_rect, &plan.edges));
            has_lines && self.exclusions.settle(plan.top_strut.sum())
        }

        /// Before a child that a forced break puts in a new column: the margins above stay in the
        /// last column, and only the ones of the child count at the top of the new one.
        fn start_forced_column(&mut self, child: BoxId) {
            let is_first = self.cursor == 0.0 && self.pending.sum() == 0.0;
            if self.span_inline.is_none() || self.collapse_top_open || is_first {
                return;
            }
            let after = std::mem::take(&mut self.column_ended);
            if after || crate::fc::multicol::starts_column(self.ctx.boxes, child) {
                self.pending = MarginStrut::default();
                self.column_start = self.bfc_block_offset + self.cursor;
            }
        }

        /// Resolve the constraints an in-flow child is laid out with. Kept out of the recursive
        /// frame, as is `place_in_flow`, so deep trees use less stack.
        #[inline(never)]
        fn plan_in_flow(&mut self, child: BoxId, style: &BoxStyle, kind: BoxKind) -> InFlowPlan {
            self.start_forced_column(child);
            let floats_before = self.exclusions.len();
            let edges = resolve_edges(style, self.content_inline, self.mode, self.dir);
            let margin_block_start = edges.logical.margin.block_start.unwrap_or(0.0);
            let margin_inline_start = edges.logical.margin.inline_start.unwrap_or(0.0);
            let margin_inline_end = edges.logical.margin.inline_end.unwrap_or(0.0);
            let mut provisional_pending = self.pending;
            let child_node = self.ctx.boxes.get(child).and_then(|node| node.node_id);
            append_start_margin(&mut provisional_pending, self.ctx.doc, child_node, margin_block_start);
            let (clear_start, clear_end) = clear_flags(style.clear, self.dir);
            let mut top_strut = self.open_strut;
            top_strut.combine(provisional_pending);
            // Clearing a float at this block's top edge keeps the child's margin from moving it.
            let clears_open = self.exclusions.clears_open_float(clear_start, clear_end);
            let top_margin = if clears_open { self.strut_before_child() } else { top_strut };
            let provisional_top = self.cursor + top_margin.sum() - self.open_strut.sum();
            let child_bfc = establishes_bfc_ctx(self.ctx, child, style, style.is_multicol());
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
            if self.fieldset_content == Some(child) {
                space.used_block = self.definite_content_block;
                if space.used_block.is_none() && self.fieldset_limit.is_finite() {
                    let block = self.probe_block_at(child, &space, self.content_inline, true);
                    space.used_block = Some(self.fieldset_limit.max(0.0)).filter(|&limit| block > limit);
                }
            }
            space.set_fragmentainer_offset(self.bfc_block_offset + provisional_border_top);
            if let Some(block) = self.multicol_block {
                space.set_fragmentainer_offset(space.fragmentainer_offset - self.column_start);
                space.set_fragmentainer_block_size(Some(block));
            }
            space.top_strut = if provisional_border_top > provisional_top { MarginStrut::default() } else { top_strut };
            let start = if !child_bfc && style.writing_mode == self.mode && self.moves_child(child, style, &edges) {
                self.child_inline_plan(child, style, &space, &edges).margin_inline_start
            } else {
                margin_inline_start
            };
            space.bfc_inline_offset = self.bfc_inline_offset + start;
            space.bfc_container_inline = self.bfc_container_inline;
            let inline_style = if self.mode.is_vertical() { style.height } else { style.width };
            if child_bfc && style.writing_mode == self.mode && !self.exclusions.is_empty() {
                let margins = margin_inline_start + margin_inline_end;
                let band_top = self.bfc_block_offset + provisional_border_top;
                let mut band = self.exclusions.available_band(band_top, 1.0, self.own_band());
                // A taller child only narrows its band, so equal bands need no height.
                if band != self.exclusions.available_band(band_top, f32::INFINITY, self.own_band()) {
                    let full = (self.content_inline - margins).max(0.0);
                    let block = self.probe_block_at(child, &space, full, inline_style.is_auto_sizing()).max(1.0);
                    band = self.exclusions.available_band(band_top, block, self.own_band());
                }
                let (band_start, band_end) = band;
                let (local_start, local_end) = self.margin_band(band_start, band_end, (margin_inline_start, margin_inline_end));
                // The child subtracts its own margins from the available size.
                let available = local_end - local_start + margin_inline_start + margin_inline_end;
                space.available.inline = available;
                space.fixed_inline = Some(available);
                // An auto size fills the band; any other size still resolves against this block.
                if inline_style.is_auto_sizing() {
                    space.pct_inline = Some(available);
                }
            }
            if style.spans_columns() {
                if let Some(span) = self.span_inline {
                    space.available.inline = span;
                    space.pct_inline = Some(span);
                    space.fixed_inline = Some(span);
                    space.bfc_container_inline = span;
                }
            }
            if self.ctx.boxes.has_ruby() {
                let annotation =
                    self.annotation_space_for(style, provisional_border_top, &edges, child_bfc);
                space.set_annotation_space(annotation);
            }
            let mirrored = style.direction != self.dir && style.writing_mode == self.mode && !avoid_floats;
            if mirrored {
                self.mirror_child_space(child, style, &mut space, &edges);
            }
            space.set_trim_start(self.start_receiver == Some(child));
            space.set_trim_end(self.end_receiver == Some(child));
            InFlowPlan { edges, space, top_strut, avoid_floats, child_bfc, floats_before, mirrored }
        }

        // Out of line: a constraint space on the frame of every nested block is too much stack.
        #[inline(never)]
        fn probe_block_at(&mut self, child: BoxId, space: &ConstraintSpace, inline: f32, auto_inline: bool) -> f32 {
            let mut trial = space.clone();
            trial.available.inline = inline;
            trial.fixed_inline = Some(inline);
            if auto_inline { trial.pct_inline = Some(inline); }
            self.ctx.probe(child, &trial).block_size(self.mode)
        }

        /// Lay out a box that is too tall for the band it got in the narrower one that is free
        /// further down, at the same block position. `None` when its minimum width does not fit.
        #[inline(never)]
        fn layout_beside_floats(&mut self, child: BoxId, style: &BoxStyle, plan: &InFlowPlan, mark: LayoutMark, top: f32, mut block: f32) -> Option<((f32, f32, f32), FragmentId, IntrinsicSizes)> {
            const TRIES: usize = 4;
            let limited = self.ctx.has_keyword_limits(child, style).then(|| self.ctx.with_inline_limits(child, style, &plan.space));
            let style = limited.as_deref().unwrap_or(style);
            let margins = plan.edges.logical.margin;
            let margins = (margins.inline_start.unwrap_or(0.0), margins.inline_end.unwrap_or(0.0));
            let pb_inline = logical_inline_extent(&plan.edges);
            let min_style = if self.mode.is_vertical() { style.min_height() } else { style.min_width() };
            let min = bound_content(min_style, Some(self.content_inline), pb_inline, style.box_sizing).unwrap_or(0.0).max(0.0) + pb_inline;
            let at = self.bfc_block_offset + top;
            let (start, end) = self.exclusions.band_edges(at, f32::INFINITY, self.own_band());
            if start > end { return None; }
            let narrowest = self.margin_band(start, end, margins);
            // Negative margins alone already make the box this wide, however little room is left.
            let min = min.max(-(margins.0 + margins.1));
            if narrowest.1 - narrowest.0 < min { return None; }
            let mut found = None;
            for left in (0..TRIES).rev() {
                let needed = if left == 0 { f32::INFINITY } else { block.max(1.0) };
                let (start, end) = self.exclusions.available_band(at, needed, self.own_band());
                let (start, end) = self.margin_band(start, end, margins);
                if matches!(found, Some(((_, s, e), _, _)) if (s, e) == (start, end)) { break; }
                self.ctx.take_back(mark);
                let (fragment, intrinsic) = self.layout_in_band(child, &plan.space, end - start + margins.0 + margins.1);
                found = Some(((at, start, end), fragment, intrinsic));
                let rect = self.ctx.fragments.get(fragment)?.border_rect;
                block = if self.mode.is_vertical() { rect.width } else { rect.height };
            }
            found
        }

        #[inline(never)]
        fn layout_in_band(&mut self, child: BoxId, space: &ConstraintSpace, inline: f32) -> (FragmentId, IntrinsicSizes) {
            let mut space = space.clone();
            space.available.inline = inline;
            space.fixed_inline = Some(inline);
            space.pct_inline = Some(inline);
            layout_box_intrinsic(self.ctx, child, &space, self.exclusions)
        }

        #[inline(never)]
        fn layout_with_annotation_space(&mut self, child: BoxId, space: &ConstraintSpace, annotation_space: f32) -> (FragmentId, IntrinsicSizes) {
            let mut space = space.clone();
            space.set_annotation_space(annotation_space);
            layout_box_intrinsic(self.ctx, child, &space, self.exclusions)
        }

        /// Empty space above a child's first line: its own padding, and the distance from its
        /// border box to the previous sibling's, plus that sibling's last line gap. A border on
        /// the child, or a formatting context of its own, leaves only the padding. A first child
        /// adds the space above this block, unless a border or padding here lies between.
        fn annotation_space_for(&self, style: &BoxStyle, border_top: f32, edges: &ResolvedEdges, child_bfc: bool) -> f32 {
            if style.writing_mode != self.mode { return 0.0; }
            let padding = edges.logical.padding.block_start;
            if child_bfc || edges.logical.border.block_start > 0.0 { return padding; }
            let before = match self.prev_border_bottom {
                // Every block in a column keeps its annotations inside its own lines.
                Some(_) if self.multicol_block.is_some() || self.span_inline.is_some() => 0.0,
                Some(bottom) => border_top - bottom + self.prev_gap,
                None if self.multicol_block.is_some() || self.span_inline.is_some() => 0.0,
                None => {
                    let edge = self.border_start.block + self.logical_padding.block_start;
                    let above = if edge > 0.0 { 0.0 } else { self.space.annotation_space };
                    border_top + self.moved_by_child + above
                }
            };
            (before + padding).max(0.0)
        }

        #[inline(never)]
        #[allow(clippy::too_many_arguments)]
        fn place_in_flow(&mut self, child: BoxId, style: &BoxStyle, kind: BoxKind, plan: &InFlowPlan, mark: LayoutMark, mut fragment: FragmentId, mut intrinsic: IntrinsicSizes) {
            let child_is_solid = self.ctx.last_block_is_solid;
            let child_node = self.ctx.boxes.get(child).and_then(|node| node.node_id);
            let InFlowPlan { edges, space, avoid_floats, child_bfc, floats_before, .. } = plan;
            let (avoid_floats, child_bfc) = (*avoid_floats, *child_bfc);
            let base_pending = self.pending;
            let (clear_start, clear_end) = clear_flags(style.clear, self.dir);
            let Some(fragment_ref) = self.ctx.fragments.get(fragment) else { return };
            let mut margin = fragment_ref.margin(self.ctx.fragments);
            let mut border_rect = fragment_ref.border_rect;
            let orthogonal = style.writing_mode != self.mode;
            let mut margin_logical = if orthogonal {
                edges.logical.margin
            } else {
                logical_margins_from_physical([Some(margin.top), Some(margin.right), Some(margin.bottom), Some(margin.left)], self.mode, self.dir)
            };
            let mut child_inline = if self.mode.is_vertical() { border_rect.height } else { border_rect.width };
            let mut child_block = if self.mode.is_vertical() { border_rect.width } else { border_rect.height };
            let (is_idx, ie_idx, _, _) = margin_side_indices(self.mode, self.dir);
            let has_auto_inline_margin = matches!(style.margin[is_idx], LengthPctAuto::Auto) || matches!(style.margin[ie_idx], LengthPctAuto::Auto);
            let inline_style = if self.mode.is_vertical() { style.height } else { style.width };
            let container_inline = if style.spans_columns() {
                self.span_inline.unwrap_or(self.content_inline)
            } else {
                self.content_inline
            };
            let width_definite = space.used_inline.is_some() || inline_style.resolve(Some(container_inline)).filter(|v| v.is_finite()).is_some();
            if has_auto_inline_margin && (kind == BoxKind::Replaced || width_definite) {
                let start = edges.logical.margin.inline_start;
                let end = edges.logical.margin.inline_end;
                let (ms, me) = match (start, end) {
                    (Some(s), Some(e)) => (s, e),
                    _ => {
                        let free = container_inline - child_inline - start.unwrap_or(0.0) - end.unwrap_or(0.0);
                        solve_logical_margins(start, end, free)
                    }
                };
                margin_logical.inline_start = Some(ms);
                margin_logical.inline_end = Some(me);
                margin = logical_to_physical_margins(margin_logical, self.mode, self.dir);
                self.ctx.fragments.set_margin(fragment, margin);
            }
            if let (Some((align, safe)), false) = (alignment_in_parent(self.ctx, child, style), has_auto_inline_margin) {
                // Its own layout may have moved the box, so start from the specified margins.
                let (start, end) = (edges.logical.margin.inline_start.unwrap_or(0.0), edges.logical.margin.inline_end.unwrap_or(0.0));
                let free = container_inline - child_inline - start - end;
                let offset = justify_offset(align, free, safe, self.mode, self.dir);
                if margin_logical.inline_start != Some(start + offset) {
                    margin_logical.inline_start = Some(start + offset);
                    margin_logical.inline_end = Some(end + free - offset);
                    margin = logical_to_physical_margins(margin_logical, self.mode, self.dir);
                    self.ctx.fragments.set_margin(fragment, margin);
                }
            }
            let mut combined_pending = base_pending;
            let mut placing = base_pending;
            let child_strut = self.ctx.fragments.collapsed_margin(fragment);
            let used_strut = !child_strut.is_empty();
            if used_strut {
                combined_pending.combine(child_strut);
                placing.combine(self.ctx.fragments.collapsed_margin_before_end(fragment));
            } else {
                append_start_margin(&mut combined_pending, self.ctx.doc, child_node, margin_logical.block_start.unwrap_or(0.0));
                placing = combined_pending;
            }
            let clears_open = self.exclusions.clears_open_float_before(clear_start, clear_end, *floats_before);
            let pre_clear_top = if clears_open {
                self.strut_before_child().sum() - self.open_strut.sum()
            } else {
                self.cursor + placing.sum()
            };
            let mut border_top = pre_clear_top;
            if clear_start || clear_end {
                border_top = self.exclusions.clearance_offset_before(clear_start, clear_end, self.bfc_block_offset + border_top, *floats_before) - self.bfc_block_offset;
            }
            let has_clearance = clears_open || border_top > pre_clear_top;
            let self_collapsing = matches!(kind, BoxKind::Block | BoxKind::AnonymousBlock) && !child_bfc && !child_is_solid && is_self_collapsing(style, self.mode, &border_rect, edges);
            if !self_collapsing { self.has_solid_child = true; }
            self.cleared_end = self_collapsing && (has_clearance || self.cleared_end);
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
                if child_bfc && inline_style.is_auto_sizing() && band.0 > self.bfc_block_offset + search_top + FIT_SLACK {
                    let beside = if collapses || orthogonal || kind == BoxKind::Table {
                        None
                    } else {
                        self.layout_beside_floats(child, style, plan, mark, search_top, child_block)
                    };
                    let band_available = band.2 - band.1 + inline_margins.0 + inline_margins.1;
                    let relaid = if let Some((beside_band, fragment, intrinsic)) = beside {
                        band = beside_band;
                        Some((fragment, intrinsic))
                    } else if (band_available - child_inline).abs() > FIT_SLACK {
                        self.ctx.take_back(mark);
                        Some(self.layout_in_band(child, &plan.space, band_available))
                    } else {
                        None
                    };
                    if let Some(relaid) = relaid {
                        (fragment, intrinsic) = relaid;
                        if let Some(f) = self.ctx.fragments.get(fragment) {
                            margin = f.margin(self.ctx.fragments);
                            border_rect = f.border_rect;
                        }
                        child_inline = if self.mode.is_vertical() { border_rect.height } else { border_rect.width };
                        child_block = if self.mode.is_vertical() { border_rect.width } else { border_rect.height };
                        margin_logical = if orthogonal {
                            edges.logical.margin
                        } else {
                            logical_margins_from_physical([Some(margin.top), Some(margin.right), Some(margin.bottom), Some(margin.left)], self.mode, self.dir)
                        };
                    }
                }
                let (band_y_bfc, local_start, local_end) = band;
                placed_border_top = band_y_bfc - self.bfc_block_offset;
                let used_start = margin_logical.inline_start.unwrap_or(0.0);
                if let Some(specified) = start {
                    // The band was found for the specified margins, not for an aligned one.
                    inline_shift = local_start - specified;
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
                    if !used_strut {
                        append_end_margin(&mut self.pending, self.ctx.doc, child_node, margin_logical.block_end.unwrap_or(0.0));
                    }
                    placed_border_top = 0.0;
                    advance_cursor = false;
                } else {
                    self.collapsed_top.combine(combined_pending);
                    self.pending = MarginStrut::default();
                    self.collapse_top_open = false;
                    // The child's margins moved this block, so later floats use its final offset.
                    self.exclusions.settle(closed_strut.sum());
                    self.bfc_block_offset += top_shift;
                    self.moved_by_child = top_shift;
                    self.open_strut = MarginStrut::default();
                    if !avoid_floats {
                        placed_border_top = 0.0;
                    } else {
                        placed_border_top -= top_shift;
                    }
                }
            }
            placed_border_top += self.marker_push(fragment, child_block, self_collapsing);
            if self.ctx.boxes.has_ruby() && self.exclusions.len() == *floats_before && self.ctx.has_only_inline_children(child) {
                let wanted = self.annotation_space_for(style, placed_border_top, edges, child_bfc);
                if (wanted - space.annotation_space).abs() > 1e-3 {
                    self.ctx.take_back(mark);
                    (fragment, intrinsic) = self.layout_with_annotation_space(child, space, wanted);
                    self.ctx.fragments.set_margin(fragment, margin);
                    if let Some(f) = self.ctx.fragments.get(fragment) {
                        child_inline = if self.mode.is_vertical() { f.border_rect.height } else { f.border_rect.width };
                        child_block = if self.mode.is_vertical() { f.border_rect.width } else { f.border_rect.height };
                    }
                }
            }
            let (rel_x, rel_y) = relative_offset(style, self.content_inline, self.definite_content_block);
            let inline_origin = inline_shift + margin_logical.inline_start.unwrap_or(0.0);
            let target = logical_place(self.content_phys, (self.content_origin_x, self.content_origin_y), self.mode, self.dir, inline_origin, placed_border_top, child_inline, child_block);
            let (x, y) = (target.x + rel_x, target.y + rel_y);
            place_fragment(self.ctx, fragment, x, y);
            if !self.ctx.is_linked(fragment) { self.ctx.fragments.append_child(self.container_frag, fragment); }
            if self.ctx.boxes.has_ruby() && !self_collapsing {
                self.prev_border_bottom = Some(placed_border_top + child_block.max(0.0));
                self.prev_gap = self.ctx.fragments.inline_bottom_gap(fragment).unwrap_or(0.0);
            }
            if advance_cursor {
                if self_collapsing && has_clearance {
                    // Clearance keeps the box's own margins apart from the ones before it.
                    self.pending = child_strut;
                    let start = if used_strut {
                        self.ctx.fragments.collapsed_margin_before_end(fragment).sum()
                    } else {
                        let start = margin_logical.block_start.unwrap_or(0.0);
                        self.pending.append(start);
                        append_end_margin(&mut self.pending, self.ctx.doc, child_node, margin_logical.block_end.unwrap_or(0.0));
                        start
                    };
                    self.cursor = placed_border_top - start;
                } else if self_collapsing {
                    // The box has its place, so later margins do not move the floats in it.
                    self.exclusions.settle(placing.sum());
                    self.pending = combined_pending;
                    if !used_strut {
                        append_end_margin(&mut self.pending, self.ctx.doc, child_node, margin_logical.block_end.unwrap_or(0.0));
                    }
                } else {
                    self.cursor = placed_border_top + child_block.max(0.0);
                    self.pending = MarginStrut::default();
                    self.pending.append(margin_logical.block_end.unwrap_or(0.0));
                }
            }
            self.column_ended |= style.break_after().is_forced_in_columns();
            if style.position == PositionKind::Sticky && !self.ctx.is_kept(fragment) {
                let cb_rect = container_padding_rect(self.ctx, self.container_frag);
                let scroll = self.ctx.scroll_container_fragment(child);
                crate::fc::replaced_oof::record_sticky_constraint_in(self.ctx, fragment, style, cb_rect, Some(self.container_frag), scroll);
            }
            self.update_baselines(fragment, placed_border_top);
            // Solving an over-constrained width can turn a zero end margin
            // negative. That adjustment only positions the box, not its overflow.
            let scroll_margin = logical_to_physical_margins(edges.logical.margin, self.mode, self.dir);
            self.include_child(fragment, scroll_margin, (rel_x, rel_y));
            let outer_pb = logical_inline_extent(edges);
            let outer_m = [margin_logical.inline_start.unwrap_or(0.0), margin_logical.inline_end.unwrap_or(0.0)];
            let cmin = intrinsic.min_content.max(0.0) + outer_pb;
            let cmax = intrinsic.max_content.max(intrinsic.min_content).max(0.0) + outer_pb;
            self.intrinsic.add(style, outer_m, cmin, cmax, beside_floats(self.ctx, child, kind, style), self.dir);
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
            let mut size = self.ctx.marker_line_size(marker);
            if self.trim_start || self.trim_end {
                let boxes = self.ctx.boxes;
                let style = boxes.get(marker).and_then(|node| node.parent)
                    .and_then(|parent| boxes.style(parent));
                if let Some(style) = style {
                    let (start, end) = crate::fc::text_box::marker_line_trims(
                        self.ctx, marker, style, self.trim_start, self.trim_end,
                    );
                    size -= start + end;
                }
            }
            self.cursor = self.cursor.max(size - margin);
        }

        fn update_baselines(&mut self, fragment_id: FragmentId, block_offset: f32) {
            let child = self.ctx.fragments.get(fragment_id).map(|f| f.box_id);
            if child.is_some_and(|id| hides_baselines(self.ctx, id)) {
                return;
            }
            let source = baseline_source(self.ctx, fragment_id);
            let base = if self.mode.is_vertical() {
                let probed = self.ctx.measure_fragment(fragment_id);
                let offset = self.border_start.block + self.logical_padding.block_start + block_offset;
                let at = |last| probed.block_baseline(self.mode, last).map(|value| offset + value);
                at(false).map(|first| (first, at(true)))
            } else {
                self.ctx.fragments.get(fragment_id).and_then(|f| {
                    let (first, last, y) = (f.first_baseline(), f.last_baseline(), f.border_rect.y);
                    let first = first.or(last)?;
                    let kind = self.ctx.boxes.get(f.box_id).map(|node| node.kind);
                    // A line around the block meets the first line of a flex or grid container.
                    let last = match kind {
                        Some(BoxKind::Flex | BoxKind::Grid) => first,
                        _ => last.unwrap_or(first),
                    };
                    Some((y + first, Some(y + last)))
                })
            };
            if let Some((first, last)) = base {
                self.first_baseline = self.first_baseline.or(Some(first));
                self.last_baseline = last;
            }
            match source {
                BaselineSource::Own if base.is_some() => self.baseline_in_children = false,
                BaselineSource::Own => {}
                BaselineSource::Children => self.baseline_in_children = true,
            }
        }

        fn include_child(&mut self, fragment_id: FragmentId, margin: PhysicalEdges, rel: (f32, f32)) {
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
            let shift = (if self.reverse_x { -rel.0 } else { rel.0 }, if self.reverse_y { -rel.1 } else { rel.1 });
            let size = self.scroll_end.child_size(fragment, self.ctx.fragments, margin_x, margin_y, shift);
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

    /// A child on the other axis adds its border-box block size along the container's inline axis.
    #[inline(never)]
    fn orthogonal_inline_contribution(ctx: &mut LayoutCtx<'_>, child: BoxId, child_style: &BoxStyle, child_space: &ConstraintSpace) -> f32 {
        let space = reproject_space(child_space, child_style.writing_mode, child_style.direction);
        measure_orthogonal_block(ctx, child, child_style, &space)
    }

    pub(crate) fn measure_orthogonal_block(ctx: &mut LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle, space: &ConstraintSpace) -> f32 {
        let intrinsic = ctx.measure_intrinsic(box_id, space);
        let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
        let edges = resolve_edges(style, basis, style.writing_mode, style.direction);
        let margin = edges.logical.margin;
        let outer = logical_inline_extent(&edges) + margin.inline_start.unwrap_or(0.0) + margin.inline_end.unwrap_or(0.0);
        let inline = orthogonal_fit(ctx, intrinsic, style.writing_mode.is_vertical(), space.pct_inline, outer);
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
        cs.set_subgrid_cols(None);
        cs.set_subgrid_rows(None);
        cs.set_subgrid_gaps(None);
        ctx.probe(box_id, &cs).block_size(style.writing_mode)
    }

    fn container_padding_rect(ctx: &LayoutCtx<'_>, frag: FragmentId) -> PhysicalRect {
        ctx.fragments.get(frag).map(|f| {
            let b = f.border(ctx.fragments);
            let p = f.padding_rect(ctx.fragments);
            PhysicalRect { x: b.left, y: b.top, width: p.width, height: p.height }
        }).unwrap_or_default()
    }

    fn is_self_collapsing(style: &BoxStyle, parent_mode: WritingMode, border_rect: &PhysicalRect, edges: &ResolvedEdges) -> bool {
        let block_size = if parent_mode.is_vertical() { border_rect.width } else { border_rect.height };
        block_size <= 0.0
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
        let fragment = ctx.layout_among_floats(box_id, space, exclusions);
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

    /// Height of the content box that `min-height` asks for, without percentages.
    fn least_content_height(style: &BoxStyle) -> f32 {
        let least = style.min_height().resolve(None).unwrap_or(0.0);
        let edges = match style.box_sizing {
            BoxSizing::ContentBox => 0.0,
            BoxSizing::BorderBox => {
                let padding = style.padding().map(|value| value.resolve_or_zero(Some(0.0)).max(0.0));
                padding[0] + padding[2] + style.border[0].max(0.0) + style.border[2].max(0.0)
            }
        };
        (least - edges).max(0.0)
    }

    /// Whether a box scrolls and its height is a percentage of the block around it.
    fn is_percent_scroller(style: &BoxStyle) -> bool {
        let scrolls = |mode| matches!(mode, OverflowMode::Scroll | OverflowMode::Auto);
        !style.writing_mode.is_vertical()
            && style.height.has_percentage()
            && (scrolls(style.overflow_x) || scrolls(style.overflow_y))
    }

    fn overflow_establishes_bfc(mode: OverflowMode) -> bool {
        matches!(mode, OverflowMode::Hidden | OverflowMode::Scroll | OverflowMode::Auto)
    }

    pub(crate) fn establishes_bfc(style: &BoxStyle, multicol: bool) -> bool {
        if overflow_establishes_bfc(style.overflow_x) || overflow_establishes_bfc(style.overflow_y) { return true; }
        if multicol { return true; }
        if style.float != FloatSide::None { return true; }
        if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) { return true; }
        if style.has_contain_cb() || style.is_size_container() { return true; }
        if style.align_content() != AlignValue::Normal && style.align_content() != AlignValue::LastBaseline { return true; }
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

    fn establishes_bfc_ctx(ctx: &LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle, multicol: bool) -> bool {
        if body_overflow_propagates(ctx, box_id) {
            let mut effective = style.clone();
            effective.overflow_x = OverflowMode::Visible;
            effective.overflow_y = OverflowMode::Visible;
            return establishes_bfc(&effective, multicol);
        }
        establishes_bfc(style, multicol) || crate::fc::fieldset::is_fieldset(ctx, box_id)
    }

    fn clips_overflow_ctx(ctx: &LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle) -> bool {
        if body_overflow_propagates(ctx, box_id) {
            style.clips_paint_contain() || style.has_contain_cb()
        } else {
            clips_overflow(style)
        }
    }

    // The overflow of the root and of the body can belong to the viewport. That scrolls over all of
    // it, so nothing is cut at their boxes.
    fn is_scroll_container(ctx: &LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle) -> bool {
        let scrolls = overflow_establishes_bfc(style.overflow_x) && overflow_establishes_bfc(style.overflow_y);
        let node = ctx.boxes.get(box_id).and_then(|node| node.node_id);
        scrolls && !is_root_element_box(ctx, box_id, node) && !body_overflow_propagates(ctx, box_id)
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

    pub(crate) fn is_oof(style: &BoxStyle) -> bool { matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) }
    fn clips_overflow(style: &BoxStyle) -> bool { style.overflow_x != OverflowMode::Visible || style.overflow_y != OverflowMode::Visible || style.clips_paint_contain() || style.has_contain_cb() }
    pub(crate) fn inline_basis(space: &ConstraintSpace) -> f32 { space.pct_inline.unwrap_or(space.available.inline).max(0.0) }
    fn height_basis(space: &ConstraintSpace) -> Option<f32> { if space.quirks_mode { space.pct_block.or(space.fixed_block) } else { space.pct_block } }

    /// The fragment of a block whose geometry is already final, from its edges, margins and flags.
    pub(crate) fn finished_block_init(
        box_id: BoxId,
        node_id: Option<wave_dom::NodeId>,
        border_rect: PhysicalRect,
        padding: [f32; 4],
        border: [f32; 4],
        margin: PhysicalEdges,
        style: &BoxStyle,
        stacking: bool,
        clips_overflow: bool,
    ) -> FragmentInit {
        FragmentInit::new(box_id, node_id, border_rect)
            .padding(edges_to_physical(padding))
            .border(edges_to_physical(border))
            .margin(margin)
            .z_index(style.z_index())
            .stacking_context(stacking)
            .positioned(style.position != PositionKind::Static)
            .float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !is_oof(style))
            .clips_overflow(clips_overflow)
    }

    pub(crate) fn resolve_edges(style: &BoxStyle, basis: f32, mode: WritingMode, dir: Direction) -> ResolvedEdges {
        let padding = style.padding().map(|value| value.resolve_or_zero(Some(basis)).max(0.0));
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

    pub(crate) fn logical_inline_extent(edges: &ResolvedEdges) -> f32 {
        edges.logical.padding.inline_start + edges.logical.padding.inline_end + edges.logical.border.inline_start + edges.logical.border.inline_end
    }
    pub(crate) fn logical_block_extent(edges: &ResolvedEdges) -> f32 {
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

    fn to_content_size(value: f32, extra: f32, sizing: BoxSizing) -> f32 {
        match sizing { BoxSizing::BorderBox => (value.max(0.0) - extra).max(0.0), BoxSizing::ContentBox => value.max(0.0) }
    }

    pub(crate) fn bound_content(value: LengthPctAuto, basis: Option<f32>, extra: f32, sizing: BoxSizing) -> Option<f32> {
        value.resolve(basis).map(|resolved| to_content_size(resolved, extra, sizing))
    }

    fn bound_auto(value: LengthPctAuto, basis: Option<f32>, extra: f32, sizing: BoxSizing, auto_content: f32, pct_basis: Option<f32>) -> Option<f32> {
        bound_content(value, basis, extra, sizing).or_else(|| {
            value.is_auto_basis_calc().then(|| value.calc_size_auto(auto_content, extra, sizing, pct_basis))
        })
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

    /// The effective `justify-self` of a block-level box, inherited from its parent's
    /// `justify-items` when it is `auto`. Anonymous boxes keep the default.
    fn block_justify(ctx: &LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle) -> (AlignValue, bool) {
        if ctx.boxes.get(box_id).and_then(|node| node.node_id).is_none() {
            return (AlignValue::Stretch, false);
        }
        let (items, items_safe) = ctx
            .boxes
            .get(box_id)
            .and_then(|node| node.parent)
            .and_then(|parent| ctx.boxes.get(parent))
            .map(|parent| {
                let s = ctx.boxes.style_by_id(parent.style_id);
                (s.justify_items(), s.justify_items_safe())
            })
            .unwrap_or((AlignValue::Normal, false));
        match style.justify_self() {
            AlignValue::Auto => (items, items_safe),
            value => (value, style.justify_self_safe()),
        }
    }

    /// What moves a block-level box inside its container, and whether that keeps it from
    /// overflowing the start edge.
    fn alignment_in_parent(ctx: &LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle) -> Option<(AlignValue, bool)> {
        let (justify, safe) = block_justify(ctx, box_id, style);
        if matches!(justify, AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch) {
            return block_align(ctx, box_id).map(|align| (align, true));
        }
        Some((justify, safe))
    }

    /// Whether a box without a width is as wide as its content: a button, whatever its `display`
    /// is, and a block-level box that `justify-self` moves.
    pub(crate) fn fits_content(ctx: &LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace) -> bool {
        let Some(node) = ctx.boxes.get(box_id).filter(|_| space.used_inline.is_none()) else { return false };
        let is_button = node
            .node_id
            .and_then(|node| ctx.doc?.element(node))
            .is_some_and(|el| el.ns.is_html() && &*el.local_name == "button");
        let in_block = || node.parent.and_then(|parent| ctx.boxes.get(parent)).is_some_and(|parent| parent.kind == BoxKind::Block);
        let style = ctx.boxes.style_by_id(node.style_id);
        is_button
            || (matches!(style.position, PositionKind::Static | PositionKind::Relative)
                && style.float == FloatSide::None
                && in_block()
                && !matches!(block_justify(ctx, box_id, style).0, AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch))
    }

    /// How `<center>` and the `align` attributes align a block-level box in its container.
    fn block_align(ctx: &LayoutCtx<'_>, box_id: BoxId) -> Option<AlignValue> {
        let parent = ctx.boxes.get(box_id).filter(|node| node.node_id.is_some())?.parent?;
        ctx.boxes.style(parent)?.rare.as_ref()?.block_align
    }

    /// Apply that alignment, unless `auto` margins already take the free space.
    #[inline(never)]
    fn align_in_parent(ctx: &LayoutCtx<'_>, box_id: BoxId, space: &ConstraintSpace, edges: &ResolvedEdges, pb_inline: f32, plan: &mut InlinePlan) {
        let margin = &edges.logical.margin;
        let (Some(align), Some(start), Some(end)) = (block_align(ctx, box_id), margin.inline_start, margin.inline_end) else { return };
        let free = inline_basis(space) - plan.content - pb_inline - start - end;
        let offset = justify_offset(align, free, true, space.writing_mode, space.direction);
        plan.margin_inline_start += offset;
        plan.margin_inline_end -= offset;
    }

    fn justify_offset(justify: AlignValue, free: f32, safe: bool, mode: WritingMode, dir: Direction) -> f32 {
        if safe && free < 0.0 {
            return 0.0;
        }
        let start_right = match (mode, dir) {
            (WritingMode::HorizontalTb, Direction::Ltr) => false,
            (WritingMode::HorizontalTb, Direction::Rtl) => true,
            (WritingMode::SidewaysLr, Direction::Ltr) => true,
            (WritingMode::SidewaysLr, Direction::Rtl) => false,
            (_, Direction::Ltr) => false,
            (_, Direction::Rtl) => true,
        };
        let horizontal = !mode.is_vertical();
        let to_end = match justify {
            AlignValue::Center => return free * 0.5,
            AlignValue::End | AlignValue::FlexEnd | AlignValue::SelfEnd => true,
            AlignValue::Left if horizontal => start_right,
            AlignValue::Right if horizontal => !start_right,
            AlignValue::Right => true,
            _ => false,
        };
        if to_end { free } else { 0.0 }
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn align_inline_margins(
        basis: f32,
        content: f32,
        pb_inline: f32,
        start: Option<f32>,
        end: Option<f32>,
        justify: AlignValue,
        justify_safe: bool,
        mode: WritingMode,
        dir: Direction,
    ) -> (f32, f32) {
        let free = basis - (content + pb_inline) - start.unwrap_or(0.0) - end.unwrap_or(0.0);
        let (mut ms, mut me) = solve_logical_margins(start, end, free);
        if !matches!(justify, AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch)
            && start.is_some()
            && end.is_some()
        {
            let offset = justify_offset(justify, free, justify_safe, mode, dir);
            ms += offset;
            me -= offset;
        }
        (ms, me)
    }

    fn resolve_inline(style: &BoxStyle, space: &ConstraintSpace, edges: &ResolvedEdges, forced: Option<f32>, intrinsic: Option<IntrinsicSizes>, mode: WritingMode, justify: AlignValue, justify_safe: bool) -> InlinePlan {
        let basis = inline_basis(space);
        let pb_inline = logical_inline_extent(edges);
        let inline_style = if mode.is_vertical() { style.height } else { style.width };
        let min_inline = if mode.is_vertical() { style.min_height() } else { style.min_width() };
        let max_inline = if mode.is_vertical() { style.max_height() } else { style.max_width() };
        let min = bound_auto(min_inline, Some(basis), pb_inline, style.box_sizing, 0.0, Some(basis)).unwrap_or(0.0).max(0.0);
        let max = bound_auto(max_inline, Some(basis), pb_inline, style.box_sizing, f32::INFINITY, Some(basis)).unwrap_or(f32::INFINITY).max(min);
        let (start, end) = (edges.logical.margin.inline_start, edges.logical.margin.inline_end);
        if let Some(content) = forced {
            return InlinePlan { content: content.max(min).min(max).max(0.0), margin_inline_start: start.unwrap_or(0.0), margin_inline_end: end.unwrap_or(0.0) };
        }
        let orthogonal_auto = inline_style.is_auto_sizing() && space.orthogonal;
        let intrinsic_keyword = inline_style.is_intrinsic_size() || orthogonal_auto;
        let Some(explicit) = bound_content(inline_style, Some(basis), pb_inline, style.box_sizing) else {
            let block_fit = !matches!(justify, AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch);
            let available = (basis - start.unwrap_or(0.0) - end.unwrap_or(0.0) - pb_inline).max(0.0);
            let stretch = basis.is_finite().then(|| inline_style.stretch_size(available, Some(basis))).flatten();
            let content = if let Some(size) = stretch {
                size
            } else if inline_style.is_auto_basis_calc() {
                let auto = intrinsic.map_or(available, |sizes| sizes.max_content.min(available).max(sizes.min_content));
                inline_style.calc_size_auto(auto, pb_inline, style.box_sizing, Some(basis))
            } else {
                match (inline_style, intrinsic) {
                    (LengthPctAuto::MinContent, Some(sizes)) => sizes.min_content,
                    (LengthPctAuto::MaxContent, Some(sizes)) => sizes.max_content,
                    (LengthPctAuto::FitContent, Some(sizes)) => sizes.max_content.min(available).max(sizes.min_content),
                    (LengthPctAuto::CalcSize { .. }, Some(sizes)) => inline_style.calc_size_basis(sizes.min_content, sizes.max_content, available, Some(basis)).unwrap_or(available),
                    (LengthPctAuto::Auto | LengthPctAuto::Stretch, Some(sizes)) => sizes.max_content.min(available).max(sizes.min_content),
                    _ => available,
                }
            };
            let content = content.max(min).min(max).max(0.0);
            // A limit that narrows an `auto` size leaves room for `auto` margins.
            if intrinsic_keyword || block_fit || start.is_none() || end.is_none() {
                let (margin_inline_start, margin_inline_end) = align_inline_margins(
                    basis, content, pb_inline, start, end, justify, justify_safe, mode, space.direction,
                );
                return InlinePlan { content, margin_inline_start, margin_inline_end };
            }
            return InlinePlan { content, margin_inline_start: start.unwrap_or(0.0), margin_inline_end: end.unwrap_or(0.0) };
        };
        let content = explicit.max(min).min(max).max(0.0);
        let (margin_inline_start, margin_inline_end) = align_inline_margins(
            basis, content, pb_inline, start, end, justify, justify_safe, mode, space.direction,
        );
        InlinePlan { content, margin_inline_start, margin_inline_end }
    }

    /// Whether the ratio relates the border box sides. `box-sizing` only decides that for a ratio
    /// from `aspect-ratio`; the natural ratio of an image always relates the content box sides.
    pub(crate) fn ratio_border_box(style: &BoxStyle) -> bool {
        style.box_sizing == BoxSizing::BorderBox
            && style.aspect_ratio().is_some()
            && !style.aspect_ratio_auto()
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

    pub(crate) fn finalize_intrinsic(style: &BoxStyle, basis: Option<f32>, pb_inline: f32, mut accum: IntrinsicAccum, mode: WritingMode, ignore_inline_style: bool) -> IntrinsicSizes {
        let inline_style = if mode.is_vertical() { style.height } else { style.width };
        let min_inline = if mode.is_vertical() { style.min_height() } else { style.min_width() };
        let max_inline = if mode.is_vertical() { style.max_height() } else { style.max_width() };
        let inline_auto = matches!(inline_style, LengthPctAuto::Auto | LengthPctAuto::Stretch | LengthPctAuto::MinContent | LengthPctAuto::MaxContent | LengthPctAuto::FitContent | LengthPctAuto::CalcSize { .. });
        if !ignore_inline_style && inline_auto && style.is_multicol() {
            if style.column_count() > 0 {
                let count = style.column_count() as f32;
                if count > 1.0 {
                    let gap = if style.column_gap_normal() {
                        style.font_size.max(0.0)
                    } else {
                        style.column_gap().resolve_or_zero(None).max(0.0)
                    };
                    let scale = |value: f32| value * count + gap * (count - 1.0);
                    accum.min = scale(accum.min);
                    accum.max = scale(accum.max);
                }
            } else if let Some(width) = style.column_width() {
                let width = width.max(0.0);
                accum.min = accum.min.max(width);
                accum.max = accum.max.max(width);
            }
        }
        accum.min = accum.min.max(accum.spanning[0]);
        accum.max = accum.max.max(accum.spanning[1]);
        let available = basis.unwrap_or(accum.max.max(accum.min));
        let calc_size = |value: LengthPctAuto, auto_content: f32| {
            if value.is_auto_basis_calc() {
                Some(value.calc_size_auto(auto_content, pb_inline, style.box_sizing, basis))
            } else {
                value.calc_size_basis(accum.min, accum.max.max(accum.min), available, basis)
                    .map(|resolved| to_content_size(resolved, pb_inline, style.box_sizing))
            }
        };
        let calc_bounds = if ignore_inline_style {
            None
        } else if inline_style.is_auto_basis_calc() {
            let max_content = accum.max.max(accum.min);
            Some((
                inline_style.calc_size_auto(accum.min, pb_inline, style.box_sizing, basis),
                inline_style.calc_size_auto(max_content, pb_inline, style.box_sizing, basis),
            ))
        } else {
            let max_content = accum.max.max(accum.min);
            let lo = inline_style.calc_size_basis(accum.min, accum.min, accum.min, basis);
            let hi = inline_style.calc_size_basis(accum.min, max_content, max_content, basis);
            lo.zip(hi).map(|(lo, hi)| (to_content_size(lo, pb_inline, style.box_sizing), to_content_size(hi, pb_inline, style.box_sizing)))
        };
        let explicit = if ignore_inline_style || inline_style.has_percentage() {
            None
        } else {
            bound_content(inline_style, basis, pb_inline, style.box_sizing)
        };
        let (mut min, mut max) = match (calc_bounds, explicit) {
            (Some((lo, hi)), _) => (lo, hi),
            (None, Some(width)) => (width, width),
            (None, None) => (accum.min, accum.max.max(accum.min)),
        };
        let min_w = if let Some(width) = calc_size(min_inline, 0.0) { width.max(0.0) } else if min_inline.has_percentage() { 0.0 } else { bound_content(min_inline, basis, pb_inline, style.box_sizing).unwrap_or(0.0).max(0.0) };
        let max_w = (if let Some(width) = calc_size(max_inline, f32::INFINITY) { width } else if max_inline.has_percentage() { f32::INFINITY } else { bound_content(max_inline, basis, pb_inline, style.box_sizing).unwrap_or(f32::INFINITY) }).max(min_w);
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
        let [top, right, bottom, left] = style.inset();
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
            let root = alloc(&mut tree, None, BoxKind::Block, BoxStyle {
                width: p(200.0),
                height: p(50.0),
                box_sizing: BoxSizing::BorderBox,
                border: [5.0; 4],
                margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto],
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.padding = [lp(10.0); 4];
            }));
            let result = run(&tree, root, &viewport());
            let fragment = find(&result.fragments, result.root, root);
            rect(fragment, 300.0, 0.0, 200.0, 50.0);
            let margin = fragment.margin(&result.fragments);
            close(margin.left, 300.0); close(margin.right, 300.0);
            close(fragment.content_rect(&result.fragments).width, 170.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, BoxStyle {
                width: LengthPctAuto::Auto,
                height: p(20.0),
                border: [5.0; 4],
                margin: [p(0.0), p(10.0), p(0.0), p(20.0)],
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.padding = [lp(10.0); 4];
            }));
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
            let relative = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                position: PositionKind::Relative,
                width: p(50.0),
                height: p(20.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.inset = [p(5.0), LengthPctAuto::Auto, LengthPctAuto::Auto, p(7.0)];
            }));
            let sticky = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                position: PositionKind::Sticky,
                width: p(50.0),
                height: p(20.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.inset = [p(10.0), LengthPctAuto::Auto, LengthPctAuto::Auto, p(10.0)];
            }));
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
            let box_id = alloc(&mut tree, None, BoxKind::Block, BoxStyle {
                width: p(100.0),
                box_sizing: BoxSizing::BorderBox,
                border: [5.0; 4],
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.padding = [lp(10.0); 4];
            }));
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
            let parent = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.min_height = p(40.0);
            }));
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
        fn non_replaced_aspect_ratio_transfers_content_box_axis() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                width: p(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.aspect_ratio = Some(2.0);
            }));
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 100.0, 50.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                height: p(60.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.aspect_ratio = Some(2.0);
            }));
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 120.0, 60.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                width: p(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.max_height = p(30.0);
                rare.aspect_ratio = Some(2.0);
            }));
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
        fn aspect_ratio_auto_height_grows_to_content_before_bounds() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                width: p(10.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.aspect_ratio = Some(2.0);
            }));
            alloc(&mut tree, Some(child), BoxKind::Block, style! { height: p(40.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 10.0, 40.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                width: p(10.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.aspect_ratio = Some(2.0);
                rare.max_height = p(20.0);
            }));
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
                width: p(200.0)
            }.with_rare_field(|rare| rare.clips_paint_contain = true));
            let result = run(&tree, root, &viewport());
            assert!(find(&result.fragments, result.root, root).clips_overflow());
        }

        #[test]
        fn non_replaced_aspect_ratio_border_box_uses_border_edges() {
            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                width: p(100.0),
                border: [20.0; 4],
                box_sizing: BoxSizing::BorderBox,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.aspect_ratio = Some(2.0);
            }));
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 100.0, 50.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                width: p(100.0),
                border: [20.0; 4],
                box_sizing: BoxSizing::BorderBox,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.aspect_ratio_auto = true;
                rare.aspect_ratio = Some(2.0);
            }));
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 100.0, 70.0);
        }

        #[test]
        fn aspect_ratio_auto_block_min_honors_overflow_and_min_height() {
            let run_child = |extra: &str| {
                let mut tree = BoxTree::new();
                let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
                let child = match extra {
                    "hidden" => alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                width: p(100.0),
                overflow_y: OverflowMode::Hidden,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.aspect_ratio = Some(1.0);
            })),
                    "min-zero" => alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                width: p(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.aspect_ratio = Some(1.0);
                rare.min_height = p(0.0);
            })),
                    _ => alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                width: p(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.aspect_ratio = Some(1.0);
            })),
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
            let child = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                height: p(100.0),
                margin: [p(0.0), LengthPctAuto::Auto, p(0.0), LengthPctAuto::Auto],
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.aspect_ratio = Some(1.0);
            }));
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 50.0, 0.0, 100.0, 100.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                width: LengthPctAuto::MaxContent,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.max_height = p(100.0);
                rare.aspect_ratio = Some(1.0);
            }));
            alloc(&mut tree, Some(child), BoxKind::Block, style! { width: p(200.0), height: p(200.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 100.0, 100.0);

            let mut tree = BoxTree::new();
            let root = alloc(&mut tree, None, BoxKind::Block, style! { width: p(200.0) });
            let child = alloc(&mut tree, Some(root), BoxKind::Block, BoxStyle {
                width: LengthPctAuto::MaxContent,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.min_height = p(100.0);
                rare.aspect_ratio = Some(1.0);
            }));
            alloc(&mut tree, Some(child), BoxKind::Block, style! { width: p(50.0), height: p(50.0) });
            let result = run(&tree, root, &viewport());
            rect(find(&result.fragments, result.root, child), 0.0, 0.0, 100.0, 100.0);
        }
    }
}
