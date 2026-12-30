// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! In-flow child placement, float avoidance and margin collapse inside a block.

use super::edges::{
    bound_auto, bound_content, clear_flags, logical_inline_extent, logical_margins_from_physical,
    logical_place, logical_to_physical_margins, physical_shift, reproject_space, resolve_edges,
    solve_logical_margins, ResolvedEdges,
};
use super::inline_plan::{
    align_in_parent, block_align, block_justify, justify_offset, resolve_inline, InlinePlan,
};
use super::intrinsic::{measure_box, measure_orthogonal_block};
use super::layout::{
    container_padding_rect, establishes_bfc_ctx, is_percent_scroller, is_self_collapsing,
    least_content_height, place_fragment,
};
use super::margins::{append_end_margin, append_start_margin};
use super::Walker;
use crate::box_tree::BoxKind;
use crate::context::{
    ConstraintSpace, FloatBandSide, FloatExclusion, MarginStrut, OofCandidate, OofStaticPosition,
};
use crate::fc::align::side_indices;
use crate::fc::block::screen_extent;
use crate::fc::block_flow::{FlowEnds, FlowStart, FlowState, FEW_CHILDREN};
use crate::fc::inline_block_baseline::{baseline_source, hides_baselines, BaselineSource};
use crate::fc::waiting::{Waiting, MAX_WAITING};
use crate::fc::{is_out_of_flow, relative_offset, union_rect, LayoutMark};
use crate::FragmentId;
use crate::geometry::{
    Direction, LogicalPoint, LogicalRect, LogicalSize, PhysicalEdges, PhysicalRect, PhysicalSize,
    WritingMode,
};
use crate::style_extract::{
    AlignValue, BoxStyle, DisplayMode, FloatSide, LengthPctAuto, PositionKind, TextAlign,
};
use crate::BoxId;
use std::rc::Rc;

const FIT_SLACK: f32 = 1e-3;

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
    /// Where the child aligns in its parent, once its margins leave room for it.
    align: Option<(AlignValue, bool)>,
}

impl Walker<'_, '_> {
    pub(super) fn walk(&mut self, box_id: BoxId, start: Option<FlowStart>) -> FlowEnds {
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
            if is_end {
                ends.before_last = self.state();
            }
            let queued = self.ctx.oof_candidates.len();
            self.visit(child);
            self.note_waiting(child, queued);
            if is_end {
                ends.end = self.state();
            }
        }
        ends
    }

    fn note_waiting(&mut self, child: BoxId, queued: usize) {
        let Some(&first) = self.ctx.oof_candidates.get(queued) else {
            return;
        };
        if self.waiting.len() > MAX_WAITING {
            return;
        }
        let is_own = first.box_id == child && first.origin.is_none();
        self.waiting.push(if is_own {
            Waiting::Own(first)
        } else {
            Waiting::In(child)
        });
    }

    #[inline(never)]
    fn state(&self) -> Option<Rc<FlowState>> {
        (self.waiting.len() <= MAX_WAITING).then(|| {
            Rc::new(FlowState {
                cursor: self.cursor,
                pending: self.pending,
                collapse_top_open: self.collapse_top_open,
                collapsed_top: self.collapsed_top,
                open_strut: self.open_strut,
                bfc_block_offset: self.bfc_block_offset,
                first_baseline: self.first_baseline,
                last_baseline: self.last_baseline,
                baseline_in_children: self.baseline_in_children,
                ink: self.ink,
                max: (self.max_x, self.max_y),
                min: (self.min_x, self.min_y),
                has_solid_child: self.has_solid_child,
                waiting: self.waiting.clone(),
            })
        })
    }

    #[inline(never)]
    fn go_on_from(&mut self, state: &FlowState) {
        (self.cursor, self.pending) = (state.cursor, state.pending);
        (self.collapse_top_open, self.collapsed_top, self.open_strut) = (
            state.collapse_top_open,
            state.collapsed_top,
            state.open_strut,
        );
        self.bfc_block_offset = state.bfc_block_offset;
        (
            self.first_baseline,
            self.last_baseline,
            self.baseline_in_children,
        ) = (
            state.first_baseline,
            state.last_baseline,
            state.baseline_in_children,
        );
        self.ink = state.ink;
        ((self.max_x, self.max_y), (self.min_x, self.min_y)) = (state.max, state.min);
        self.has_solid_child = state.has_solid_child;
        self.waiting.clone_from(&state.waiting);
        self.ctx.queue_again(&state.waiting);
    }

    fn visit(&mut self, child: BoxId) {
        if Some(child) == self.skip_child {
            return;
        }
        let boxes = self.ctx.boxes;
        let Some(node) = boxes.get(child) else { return };
        let style = boxes.style_by_id(node.style_id);
        if is_out_of_flow(style) {
            if !node.is_outside_marker() {
                self.push_oof(child, style);
            }
            return;
        }
        if matches!(style.float, FloatSide::Left | FloatSide::Right) {
            self.layout_float(child, style);
            return;
        }
        self.layout_in_flow(child, style, node.kind);
        if self.start_receiver == Some(child) && node.kind == BoxKind::AnonymousBlock {
            self.raise_leading_floats(child);
        }
    }

    /// Link `fragment` at the end of this block's children, keeping the end for the next one.
    fn link_child(&mut self, fragment: FragmentId) {
        let last = self.last_child;
        self.last_child =
            self.ctx
                .fragments
                .append_child_after(self.container_frag, last, fragment);
    }

    /// Move the floats before the first line up with that line when its start is trimmed. The
    /// room they take from the lines stays where it was.
    #[inline(never)]
    fn raise_leading_floats(&mut self, holder: BoxId) {
        let mut trim = None;
        for id in self.ctx.fragments.children(self.container_frag) {
            let Some(fragment) = self.ctx.fragments.get(id) else {
                continue;
            };
            if fragment.box_id == holder {
                trim = crate::fc::text_box::start_trim_of(self.ctx, id, self.mode);
                break;
            }
        }
        let Some(trim) = trim.filter(|trim| *trim != 0.0) else {
            return;
        };
        let mut floats = Vec::new();
        for id in self.ctx.fragments.children(self.container_frag) {
            let Some(fragment) = self.ctx.fragments.get(id) else {
                continue;
            };
            if fragment.box_id == holder {
                break;
            }
            if fragment.is_float() {
                floats.push(id);
            }
        }
        let (dx, dy) = physical_shift(-trim, self.mode);
        for id in floats {
            let Some(margin) = self
                .ctx
                .fragments
                .get(id)
                .map(|f| f.margin(self.ctx.fragments))
            else {
                continue;
            };
            if let Some(fragment) = self.ctx.fragments.get_mut(id) {
                fragment.border_rect.x += dx;
                fragment.border_rect.y += dy;
            }
            self.include_child(id, margin, (0.0, 0.0));
        }
    }

    #[inline(never)]
    pub(super) fn lay_out_legend(
        &mut self,
        legend: BoxId,
        border_block: f32,
        explicit: Option<f32>,
        max_h: f32,
        mode: WritingMode,
    ) -> Option<crate::fc::fieldset::Legend> {
        let boxes = self.ctx.boxes;
        let mut space = self.child_space(boxes.style_by_id(boxes.get(legend)?.style_id));
        let available = self.span_inline.unwrap_or(self.content_inline);
        space.available.inline = available;
        space.pct_inline = Some(available);
        space.fixed_inline = Some(available);
        let prepared = crate::fc::fieldset::prepare_legend(
            self.ctx,
            legend,
            &mut space,
            self.exclusions,
            available,
            border_block,
            mode,
        )?;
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
            let (band_start, band_end) =
                self.exclusions
                    .available_band(bfc_block, 1.0, self.own_band());
            let local_start = (band_start - self.bfc_inline_offset).clamp(0.0, self.content_inline);
            let local_end =
                (band_end - self.bfc_inline_offset).clamp(local_start, self.content_inline);
            let indent = if self.cursor == 0.0 {
                style
                    .text_indent()
                    .resolve_or_zero(Some(self.content_inline))
            } else {
                0.0
            };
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
            y: self.border_start.block
                + self.logical_padding.block_start
                + self.cursor
                + if self.collapse_top_open {
                    0.0
                } else {
                    self.pending.sum()
                },
            ..OofStaticPosition::default()
        };
        self.ctx.oof_candidates.push(OofCandidate::new(
            child,
            static_pos,
            style.position == PositionKind::Fixed,
        ));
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
        let holds_items = matches!(
            child_style.display,
            DisplayMode::Flex | DisplayMode::Grid | DisplayMode::Table
        );
        let replaced = space
            .replaced_block
            .filter(|_| self.pct_block_from_cell && !holds_items);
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
        if self.space.empties_scrollers
            && self.pct_block_from_cell
            && child_style.writing_mode == self.mode
            && is_percent_scroller(child_style)
        {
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
        space.abs_block_y = self.space.abs_block_y
            + self.logical_padding.block_start
            + self.cursor
            + self.pending.sum();
        if child_style.writing_mode != self.mode {
            reproject_space(&space, child_style.writing_mode, self.dir)
        } else {
            space
        }
    }

    /// The inline range of this block's content in its formatting context.
    fn own_band(&self) -> (f32, f32) {
        (
            self.bfc_inline_offset,
            self.bfc_inline_offset + self.content_inline,
        )
    }

    /// Find where a box fits beside the floats, as its block position and local inline band.
    /// `margins` may overlap floats, so each only counts where it reaches past them.
    fn local_float_band(
        &self,
        start_block: f32,
        inline: f32,
        block: f32,
        margins: (f32, f32),
    ) -> (f32, f32, f32) {
        let within = self.own_band();
        let max_end = self.exclusions.max_float_block_end();
        let needed = block.max(1.0);
        let mut at = self.bfc_block_offset + start_block;
        loop {
            let (y, gs, ge) = self
                .exclusions
                .find_band_for_box(at, inline, needed, within);
            let (local_start, local_end) = self.margin_band(gs, ge, margins);
            if local_end - local_start >= inline - FIT_SLACK
                || inline + margins.0 + margins.1 > self.content_inline
                || y >= max_end
            {
                return (y, local_start, local_end);
            }
            let width = (ge - gs).max(0.0);
            let (next_y, _, _) =
                self.exclusions
                    .find_band_for_box(y + FIT_SLACK, width + FIT_SLACK, needed, within);
            if next_y <= y + FIT_SLACK {
                let (fallback, _, _) = self
                    .exclusions
                    .find_band_for_box(max_end, inline, needed, within);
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
        let inline_style = if self.mode.is_vertical() {
            style.height
        } else {
            style.width
        };
        let min_style = if self.mode.is_vertical() {
            style.min_height()
        } else {
            style.min_width()
        };
        let max_style = if self.mode.is_vertical() {
            style.max_height()
        } else {
            style.max_width()
        };
        let min_w = bound_auto(
            min_style,
            Some(self.content_inline),
            pb_inline,
            style.box_sizing,
            0.0,
            Some(self.content_inline),
        )
        .unwrap_or(0.0)
        .max(0.0);
        let max_w = bound_auto(
            max_style,
            Some(self.content_inline),
            pb_inline,
            style.box_sizing,
            f32::INFINITY,
            Some(self.content_inline),
        )
        .unwrap_or(f32::INFINITY)
        .max(min_w);
        let available = (self.content_inline
            - margins.inline_start.unwrap_or(0.0)
            - margins.inline_end.unwrap_or(0.0)
            - pb_inline)
            .max(0.0);
        let explicit = inline_style
            .stretch_size(available, Some(self.content_inline))
            .or_else(|| {
                bound_content(
                    inline_style,
                    Some(self.content_inline),
                    pb_inline,
                    style.box_sizing,
                )
            });
        if self.collapse_top_open {
            // The margins since the last float move the ones before this one, too.
            self.exclusions
                .move_open_floats(self.strut_before_child().sum());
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
                    let available = (self.content_inline
                        - margins.inline_start.unwrap_or(0.0)
                        - margins.inline_end.unwrap_or(0.0)
                        - pb_inline)
                        .max(0.0);
                    let max_content = intrinsic.max_content.max(intrinsic.min_content);
                    let shrink = max_content.min(available).max(intrinsic.min_content);
                    let size = if inline_style.is_auto_basis_calc() {
                        inline_style.calc_size_auto(
                            shrink,
                            pb_inline,
                            style.box_sizing,
                            Some(self.content_inline),
                        )
                    } else {
                        match inline_style {
                            LengthPctAuto::MinContent => intrinsic.min_content,
                            LengthPctAuto::MaxContent => max_content,
                            LengthPctAuto::CalcSize { .. } => inline_style
                                .calc_size_basis(
                                    intrinsic.min_content,
                                    max_content,
                                    available,
                                    Some(self.content_inline),
                                )
                                .unwrap_or(shrink),
                            _ => shrink,
                        }
                    };
                    size.max(min_w).min(max_w).max(0.0)
                }
            }
        };
        let fragment =
            self.layout_float_box(child, kind, &space, content_width, pb_inline, orthogonal);
        let physical_margin = logical_to_physical_margins(margins, self.mode, self.dir);
        self.ctx.fragments.set_margin(fragment, physical_margin);
        if let Some(fragment) = self.ctx.fragments.get_mut(fragment) {
            fragment.set_float(true);
        }
        let Some(border_rect) = self.ctx.fragments.get(fragment).map(|f| f.border_rect) else {
            return;
        };
        let child_inline = if self.mode.is_vertical() {
            border_rect.height
        } else {
            border_rect.width
        };
        let child_block = if self.mode.is_vertical() {
            border_rect.width
        } else {
            border_rect.height
        };
        let outer_inline = (child_inline
            + margins.inline_start.unwrap_or(0.0)
            + margins.inline_end.unwrap_or(0.0))
        .max(0.0);
        let outer_block =
            (child_block + margins.block_start.unwrap_or(0.0) + margins.block_end.unwrap_or(0.0))
                .max(0.0);
        // While the top edge is open the pending margins move this block, not the float in it.
        let open_strut = self.strut_before_child();
        let top_shift = if self.collapse_top_open {
            open_strut.sum() - self.open_strut.sum()
        } else {
            0.0
        };
        let flow_block = self.cursor
            + if self.collapse_top_open {
                top_shift
            } else {
                self.pending.sum()
            };
        let mut start_block = flow_block;
        let (clear_start, clear_end) = clear_flags(style.clear, self.dir);
        if clear_start || clear_end {
            start_block = self.exclusions.clearance_offset(
                clear_start,
                clear_end,
                self.bfc_block_offset + start_block,
            ) - self.bfc_block_offset;
        }
        if !self.exclusions.is_empty() {
            start_block =
                start_block.max(self.exclusions.max_float_block_start() - self.bfc_block_offset);
        }
        let (band_y_bfc, local_start, local_end) =
            self.local_float_band(start_block, outer_inline, outer_block, (0.0, 0.0));
        let band_y = band_y_bfc - self.bfc_block_offset - top_shift;
        let at_inline_end = (style.float == FloatSide::Right) == (self.dir == Direction::Ltr);
        let side = if at_inline_end {
            FloatBandSide::Right
        } else {
            FloatBandSide::Left
        };
        let inline_pos = match side {
            FloatBandSide::Left => local_start,
            FloatBandSide::Right => (local_end - outer_inline).max(local_start),
        };
        let rect = LogicalRect {
            origin: LogicalPoint {
                inline: self.bfc_inline_offset + inline_pos,
                block: band_y_bfc,
            },
            size: LogicalSize {
                inline: outer_inline,
                block: outer_block,
            },
        };
        if self.collapse_top_open {
            self.exclusions
                .add_open_float(FloatExclusion { rect, side }, open_strut.sum());
        } else {
            self.exclusions.add_float(FloatExclusion { rect, side });
        }
        let (rel_x, rel_y) = relative_offset(
            style,
            Some(self.content_inline),
            self.definite_content_block,
            style.direction,
        );
        let inline_origin = inline_pos + margins.inline_start.unwrap_or(0.0);
        let block_origin = band_y + margins.block_start.unwrap_or(0.0);
        let target = logical_place(
            self.content_phys,
            (self.content_origin_x, self.content_origin_y),
            self.mode,
            self.dir,
            inline_origin,
            block_origin,
            child_inline,
            child_block,
        );
        let (x, y) = (target.x + rel_x, target.y + rel_y);
        place_fragment(self.ctx, fragment, x, y);
        self.link_child(fragment);
        if style.position == PositionKind::Sticky {
            let cb_rect = container_padding_rect(self.ctx, self.container_frag);
            let scroll = self.ctx.scroll_container_fragment(child);
            crate::fc::replaced_oof::record_sticky_constraint_in(
                self.ctx,
                fragment,
                style,
                cb_rect,
                Some(self.container_frag),
                scroll,
            );
        }
        self.include_child(fragment, physical_margin, (rel_x, rel_y));
    }

    fn layout_float_box(
        &mut self,
        child: BoxId,
        kind: BoxKind,
        space: &ConstraintSpace,
        content_width: f32,
        pb_inline: f32,
        orthogonal: bool,
    ) -> FragmentId {
        if kind == BoxKind::Replaced {
            // A replaced float has its own size, not a shrink-to-fit one.
            return self.ctx.layout_among_floats(child, space, self.exclusions);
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
        self.ctx.layout_among_floats(child, &space, self.exclusions)
    }

    // A child of the opposite direction measures back from the context's end edge, or from its
    // own if that lies further out. Its lines and floats need this before its width is known.
    #[allow(clippy::too_many_arguments)]
    fn mirror_child_space(
        &mut self,
        child: BoxId,
        style: &BoxStyle,
        space: &mut ConstraintSpace,
        edges: &ResolvedEdges,
        justify: AlignValue,
        justify_safe: bool,
    ) {
        let plan = self.child_inline_plan(child, style, space, edges, justify, justify_safe);
        let far_edge = self.bfc_inline_offset
            + plan.margin_inline_start
            + plan.content
            + logical_inline_extent(edges);
        let axis = if self.exclusions.is_mirrored() {
            self.bfc_container_inline
        } else {
            self.bfc_container_inline.max(far_edge)
        };
        space.bfc_inline_offset = axis - far_edge;
        space.bfc_container_inline = axis;
    }

    /// Where a child goes on the inline axis, before it is laid out.
    #[allow(clippy::too_many_arguments)]
    fn child_inline_plan(
        &mut self,
        child: BoxId,
        style: &BoxStyle,
        space: &ConstraintSpace,
        edges: &ResolvedEdges,
        justify: AlignValue,
        justify_safe: bool,
    ) -> InlinePlan {
        let limited = self
            .ctx
            .has_keyword_limits(child, style)
            .then(|| self.ctx.with_inline_limits(child, style, space));
        let style = limited.as_deref().unwrap_or(style);
        let inline_style = if self.mode.is_vertical() {
            style.height
        } else {
            style.width
        };
        let keyword = inline_style.is_intrinsic_size();
        let fit = !matches!(
            justify,
            AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch
        ) && (inline_style.is_auto_sizing()
            || matches!(inline_style, LengthPctAuto::Stretch));
        let intrinsic = (keyword || fit).then(|| {
            if inline_style.is_auto_basis_calc() {
                self.ctx.measure_for_width(child, space, inline_style)
            } else {
                measure_box(self.ctx, child, space)
            }
        });
        let mut plan = resolve_inline(
            style,
            space,
            edges,
            intrinsic,
            self.mode,
            justify,
            justify_safe,
        );
        if matches!(
            justify,
            AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch
        ) {
            align_in_parent(
                self.ctx,
                child,
                space,
                edges,
                logical_inline_extent(edges),
                &mut plan,
            );
        }
        plan
    }

    fn layout_in_flow(&mut self, child: BoxId, style: &BoxStyle, kind: BoxKind) {
        let plan = self.plan_in_flow(child, style, kind);
        // Facts that no child layout changes: a mark is only needed where a take_back can
        // follow, and one that is never used would keep the undo log open for the whole page.
        let inline_style = if self.mode.is_vertical() {
            style.height
        } else {
            style.width
        };
        let settles_top = self.collapse_top_open && kind == BoxKind::AnonymousBlock;
        let beside = plan.avoid_floats
            && plan.child_bfc
            && inline_style.is_auto_sizing()
            && !self.exclusions.is_empty();
        let ruby = self.ctx.boxes.has_ruby() && self.ctx.has_only_inline_children(child);
        let mark = (settles_top || beside || ruby).then(|| self.ctx.mark());
        if plan.mirrored {
            self.exclusions
                .toggle_mirror(plan.space.bfc_container_inline);
        }
        let mut fragment = self
            .ctx
            .layout_among_floats(child, &plan.space, self.exclusions);
        if self.collapse_top_open
            && kind == BoxKind::AnonymousBlock
            && self.settle_before_lines(style, fragment, &plan)
        {
            let mark = mark.expect("a collapsing anonymous block needs its mark");
            self.ctx.take_back(mark);
            fragment = self
                .ctx
                .layout_among_floats(child, &plan.space, self.exclusions);
        }
        if plan.mirrored {
            self.exclusions.toggle_mirror(self.bfc_container_inline);
        }
        self.place_in_flow(child, style, kind, &plan, mark, fragment);
    }

    /// Margins adjoining this block's top edge, without the ones of the child being placed.
    fn strut_before_child(&self) -> MarginStrut {
        let mut strut = self.open_strut;
        strut.combine(self.pending);
        strut
    }

    /// Lines close the block's top edge. Returns whether that moved floats the lines avoid.
    #[inline(never)]
    fn settle_before_lines(
        &mut self,
        style: &BoxStyle,
        fragment: FragmentId,
        plan: &InFlowPlan,
    ) -> bool {
        let has_lines =
            self.ctx.fragments.get(fragment).is_some_and(|f| {
                !is_self_collapsing(style, self.mode, &f.border_rect, &plan.edges)
            });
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
        let (justify, justify_safe) = block_justify(self.ctx, child, style);
        let align = if matches!(
            justify,
            AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch
        ) {
            block_align(self.ctx, child).map(|value| (value, true))
        } else {
            Some((justify, justify_safe))
        };
        let mut provisional_pending = self.pending;
        let child_node = self.ctx.boxes.get(child).and_then(|node| node.node_id);
        append_start_margin(
            &mut provisional_pending,
            self.ctx.doc,
            child_node,
            margin_block_start,
        );
        let (clear_start, clear_end) = clear_flags(style.clear, self.dir);
        let mut top_strut = self.open_strut;
        top_strut.combine(provisional_pending);
        // Clearing a float at this block's top edge keeps the child's margin from moving it.
        let clears_open = self.exclusions.clears_open_float(clear_start, clear_end);
        let top_margin = if clears_open {
            self.strut_before_child()
        } else {
            top_strut
        };
        let provisional_top = self.cursor + top_margin.sum() - self.open_strut.sum();
        let child_bfc = establishes_bfc_ctx(self.ctx, child, style, style.is_multicol());
        let avoid_floats = kind == BoxKind::Replaced || child_bfc;
        if self.collapse_top_open && (avoid_floats || clear_start || clear_end) {
            self.exclusions.move_open_floats(top_margin.sum());
        }
        let provisional_border_top = if clear_start || clear_end {
            self.exclusions.clearance_offset(
                clear_start,
                clear_end,
                self.bfc_block_offset + provisional_top,
            ) - self.bfc_block_offset
        } else {
            provisional_top
        };
        let mut space = self.child_space(style);
        if self.fieldset_content == Some(child) {
            space.used_block = self.definite_content_block;
            if space.used_block.is_none() && self.fieldset_limit.is_finite() {
                let block = self.probe_block_at(child, &space, self.content_inline, true);
                space.used_block =
                    Some(self.fieldset_limit.max(0.0)).filter(|&limit| block > limit);
            }
        }
        space.set_fragmentainer_offset(self.bfc_block_offset + provisional_border_top);
        if let Some(block) = self.multicol_block {
            space.set_fragmentainer_offset(space.fragmentainer_offset - self.column_start);
            space.set_fragmentainer_block_size(Some(block));
        }
        space.top_strut = if provisional_border_top > provisional_top {
            MarginStrut::default()
        } else {
            top_strut
        };
        let moved = edges.logical.margin.inline_start.is_none()
            || edges.logical.margin.inline_end.is_none()
            || align.is_some();
        let start = if !child_bfc && style.writing_mode == self.mode && moved {
            self.child_inline_plan(child, style, &space, &edges, justify, justify_safe)
                .margin_inline_start
        } else {
            margin_inline_start
        };
        space.bfc_inline_offset = self.bfc_inline_offset + start;
        space.bfc_container_inline = self.bfc_container_inline;
        let inline_style = if self.mode.is_vertical() {
            style.height
        } else {
            style.width
        };
        if child_bfc && style.writing_mode == self.mode && !self.exclusions.is_empty() {
            let margins = margin_inline_start + margin_inline_end;
            let band_top = self.bfc_block_offset + provisional_border_top;
            let mut band = self
                .exclusions
                .available_band(band_top, 1.0, self.own_band());
            // A taller child only narrows its band, so equal bands need no height.
            if band
                != self
                    .exclusions
                    .available_band(band_top, f32::INFINITY, self.own_band())
            {
                let full = (self.content_inline - margins).max(0.0);
                let block = self
                    .probe_block_at(child, &space, full, inline_style.is_auto_sizing())
                    .max(1.0);
                band = self
                    .exclusions
                    .available_band(band_top, block, self.own_band());
            }
            let (band_start, band_end) = band;
            let (local_start, local_end) = self.margin_band(
                band_start,
                band_end,
                (margin_inline_start, margin_inline_end),
            );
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
        let mirrored =
            style.direction != self.dir && style.writing_mode == self.mode && !avoid_floats;
        if mirrored {
            self.mirror_child_space(child, style, &mut space, &edges, justify, justify_safe);
        }
        space.set_trim_start(self.start_receiver == Some(child));
        space.set_trim_end(self.end_receiver == Some(child));
        InFlowPlan {
            edges,
            space,
            top_strut,
            avoid_floats,
            child_bfc,
            floats_before,
            mirrored,
            align,
        }
    }

    // Out of line: a constraint space on the frame of every nested block is too much stack.
    #[inline(never)]
    fn probe_block_at(
        &mut self,
        child: BoxId,
        space: &ConstraintSpace,
        inline: f32,
        auto_inline: bool,
    ) -> f32 {
        let mut trial = space.clone();
        trial.available.inline = inline;
        trial.fixed_inline = Some(inline);
        if auto_inline {
            trial.pct_inline = Some(inline);
        }
        self.ctx.probe(child, &trial).block_size(self.mode)
    }

    /// Lay out a box that is too tall for the band it got in the narrower one that is free
    /// further down, at the same block position. `None` when its minimum width does not fit.
    #[inline(never)]
    fn layout_beside_floats(
        &mut self,
        child: BoxId,
        style: &BoxStyle,
        plan: &InFlowPlan,
        mark: LayoutMark,
        top: f32,
        mut block: f32,
    ) -> Option<((f32, f32, f32), FragmentId)> {
        const TRIES: usize = 4;
        let limited = self
            .ctx
            .has_keyword_limits(child, style)
            .then(|| self.ctx.with_inline_limits(child, style, &plan.space));
        let style = limited.as_deref().unwrap_or(style);
        let margins = plan.edges.logical.margin;
        let margins = (
            margins.inline_start.unwrap_or(0.0),
            margins.inline_end.unwrap_or(0.0),
        );
        let pb_inline = logical_inline_extent(&plan.edges);
        let min_style = if self.mode.is_vertical() {
            style.min_height()
        } else {
            style.min_width()
        };
        let min = bound_content(
            min_style,
            Some(self.content_inline),
            pb_inline,
            style.box_sizing,
        )
        .unwrap_or(0.0)
        .max(0.0)
            + pb_inline;
        let at = self.bfc_block_offset + top;
        let (start, end) = self
            .exclusions
            .band_edges(at, f32::INFINITY, self.own_band());
        if start > end {
            return None;
        }
        let narrowest = self.margin_band(start, end, margins);
        // Negative margins alone already make the box this wide, however little room is left.
        let min = min.max(-(margins.0 + margins.1));
        if narrowest.1 - narrowest.0 < min {
            return None;
        }
        let mut found = None;
        for left in (0..TRIES).rev() {
            let needed = if left == 0 {
                f32::INFINITY
            } else {
                block.max(1.0)
            };
            let (start, end) = self.exclusions.available_band(at, needed, self.own_band());
            let (start, end) = self.margin_band(start, end, margins);
            if matches!(found, Some(((_, s, e), _)) if (s, e) == (start, end)) {
                break;
            }
            self.ctx.take_back(mark);
            let fragment =
                self.layout_in_band(child, &plan.space, end - start + margins.0 + margins.1);
            found = Some(((at, start, end), fragment));
            let rect = self.ctx.fragments.get(fragment)?.border_rect;
            block = if self.mode.is_vertical() {
                rect.width
            } else {
                rect.height
            };
        }
        found
    }

    #[inline(never)]
    fn layout_in_band(&mut self, child: BoxId, space: &ConstraintSpace, inline: f32) -> FragmentId {
        let mut space = space.clone();
        space.available.inline = inline;
        space.fixed_inline = Some(inline);
        space.pct_inline = Some(inline);
        self.ctx.layout_among_floats(child, &space, self.exclusions)
    }

    #[inline(never)]
    fn layout_with_annotation_space(
        &mut self,
        child: BoxId,
        space: &ConstraintSpace,
        annotation_space: f32,
    ) -> FragmentId {
        let mut space = space.clone();
        space.set_annotation_space(annotation_space);
        self.ctx.layout_among_floats(child, &space, self.exclusions)
    }

    /// Empty space above a child's first line: its own padding, and the distance from its
    /// border box to the previous sibling's, plus that sibling's last line gap. A border on
    /// the child, or a formatting context of its own, leaves only the padding. A first child
    /// adds the space above this block, unless a border or padding here lies between.
    fn annotation_space_for(
        &self,
        style: &BoxStyle,
        border_top: f32,
        edges: &ResolvedEdges,
        child_bfc: bool,
    ) -> f32 {
        if style.writing_mode != self.mode {
            return 0.0;
        }
        let padding = edges.logical.padding.block_start;
        if child_bfc || edges.logical.border.block_start > 0.0 {
            return padding;
        }
        let before = match self.prev_border_bottom {
            // Every block in a column keeps its annotations inside its own lines.
            Some(_) if self.multicol_block.is_some() || self.span_inline.is_some() => 0.0,
            Some(bottom) => border_top - bottom + self.prev_gap,
            None if self.multicol_block.is_some() || self.span_inline.is_some() => 0.0,
            None => {
                let edge = self.border_start.block + self.logical_padding.block_start;
                let above = if edge > 0.0 {
                    0.0
                } else {
                    self.space.annotation_space
                };
                border_top + self.moved_by_child + above
            }
        };
        (before + padding).max(0.0)
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn place_in_flow(
        &mut self,
        child: BoxId,
        style: &BoxStyle,
        kind: BoxKind,
        plan: &InFlowPlan,
        mark: Option<LayoutMark>,
        mut fragment: FragmentId,
    ) {
        let child_is_solid = self.ctx.last_block_is_solid;
        let child_node = self.ctx.boxes.get(child).and_then(|node| node.node_id);
        let InFlowPlan {
            edges,
            space,
            avoid_floats,
            child_bfc,
            floats_before,
            ..
        } = plan;
        let (avoid_floats, child_bfc) = (*avoid_floats, *child_bfc);
        let base_pending = self.pending;
        let (clear_start, clear_end) = clear_flags(style.clear, self.dir);
        let Some(fragment_ref) = self.ctx.fragments.get(fragment) else {
            if mark.is_some() {
                self.ctx.fragments.release();
            }
            return;
        };
        let mut margin = fragment_ref.margin(self.ctx.fragments);
        let mut border_rect = fragment_ref.border_rect;
        let orthogonal = style.writing_mode != self.mode;
        let mut margin_logical = if orthogonal {
            edges.logical.margin
        } else {
            logical_margins_from_physical(
                [
                    Some(margin.top),
                    Some(margin.right),
                    Some(margin.bottom),
                    Some(margin.left),
                ],
                self.mode,
                self.dir,
            )
        };
        let mut child_inline = if self.mode.is_vertical() {
            border_rect.height
        } else {
            border_rect.width
        };
        let mut child_block = if self.mode.is_vertical() {
            border_rect.width
        } else {
            border_rect.height
        };
        let (is_idx, ie_idx, _, _) = side_indices(self.mode, self.dir);
        let has_auto_inline_margin = matches!(style.margin[is_idx], LengthPctAuto::Auto)
            || matches!(style.margin[ie_idx], LengthPctAuto::Auto);
        let inline_style = if self.mode.is_vertical() {
            style.height
        } else {
            style.width
        };
        let container_inline = if style.spans_columns() {
            self.span_inline.unwrap_or(self.content_inline)
        } else {
            self.content_inline
        };
        let width_definite = space.used_inline.is_some()
            || inline_style
                .resolve(Some(container_inline))
                .filter(|v| v.is_finite())
                .is_some();
        if has_auto_inline_margin && (kind == BoxKind::Replaced || width_definite) {
            let start = edges.logical.margin.inline_start;
            let end = edges.logical.margin.inline_end;
            let (ms, me) = match (start, end) {
                (Some(s), Some(e)) => (s, e),
                _ => {
                    let free =
                        container_inline - child_inline - start.unwrap_or(0.0) - end.unwrap_or(0.0);
                    solve_logical_margins(start, end, free)
                }
            };
            margin_logical.inline_start = Some(ms);
            margin_logical.inline_end = Some(me);
            margin = logical_to_physical_margins(margin_logical, self.mode, self.dir);
            self.ctx.fragments.set_margin(fragment, margin);
        }
        if let (Some((align, safe)), false) = (plan.align, has_auto_inline_margin) {
            // Its own layout may have moved the box, so start from the specified margins.
            let (start, end) = (
                edges.logical.margin.inline_start.unwrap_or(0.0),
                edges.logical.margin.inline_end.unwrap_or(0.0),
            );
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
            append_start_margin(
                &mut combined_pending,
                self.ctx.doc,
                child_node,
                margin_logical.block_start.unwrap_or(0.0),
            );
            placing = combined_pending;
        }
        let clears_open =
            self.exclusions
                .clears_open_float_before(clear_start, clear_end, *floats_before);
        let pre_clear_top = if clears_open {
            self.strut_before_child().sum() - self.open_strut.sum()
        } else {
            self.cursor + placing.sum()
        };
        let mut border_top = pre_clear_top;
        if clear_start || clear_end {
            border_top = self.exclusions.clearance_offset_before(
                clear_start,
                clear_end,
                self.bfc_block_offset + border_top,
                *floats_before,
            ) - self.bfc_block_offset;
        }
        let has_clearance = clears_open || border_top > pre_clear_top;
        let self_collapsing = matches!(kind, BoxKind::Block | BoxKind::AnonymousBlock)
            && !child_bfc
            && !child_is_solid
            && is_self_collapsing(style, self.mode, &border_rect, edges);
        if !self_collapsing {
            self.has_solid_child = true;
        }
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
            let (start, end) = (
                edges.logical.margin.inline_start,
                edges.logical.margin.inline_end,
            );
            let inline_margins = (start.unwrap_or(0.0), end.unwrap_or(0.0));
            let mut band =
                self.local_float_band(search_top, child_inline, child_block, inline_margins);
            if collapses && band.0 > self.bfc_block_offset + search_top {
                // Pushed down by a float, so the start margin no longer reaches the top edge.
                combined_pending = base_pending;
                closed_strut = self.strut_before_child();
                top_shift = closed_strut.sum() - self.open_strut.sum();
                self.exclusions.move_open_floats(closed_strut.sum());
                band = self.local_float_band(top_shift, child_inline, child_block, inline_margins);
            }
            let is_moved = band.0 > self.bfc_block_offset + search_top + FIT_SLACK;
            let is_sized_by_band = child_bfc && inline_style.is_auto_sizing() && is_moved;
            // Without floats the band is all of the block, as in the first layout.
            if let Some(mark) = mark.filter(|_| is_sized_by_band) {
                let beside = if collapses || orthogonal || kind == BoxKind::Table {
                    None
                } else {
                    self.layout_beside_floats(child, style, plan, mark, search_top, child_block)
                };
                let band_available = band.2 - band.1 + inline_margins.0 + inline_margins.1;
                let relaid = if let Some((beside_band, fragment)) = beside {
                    band = beside_band;
                    Some(fragment)
                } else if (band_available - child_inline).abs() > FIT_SLACK {
                    self.ctx.take_back(mark);
                    Some(self.layout_in_band(child, &plan.space, band_available))
                } else {
                    None
                };
                if let Some(relaid) = relaid {
                    fragment = relaid;
                    if let Some(f) = self.ctx.fragments.get(fragment) {
                        margin = f.margin(self.ctx.fragments);
                        border_rect = f.border_rect;
                    }
                    child_inline = if self.mode.is_vertical() {
                        border_rect.height
                    } else {
                        border_rect.width
                    };
                    child_block = if self.mode.is_vertical() {
                        border_rect.width
                    } else {
                        border_rect.height
                    };
                    margin_logical = if orthogonal {
                        edges.logical.margin
                    } else {
                        logical_margins_from_physical(
                            [
                                Some(margin.top),
                                Some(margin.right),
                                Some(margin.bottom),
                                Some(margin.left),
                            ],
                            self.mode,
                            self.dir,
                        )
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
                inline_shift =
                    local_start + if end.is_none() { free / 2.0 } else { free } - used_start;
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
                    append_end_margin(
                        &mut self.pending,
                        self.ctx.doc,
                        child_node,
                        margin_logical.block_end.unwrap_or(0.0),
                    );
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
        if self.ctx.boxes.has_ruby()
            && self.exclusions.len() == *floats_before
            && self.ctx.has_only_inline_children(child)
        {
            let wanted = self.annotation_space_for(style, placed_border_top, edges, child_bfc);
            if (wanted - space.annotation_space).abs() > 1e-3 {
                let mark = mark.expect("a box with ruby annotations needs its mark");
                self.ctx.take_back(mark);
                fragment = self.layout_with_annotation_space(child, space, wanted);
                self.ctx.fragments.set_margin(fragment, margin);
                if let Some(f) = self.ctx.fragments.get(fragment) {
                    child_inline = if self.mode.is_vertical() {
                        f.border_rect.height
                    } else {
                        f.border_rect.width
                    };
                    child_block = if self.mode.is_vertical() {
                        f.border_rect.width
                    } else {
                        f.border_rect.height
                    };
                }
            }
        }
        if mark.is_some() {
            self.ctx.fragments.release();
        }
        let (rel_x, rel_y) = relative_offset(
            style,
            Some(self.content_inline),
            self.definite_content_block,
            style.direction,
        );
        let inline_origin = inline_shift + margin_logical.inline_start.unwrap_or(0.0);
        let target = logical_place(
            self.content_phys,
            (self.content_origin_x, self.content_origin_y),
            self.mode,
            self.dir,
            inline_origin,
            placed_border_top,
            child_inline,
            child_block,
        );
        let (x, y) = (target.x + rel_x, target.y + rel_y);
        place_fragment(self.ctx, fragment, x, y);
        if !self.ctx.is_linked(fragment) {
            self.link_child(fragment);
        }
        if self.ctx.boxes.has_ruby() && !self_collapsing {
            self.prev_border_bottom = Some(placed_border_top + child_block.max(0.0));
            self.prev_gap = self
                .ctx
                .fragments
                .inline_bottom_gap(fragment)
                .unwrap_or(0.0);
        }
        if advance_cursor {
            if self_collapsing && has_clearance {
                // Clearance keeps the box's own margins apart from the ones before it.
                self.pending = child_strut;
                let start = if used_strut {
                    self.ctx
                        .fragments
                        .collapsed_margin_before_end(fragment)
                        .sum()
                } else {
                    let start = margin_logical.block_start.unwrap_or(0.0);
                    self.pending.append(start);
                    append_end_margin(
                        &mut self.pending,
                        self.ctx.doc,
                        child_node,
                        margin_logical.block_end.unwrap_or(0.0),
                    );
                    start
                };
                self.cursor = placed_border_top - start;
            } else if self_collapsing {
                // The box has its place, so later margins do not move the floats in it.
                self.exclusions.settle(placing.sum());
                self.pending = combined_pending;
                if !used_strut {
                    append_end_margin(
                        &mut self.pending,
                        self.ctx.doc,
                        child_node,
                        margin_logical.block_end.unwrap_or(0.0),
                    );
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
            crate::fc::replaced_oof::record_sticky_constraint_in(
                self.ctx,
                fragment,
                style,
                cb_rect,
                Some(self.container_frag),
                scroll,
            );
        }
        self.update_baselines(fragment, placed_border_top);
        // Solving an over-constrained width can turn a zero end margin
        // negative. That adjustment only positions the box, not its overflow.
        let scroll_margin = logical_to_physical_margins(edges.logical.margin, self.mode, self.dir);
        self.include_child(fragment, scroll_margin, (rel_x, rel_y));
    }

    /// How far a child moves so that the line of this item's marker, which shares the child's
    /// first baseline, starts no higher than the child. Zero for a child without a line.
    fn marker_push(
        &mut self,
        fragment: FragmentId,
        child_block: f32,
        self_collapsing: bool,
    ) -> f32 {
        let Some(marker) = self.marker else {
            return 0.0;
        };
        let Some(line) = self.ctx.first_marker_line(fragment, self.mode, self.dir) else {
            return 0.0;
        };
        self.marker = None;
        let fits = line
            .strut_of
            .is_some_and(|owner| self.ctx.shares_strut(marker, owner));
        if fits || self_collapsing {
            return 0.0;
        }
        let from_end = matches!(self.mode, WritingMode::VerticalRl | WritingMode::SidewaysRl);
        let ascent = if from_end {
            child_block - line.baseline
        } else {
            line.baseline
        };
        (self.ctx.marker_strut(marker).ascent - ascent).max(0.0)
    }

    /// A marker that no child took forms the only line of the item. It gives the item a height
    /// and keeps the margins from collapsing through it.
    pub(super) fn finish_marker(&mut self) {
        let Some(marker) = self.marker else { return };
        if self.collapse_top_open {
            self.collapsed_top
                .combine(std::mem::take(&mut self.pending));
        }
        let margin = if self.collapse_bottom_allowed {
            0.0
        } else {
            self.pending.sum()
        };
        let mut size = self.ctx.marker_line_size(marker);
        if self.trim_start || self.trim_end {
            let boxes = self.ctx.boxes;
            let style = boxes
                .get(marker)
                .and_then(|node| node.parent)
                .and_then(|parent| boxes.style(parent));
            if let Some(style) = style {
                let (start, end) = crate::fc::text_box::marker_line_trims(
                    self.ctx,
                    marker,
                    style,
                    self.trim_start,
                    self.trim_end,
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
            let at = |last| {
                probed
                    .block_baseline(self.mode, last)
                    .map(|value| offset + value)
            };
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
        let Some(fragment) = self.ctx.fragments.get(fragment_id) else {
            return;
        };
        let border = fragment.border_rect;
        let ink = fragment.ink_overflow(self.ctx.fragments);
        let ink_parent = if ink == border {
            border
        } else {
            PhysicalRect {
                x: border.x + ink.x,
                y: border.y + ink.y,
                width: ink.width,
                height: ink.height,
            }
        };
        self.ink = union_rect(self.ink, ink_parent);
        // A whitespace-only anonymous line after a collapsed margin has
        // a position, but no line box to contribute to scrollable overflow.
        if fragment.node_id.is_none()
            && (border.width == 0.0 || border.height == 0.0)
            && fragment.scroll_overflow(self.ctx.fragments)
                == (PhysicalSize {
                    width: border.width,
                    height: border.height,
                })
        {
            return;
        }
        let margin_x = if self.reverse_x {
            margin.left
        } else {
            margin.right
        };
        let margin_y = if self.reverse_y {
            margin.top
        } else {
            margin.bottom
        };
        let shift = (
            if self.reverse_x { -rel.0 } else { rel.0 },
            if self.reverse_y { -rel.1 } else { rel.1 },
        );
        let size =
            self.scroll_end
                .child_size(fragment, self.ctx.fragments, margin_x, margin_y, shift);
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
