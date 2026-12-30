// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Block layout entry point, block formatting contexts and their helpers.

use super::columns::layout_balanced_columns;
use super::edges::{
    block_bound, bound_content, definite_basis, finished_block_init, height_basis, inline_basis,
    logical_block_extent, logical_inline_extent, logical_place, logical_to_physical_margins,
    percent_basis, physical_shift, ratio_block_from_inline, ratio_border_box,
    ratio_inline_from_block, reproject_space, resolve_edges, solve_logical_margins, LogicalMargins,
    ResolvedEdges,
};
use super::inline_plan::{align_in_parent, block_justify, fits_content, resolve_inline};
use super::intrinsic::cell_block_sizing;
use super::margins::{align_content_shift, append_end_margin, append_start_margin, quirky_cell_end};
use super::Walker;
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace, MarginStrut, OofCandidate, OofStaticPosition};
use crate::fc::multicol::extents::{reversed_x, reversed_y, Extents};
use crate::fc::{overflow_establishes_bfc, physical_edges, relative_offset, union_rect, LayoutCtx};
use crate::FragmentId;
use crate::geometry::{Direction, LogicalPoint, PhysicalRect, PhysicalSize, WritingMode};
use crate::style_extract::{
    AlignValue, BoxSizing, BoxStyle, ColumnFill, DisplayMode, FloatSide, LengthPctAuto,
    OverflowMode, PositionKind,
};
use crate::BoxId;

/// Lay out a block box in `space` and return its allocated fragment id.
pub fn layout_block(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
    parent_exclusions: &mut ExclusionSpace,
) -> FragmentId {
    let is_balanced = ctx.column_trial.is_none()
        && ctx.boxes.get(box_id).is_some_and(|node| {
            let style = ctx.boxes.style_by_id(node.style_id);
            style.is_multicol() && style.column_fill() == ColumnFill::Balance
        });
    if is_balanced {
        return layout_balanced_columns(ctx, box_id, space, parent_exclusions);
    }
    layout_block_inner(ctx, box_id, space, parent_exclusions)
}

#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub(super) fn layout_block_inner(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    space: &ConstraintSpace,
    parent_exclusions: &mut ExclusionSpace,
) -> FragmentId {
    let boxes = ctx.boxes;
    let Some(node) = boxes.get(box_id) else {
        return ctx.alloc_empty_fragment(box_id);
    };
    let style = boxes.style_by_id(node.style_id);
    let content_sized = space.content_sized_box(box_id, style);
    let (style, space) = content_sized
        .as_deref()
        .map_or((style, space), |own| (&own.0, &own.1));
    let limited = ctx.own_limits(box_id, style, space);
    let style = limited.as_deref().unwrap_or(style);
    let node_id = node.node_id;
    let is_root_box = ctx.boxes.root() == Some(box_id)
        || node.parent.is_none()
        || is_root_element_box(ctx, box_id, node_id);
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
    let cb_dir = if is_root_box {
        box_dir
    } else {
        space.direction
    };
    // A margin that leaves the box moves it only along the block axis of its container.
    let has_same_axis = is_root_box || space.cb_writing_mode == mode;
    let mut local_space;
    let space = if space.writing_mode != mode || space.direction != cb_dir {
        local_space = reproject_space(space, mode, cb_dir);
        if is_root_box {
            local_space.orthogonal = false;
        }
        &local_space
    } else {
        space
    };
    let basis = inline_basis(space);
    let mut edges = resolve_edges(style, basis, mode, cb_dir);
    if let (Some(border), BoxKind::TableCell) = (space.border_override, node.kind) {
        edges.border = border;
        edges.logical.border = physical_edges(border).to_logical(mode, cb_dir);
    }
    let (padding, border) = (edges.padding, edges.border);
    let (pb_inline, pb_block) = (logical_inline_extent(&edges), logical_block_extent(&edges));
    let block_sizing = cell_block_sizing(node.kind, style, space);
    let inline_style = if mode.is_vertical() {
        style.height
    } else {
        style.width
    };
    let block_style = if mode.is_vertical() {
        style.width
    } else {
        style.height
    };
    let min_inline_style = if mode.is_vertical() {
        style.min_height()
    } else {
        style.min_width()
    };
    let max_inline_style = if mode.is_vertical() {
        style.max_height()
    } else {
        style.max_width()
    };
    let min_block_style = if mode.is_vertical() {
        style.min_width()
    } else {
        style.min_height()
    };
    let max_block_style = if mode.is_vertical() {
        style.max_width()
    } else {
        style.max_height()
    };
    let overflow_inline = if mode.is_vertical() {
        style.overflow_y
    } else {
        style.overflow_x
    };
    let justify_block = space.used_inline.is_none()
        && !space.orthogonal
        && matches!(
            style.position,
            PositionKind::Static | PositionKind::Relative
        )
        && style.float == FloatSide::None
        && matches!(
            style.display,
            DisplayMode::Block | DisplayMode::FlowRoot | DisplayMode::ListItem
        );
    let (justify, justify_safe) = if justify_block {
        block_justify(ctx, box_id, style)
    } else {
        (AlignValue::Stretch, false)
    };
    let inline_auto =
        inline_style.is_auto_sizing() || matches!(inline_style, LengthPctAuto::Stretch);
    let block_fit = inline_auto
        && if justify_block
            && !matches!(
                justify,
                AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch
            )
        {
            true
        } else {
            fits_content(ctx, box_id, space)
        };
    let width_intrinsic = inline_style.is_intrinsic_size();
    let intrinsic_inline =
        (width_intrinsic || (inline_style.is_auto_sizing() && space.orthogonal) || block_fit)
            .then(|| ctx.measure_for_width(box_id, space, inline_style));
    let (mut content_inline, mut margin_inline_start, mut margin_inline_end) =
        if let Some(used) = space.used_inline {
            (
                used.max(0.0),
                edges.logical.margin.inline_start.unwrap_or(0.0),
                edges.logical.margin.inline_end.unwrap_or(0.0),
            )
        } else {
            let mut plan = resolve_inline(
                style,
                space,
                &edges,
                intrinsic_inline,
                mode,
                justify,
                justify_safe,
            );
            if justify_block
                && matches!(
                    justify,
                    AlignValue::Auto | AlignValue::Normal | AlignValue::Stretch
                )
            {
                align_in_parent(ctx, box_id, space, &edges, pb_inline, &mut plan);
            }
            (
                plan.content,
                plan.margin_inline_start,
                plan.margin_inline_end,
            )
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
        let min_h = block_bound(
            min_block_style,
            block_basis,
            stretch_basis,
            block_margins,
            space.stretch_collapses,
            pb_block,
            sizing,
        )
        .unwrap_or_else(|| min_block_style.calc_size_auto_limit(0.0, pb_block, sizing, block_basis))
        .max(0.0);
        let max_h = block_bound(
            max_block_style,
            block_basis,
            stretch_basis,
            block_margins,
            space.stretch_collapses,
            pb_block,
            sizing,
        )
        .unwrap_or_else(|| {
            max_block_style.calc_size_auto_limit(f32::INFINITY, pb_block, sizing, block_basis)
        })
        .max(min_h);
        // Limits on the height of a table cell do nothing.
        let (min_h, max_h) = if node.kind == BoxKind::TableCell {
            (0.0, f32::INFINITY)
        } else {
            (min_h, max_h)
        };
        let explicit = block_bound(
            block_style,
            block_basis,
            stretch_basis,
            block_margins,
            space.stretch_collapses,
            pb_block,
            sizing,
        )
        .map(|height| height.max(min_h).min(max_h));
        (min_h, max_h, explicit)
    };
    let block_auto = block_style.is_auto_sizing()
        || (block_style == LengthPctAuto::Stretch && explicit_content.is_none());
    let elem_named = |name: &str| {
        node_id
            .zip(ctx.doc)
            .and_then(|(id, doc)| doc.element(id).map(|el| (doc, el)))
            .is_some_and(|(doc, el)| &**doc.tag_name(el) == name)
    };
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
        && matches!(
            style.position,
            PositionKind::Static | PositionKind::Relative
        );
    let html_fill = is_html && space.quirks_mode && block_auto;
    let html_fill_content = (html_fill && space.used_block.is_none() && explicit_content.is_none())
        .then(|| {
            let basis = space
                .pct_block
                .or(space.fixed_block)
                .unwrap_or(space.available.block);
            let fill =
                (basis - margin_block_start_initial - margin_block_end_initial - pb_block).max(0.0);
            fill.max(min_h).min(max_h)
        });
    let fill_basis = (body_fill && space.used_block.is_none() && explicit_content.is_none())
        .then_some(space.available.block);
    let vertical = mode.is_vertical();
    let width_definite = space.used_inline.is_some()
        || width_intrinsic
        || bound_content(inline_style, Some(basis), pb_inline, style.box_sizing).is_some();
    let min_w = bound_content(min_inline_style, Some(basis), pb_inline, style.box_sizing)
        .unwrap_or(0.0)
        .max(0.0);
    let max_w = bound_content(max_inline_style, Some(basis), pb_inline, style.box_sizing)
        .unwrap_or(f32::INFINITY)
        .max(min_w);
    let mut ratio_derived_block = None;
    let mut inline_derived = false;
    if let Some(ratio) = style.aspect_ratio().filter(|r| r.is_finite() && *r > 0.0) {
        let border_box = ratio_border_box(style);
        if let Some(block_size) = explicit_content {
            if !width_definite {
                let mut derived = ratio_inline_from_block(
                    ratio, block_size, pb_inline, pb_block, vertical, border_box,
                );
                if min_inline_style.is_auto()
                    && matches!(overflow_inline, OverflowMode::Visible | OverflowMode::Clip)
                {
                    derived = derived.max(ctx.measure_intrinsic(box_id, space).min_content);
                }
                content_inline = derived.max(min_w).min(max_w).max(0.0);
                inline_derived = true;
            }
        } else {
            let inline_auto = matches!(
                inline_style,
                LengthPctAuto::Auto
                    | LengthPctAuto::Stretch
                    | LengthPctAuto::MinContent
                    | LengthPctAuto::MaxContent
                    | LengthPctAuto::FitContent
                    | LengthPctAuto::CalcSize { .. }
            );
            if inline_auto {
                let max_inline = if max_h.is_finite() {
                    ratio_inline_from_block(ratio, max_h, pb_inline, pb_block, vertical, border_box)
                } else {
                    f32::INFINITY
                };
                let min_inline = if min_h > 0.0 {
                    ratio_inline_from_block(ratio, min_h, pb_inline, pb_block, vertical, border_box)
                } else {
                    0.0
                };
                let clamped = content_inline.min(max_inline).max(min_inline);
                if clamped != content_inline {
                    content_inline = clamped;
                    inline_derived = true;
                }
            }
            let derived = ratio_block_from_inline(
                ratio,
                content_inline,
                pb_inline,
                pb_block,
                vertical,
                border_box,
            );
            ratio_derived_block = Some(derived);
            explicit_content = Some(derived.max(min_h).min(max_h).max(0.0));
        }
    }
    if inline_derived && space.used_inline.is_none() {
        let (start, end) = (
            edges.logical.margin.inline_start,
            edges.logical.margin.inline_end,
        );
        let free = basis - (content_inline + pb_inline) - start.unwrap_or(0.0) - end.unwrap_or(0.0);
        let (ms, me) = solve_logical_margins(start, end, free);
        margin_inline_start = ms;
        margin_inline_end = me;
    }
    let border_inline = content_inline + pb_inline;
    let multicol = style.is_multicol();
    let multicol_spec = crate::fc::multicol::column_spec(style, content_inline, multicol);
    let layout_inline = multicol_spec.map_or(content_inline, |spec| spec.width);
    let establishes = establishes_bfc_ctx(ctx, box_id, style, multicol)
        || space.is_new_bfc
        || is_root_element_box(ctx, box_id, node_id);
    let mut local_exclusions = ExclusionSpace::new();
    let exclusions: &mut ExclusionSpace = if establishes {
        &mut local_exclusions
    } else {
        parent_exclusions
    };
    let (content_origin_x, content_origin_y) = (border[3] + padding[3], border[0] + padding[0]);
    let look_through = if node.kind == BoxKind::AnonymousBlock {
        block_basis
    } else {
        None
    };
    // Percentages reach past every auto height, up to the space that the body fills.
    let quirks_body = (body_fill && space.used_block.is_none()).then(|| {
        (space.available.block - margin_block_start_initial - margin_block_end_initial - pb_block)
            .max(0.0)
    });
    let percent_content = if block_style.is_auto_basis_calc() {
        None
    } else {
        explicit_content.filter(|_| space.grown_box != Some(box_id))
    };
    let child_pct_block = if block_style.is_auto_basis_calc() {
        None
    } else {
        percent_basis(
            space,
            node.kind,
            percent_content.or(look_through),
            quirks_body,
        )
    };
    let margin = logical_to_physical_margins(
        LogicalMargins {
            inline_start: Some(margin_inline_start),
            inline_end: Some(margin_inline_end),
            block_start: Some(margin_block_start_initial),
            block_end: Some(margin_block_end_initial),
        },
        mode,
        cb_dir,
    );
    let stacking = ctx.creates_stacking_context(box_id);
    let (known_fragment, flow_start) = ctx.take_flow_start(box_id).unzip();
    let clips = clips_overflow_ctx(ctx, box_id, style);
    let fragment_id = known_fragment.unwrap_or_else(|| {
        ctx.fragments.alloc_fragment(finished_block_init(
            box_id,
            node_id,
            PhysicalRect::default(),
            padding,
            border,
            margin,
            style,
            stacking,
            clips,
        ))
    });
    if known_fragment.is_some() {
        ctx.fragments.clear_collapsed_margin(fragment_id);
        // What reads the block before it has its size must find what a new fragment has.
        // Sticky boxes in it take the size of their scroll container like that.
        if let Some(fragment) = ctx.fragments.get_mut(fragment_id) {
            fragment.border_rect = PhysicalRect::default();
        }
    }
    let collapse_top = !establishes
        && has_same_axis
        && edges.logical.border.block_start == 0.0
        && edges.logical.padding.block_start == 0.0;
    let collapse_bottom = !establishes
        && has_same_axis
        && edges.logical.border.block_end == 0.0
        && edges.logical.padding.block_end == 0.0;
    let (bfc_inline_offset, bfc_block_offset, bfc_container_inline) = if establishes {
        (0.0, 0.0, layout_inline)
    } else {
        // `edges` follow the parent's direction, and the offset runs from this box's own start,
        // which is the parent's inline end when the two directions differ.
        let (start_border, start_padding) = if box_dir == cb_dir {
            (
                edges.logical.border.inline_start,
                edges.logical.padding.inline_start,
            )
        } else {
            (
                edges.logical.border.inline_end,
                edges.logical.padding.inline_end,
            )
        };
        (
            space.bfc_inline_offset + start_border + start_padding,
            space.fragmentainer_offset
                + edges.logical.border.block_start
                + edges.logical.padding.block_start,
            if space.bfc_container_inline > 0.0 {
                space.bfc_container_inline
            } else {
                content_inline
            },
        )
    };
    let quirks_edges = space.quirks_mode && !ctx.doc.is_some_and(|doc| doc.is_terminal_mode());
    let quirks_container = quirks_edges && (is_body || node.kind == BoxKind::TableCell);
    let top_edge_quirky = quirks_container || space.top_strut.ignores_quirky;
    let walker_quirky = quirks_container || (collapse_top && space.top_strut.ignores_quirky);
    let mut collapsed_top = MarginStrut::default();
    collapsed_top.ignores_quirky = top_edge_quirky;
    append_start_margin(
        &mut collapsed_top,
        ctx.doc,
        node_id,
        margin_block_start_initial,
    );
    let mut pending = MarginStrut::default();
    pending.ignores_quirky = walker_quirky;
    let mut open_strut = if collapse_top {
        space.top_strut
    } else {
        MarginStrut::default()
    };
    open_strut.ignores_quirky |= walker_quirky;
    let oof_mark = ctx.oof_candidates.len();
    let provisional_block = explicit_content.unwrap_or(0.0);
    let provisional_phys = if vertical {
        PhysicalSize {
            width: provisional_block,
            height: layout_inline,
        }
    } else {
        PhysicalSize {
            width: layout_inline,
            height: provisional_block,
        }
    };
    let (reverse_x, reverse_y) = (reversed_x(mode, box_dir), reversed_y(mode, box_dir));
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
    let own_padding = physical_edges(padding).to_logical(mode, box_dir);
    let content_block_origin = edges.logical.border.block_start + own_padding.block_start;
    let column_block = match ctx.column_trial {
        Some(trial) if trial.box_id == box_id => {
            Some(trial.height).filter(|height| height.is_finite())
        }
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
    let last_child = ctx.fragments.last_child_of(fragment_id).flatten();
    ctx.columns_depth += u32::from(multicol_spec.is_some());
    let mut walker = Walker {
        marker: ctx.line_marker(box_id),
        trim_start: ask_start,
        trim_end: ask_end,
        start_receiver,
        end_receiver,
        ctx,
        exclusions,
        space,
        content_inline: layout_inline,
        content_phys: provisional_phys,
        span_inline: multicol_spec.map(|_| content_inline).or(space
            .span_inline
            .filter(|_| !establishes && !style.is_fixed_cb())),
        definite_content_block: percent_content.or(look_through).or(html_fill_content),
        child_pct_block,
        multicol_block: multicol_spec.and(column_block),
        mode,
        dir: box_dir,
        content_origin_x,
        content_origin_y,
        logical_padding: own_padding,
        border_start: LogicalPoint {
            inline: edges.logical.border.inline_start,
            block: edges.logical.border.block_start,
        },
        scroll_end,
        reverse_x,
        reverse_y,
        container_frag: fragment_id,
        last_child,
        cursor: 0.0,
        pending,
        column_start: 0.0,
        column_ended: false,
        collapse_top_open: collapse_top,
        collapse_bottom_allowed: collapse_bottom,
        collapsed_top,
        stretch_collapses: (collapse_top, collapse_bottom),
        quirk_pct_block: explicit_content
            .or(definite_basis(space, node.kind))
            .is_none(),
        pct_block_from_cell: node.kind == BoxKind::TableCell,
        open_strut,
        parent_margin_bottom: margin_block_end_initial,
        bfc_inline_offset,
        bfc_block_offset,
        bfc_container_inline,
        first_baseline: None,
        last_baseline: None,
        baseline_in_children: false,
        ink: PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: 0.0,
            height: 0.0,
        },
        max_x: 0.0,
        max_y: 0.0,
        min_x: 0.0,
        min_y: 0.0,
        has_solid_child: false,
        cleared_end: false,
        waiting: Vec::new(),
        skip_child: None,
        fieldset_content: if is_fieldset {
            crate::fc::fieldset::content_container(boxes, box_id)
        } else {
            None
        },
        fieldset_limit: max_h,
        prev_border_bottom: None,
        prev_gap: 0.0,
        moved_by_child: 0.0,
    };
    let legend_border_block = if vertical {
        if mode.starts_right() {
            border[1]
        } else {
            border[3]
        }
    } else {
        border[0]
    };
    let legend_inline_start = if vertical {
        border[0] + padding[0]
    } else {
        border[3] + padding[3]
    };
    let legend_layout = rendered_legend.and_then(|legend| {
        walker.lay_out_legend(legend, legend_border_block, explicit_content, max_h, mode)
    });
    let flow_ends = walker.walk(box_id, flow_start.flatten());
    walker.finish_marker();
    let Walker {
        ctx,
        exclusions,
        mut cursor,
        pending,
        first_baseline,
        last_baseline,
        baseline_in_children,
        ink,
        max_x,
        max_y,
        min_x,
        min_y,
        mut has_solid_child,
        collapse_top_open,
        cleared_end,
        collapse_bottom_allowed,
        mut collapsed_top,
        parent_margin_bottom,
        prev_gap,
        ..
    } = walker;
    ctx.columns_depth -= u32::from(multicol_spec.is_some());
    if ctx.boxes.has_ruby() && prev_gap > 0.0 {
        ctx.fragments.set_inline_bottom_gap(fragment_id, prev_gap);
    }
    let legend_inset = legend_layout.map_or(0.0, |legend| legend.inset);
    if let Some(legend) = legend_layout {
        legend.place(
            ctx,
            legend_border_block,
            legend_inline_start,
            content_inline,
            box_dir,
            mode,
        );
        ctx.fragments.append_child(fragment_id, legend.fragment);
        cursor += legend_inset;
        has_solid_child = true;
    }
    let mut pending = if quirks_edges && node.kind == BoxKind::TableCell {
        quirky_cell_end(ctx, boxes, box_id, layout_inline, mode, box_dir)
    } else {
        pending
    };
    let used_height_zero = explicit_content
        .unwrap_or(0.0)
        .max(min_h)
        .min(max_h)
        .max(0.0)
        <= 0.0;
    let self_collapsing_parent = !establishes
        && edges.logical.border.block_start == 0.0
        && edges.logical.padding.block_start == 0.0
        && edges.logical.border.block_end == 0.0
        && edges.logical.padding.block_end == 0.0
        && used_height_zero
        && cursor <= 0.0
        && !has_solid_child
        && !cleared_end
        && !matches!(
            style.display,
            DisplayMode::Table
                | DisplayMode::InlineTable
                | DisplayMode::Flex
                | DisplayMode::InlineFlex
                | DisplayMode::Grid
                | DisplayMode::InlineGrid
                | DisplayMode::InlineBlock
                | DisplayMode::FlowRoot
        );
    // Margins that went through all children join the ones at the top edge.
    if collapse_top_open && !self_collapsing_parent {
        collapsed_top.combine(std::mem::take(&mut pending));
    }
    let has_open_end = collapse_bottom_allowed && !cleared_end;
    let content_end = cursor.max(0.0);
    let is_within_limits = min_h <= content_end + 1e-4 && content_end <= max_h + 1e-4;
    let collapse_bottom_allowed =
        has_open_end && block_auto && explicit_content.is_none() && is_within_limits;
    let (auto_content, effective_margin_top, effective_margin_bottom) = if self_collapsing_parent {
        let mut combined = collapsed_top;
        combined.combine(pending);
        let before_end = combined;
        append_end_margin(&mut combined, ctx.doc, node_id, parent_margin_bottom);
        ctx.fragments
            .set_collapsed_margin(fragment_id, combined, before_end);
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
        let auto = if has_open_end {
            content_end
        } else {
            (cursor + pending.sum()).max(0.0)
        };
        (auto, top, bottom)
    };
    let auto_min = if style.has_size_containment() {
        style.contain_intrinsic_block(mode)
    } else if establishes {
        auto_content.max(exclusions.max_float_block_end())
    } else {
        auto_content
    };
    let ratio_auto_min = if min_block_style.is_auto_sizing()
        && matches!(style.overflow_y, OverflowMode::Visible | OverflowMode::Clip)
    {
        auto_min
    } else {
        0.0
    };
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
    let is_measured = multicol_spec.is_some()
        && style.column_fill() != ColumnFill::Balance
        && ctx
            .column_trial
            .is_some_and(|trial| trial.box_id != box_id && trial.height == f32::INFINITY);
    ctx.ignored_column_fill |= is_measured;
    let fill = if is_measured {
        ColumnFill::Balance
    } else {
        style.column_fill()
    };
    let columns = multicol_spec.map(|spec| {
        let (height, count) = crate::fc::multicol::layout_columns(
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
        (height, count as f32 * (spec.width + spec.gap) - spec.gap)
    });
    if let Some((height, _)) = columns {
        content_block = explicit_content.unwrap_or(height + legend_inset);
    }
    if let Some(fill) = html_fill_content {
        if explicit_content.is_none() && ratio_derived_block.is_none() {
            content_block = content_block.max(fill);
        }
    }
    if let Some(fill_basis) = fill_basis {
        if explicit_content.is_none() && ratio_derived_block.is_none() {
            let fill =
                (fill_basis - effective_margin_top - effective_margin_bottom - pb_block).max(0.0);
            content_block = content_block.max(fill);
        }
    }
    if space.used_block.is_none() {
        content_block =
            block_style.calc_size_auto(content_block, pb_block, block_sizing, block_basis);
    }
    content_block = content_block.max(min_h).min(max_h).max(0.0);
    let border_block = content_block + pb_block;
    let (rel_x, rel_y) = relative_offset(style, Some(basis), height_basis(space), style.direction);
    let border_phys = if vertical {
        PhysicalSize {
            width: border_block,
            height: border_inline,
        }
    } else {
        PhysicalSize {
            width: border_inline,
            height: border_block,
        }
    };
    let effective_logical_margins = LogicalMargins {
        inline_start: Some(margin_inline_start),
        inline_end: Some(margin_inline_end),
        block_start: Some(effective_margin_top),
        block_end: Some(effective_margin_bottom),
    };
    let effective_margin = logical_to_physical_margins(effective_logical_margins, mode, cb_dir);
    ctx.fragments.set_margin(fragment_id, effective_margin);
    let containing_phys = if space.writing_mode.is_vertical() {
        PhysicalSize {
            width: space.available.block,
            height: space.available.inline,
        }
    } else {
        PhysicalSize {
            width: space.available.inline,
            height: space.available.block,
        }
    };
    let mut border_rect = if is_root_box {
        let placed = logical_place(
            containing_phys,
            (0.0, 0.0),
            mode,
            cb_dir,
            margin_inline_start,
            effective_margin_top,
            border_inline,
            border_block,
        );
        PhysicalRect {
            x: placed.x + rel_x,
            y: placed.y + rel_y,
            width: placed.width,
            height: placed.height,
        }
    } else {
        PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: border_phys.width,
            height: border_phys.height,
        }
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
        let align_extent = auto_content.max(if establishes {
            exclusions.max_float_block_end()
        } else {
            0.0
        });
        align_content_shift(style, content_block - align_extent)
    };
    if align_shift != 0.0 {
        let (dx, dy) = physical_shift(align_shift, mode);
        shift_children(ctx, fragment_id, dx, dy);
        if let Some(legend) =
            legend_layout.and_then(|legend| ctx.fragments.get_mut(legend.fragment))
        {
            legend.border_rect.x -= dx;
            legend.border_rect.y -= dy;
        }
        border_rect.x += dx;
        border_rect.y += dy;
    }
    // Only now is the size known that these positions are converted with.
    resolve_static_positions(
        ctx.boxes,
        &mut ctx.oof_candidates[oof_mark..],
        align_shift,
        border_phys,
        mode,
        style.direction,
    );
    let border_local = PhysicalRect {
        x: 0.0,
        y: 0.0,
        width: border_phys.width,
        height: border_phys.height,
    };
    // A scroll container shows nothing outside of its box, wherever its content ends. What gets
    // out of it belongs to a containing block further up.
    let extents = match columns {
        Some((block, inline)) => {
            let room = if vertical {
                (content_block, content_inline)
            } else {
                (content_inline, content_block)
            };
            let (width, height) = if vertical {
                (block, inline.max(0.0))
            } else {
                (inline.max(0.0), block)
            };
            let mut area = PhysicalRect {
                x: content_origin_x,
                y: content_origin_y,
                width,
                height,
            };
            if reverse_x {
                area.x += room.0 - width;
            }
            if reverse_y {
                area.y += room.1 - height;
            }
            Extents::of_columns(
                ctx.fragments,
                fragment_id,
                area,
                scroll_end,
                (reverse_x, reverse_y),
            )
        }
        None => Extents {
            ink,
            max: (max_x, max_y),
            min: (min_x, min_y),
        },
    };
    let ink_overflow = if is_scroll_container(ctx, box_id, style) {
        border_local
    } else {
        union_rect(border_local, extents.ink)
    };
    let scroll_overflow = extents.scroll_size(border_local);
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
    ctx.fragments
        .set_scroll_overflow(fragment_id, scroll_overflow);
    if style.position == PositionKind::Sticky {
        record_sticky(
            ctx,
            box_id,
            fragment_id,
            style,
            PhysicalRect {
                x: 0.0,
                y: 0.0,
                width: content_inline,
                height: content_block,
            },
        );
    }
    let is_resumable = !vertical
        && multicol_spec.is_none()
        && rendered_legend.is_none()
        && align_shift == 0.0
        && exclusions.is_empty();
    if is_resumable && !ask_end {
        ctx.keep_flow(box_id, fragment_id, space, flow_ends);
    }
    ctx.last_block_is_solid = has_solid_child;
    if !ask_end && exclusions.ends_above(bfc_block_offset) {
        ctx.free_far_block_children(box_id, fragment_id, space, oof_mark);
    }
    fragment_id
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
pub(crate) fn record_sticky(
    ctx: &mut LayoutCtx<'_>,
    box_id: BoxId,
    fragment_id: FragmentId,
    style: &BoxStyle,
    fallback: PhysicalRect,
) {
    let cb_frag = ctx.ancestor_fragment(box_id);
    let cb_rect = cb_frag
        .and_then(|id| {
            ctx.fragments.get(id).map(|f| {
                let b = f.border(ctx.fragments);
                let p = f.padding_rect(ctx.fragments);
                PhysicalRect {
                    x: b.left,
                    y: b.top,
                    width: p.width,
                    height: p.height,
                }
            })
        })
        .unwrap_or(fallback);
    let scroll = ctx.scroll_container_fragment(box_id);
    crate::fc::replaced_oof::record_sticky_constraint_in(
        ctx,
        fragment_id,
        style,
        cb_rect,
        cb_frag,
        scroll,
    );
}

#[inline(never)]
fn resolve_static_positions(
    boxes: &BoxTree,
    candidates: &mut [OofCandidate],
    align_shift: f32,
    border_phys: PhysicalSize,
    mode: WritingMode,
    direction: Direction,
) {
    for candidate in candidates
        .iter_mut()
        .filter(|candidate| candidate.origin.is_none())
    {
        let OofStaticPosition {
            x: inline,
            y: block,
            ..
        } = candidate.static_pos;
        let point = LogicalPoint {
            inline,
            block: block + align_shift,
        };
        candidate.static_pos = OofStaticPosition::at_start(point, border_phys, mode, direction);
        if let Some(style) = boxes.style(candidate.box_id) {
            crate::fc::replaced_oof::align_static(&mut candidate.static_pos, style, mode);
        }
    }
}

pub(super) fn container_padding_rect(ctx: &LayoutCtx<'_>, frag: FragmentId) -> PhysicalRect {
    ctx.fragments
        .get(frag)
        .map(|f| {
            let b = f.border(ctx.fragments);
            let p = f.padding_rect(ctx.fragments);
            PhysicalRect {
                x: b.left,
                y: b.top,
                width: p.width,
                height: p.height,
            }
        })
        .unwrap_or_default()
}

pub(super) fn is_self_collapsing(
    style: &BoxStyle,
    parent_mode: WritingMode,
    border_rect: &PhysicalRect,
    edges: &ResolvedEdges,
) -> bool {
    let block_size = if parent_mode.is_vertical() {
        border_rect.width
    } else {
        border_rect.height
    };
    block_size <= 0.0
        && edges.logical.border.block_start == 0.0
        && edges.logical.border.block_end == 0.0
        && edges.logical.padding.block_start == 0.0
        && edges.logical.padding.block_end == 0.0
        && !matches!(
            style.display,
            DisplayMode::Table
                | DisplayMode::InlineTable
                | DisplayMode::TableRowGroup
                | DisplayMode::TableRow
                | DisplayMode::TableCell
        )
}

/// Height of the content box that `min-height` asks for, without percentages.
pub(super) fn least_content_height(style: &BoxStyle) -> f32 {
    let least = style.min_height().resolve(None).unwrap_or(0.0);
    let edges = match style.box_sizing {
        BoxSizing::ContentBox => 0.0,
        BoxSizing::BorderBox => {
            let padding = style
                .padding()
                .map(|value| value.resolve_or_zero(Some(0.0)).max(0.0));
            padding[0] + padding[2] + style.border[0].max(0.0) + style.border[2].max(0.0)
        }
    };
    (least - edges).max(0.0)
}

/// Whether a box scrolls and its height is a percentage of the block around it.
pub(super) fn is_percent_scroller(style: &BoxStyle) -> bool {
    let scrolls = |mode| matches!(mode, OverflowMode::Scroll | OverflowMode::Auto);
    !style.writing_mode.is_vertical()
        && style.height.has_percentage()
        && (scrolls(style.overflow_x) || scrolls(style.overflow_y))
}

pub(crate) fn establishes_bfc(style: &BoxStyle, multicol: bool) -> bool {
    if overflow_establishes_bfc(style.overflow_x) || overflow_establishes_bfc(style.overflow_y) {
        return true;
    }
    if multicol {
        return true;
    }
    if style.float != FloatSide::None {
        return true;
    }
    if matches!(style.position, PositionKind::Absolute | PositionKind::Fixed) {
        return true;
    }
    if style.has_contain_cb() || style.is_size_container() {
        return true;
    }
    if style.align_content() != AlignValue::Normal
        && style.align_content() != AlignValue::LastBaseline
    {
        return true;
    }
    matches!(style.display, DisplayMode::FlowRoot)
        || BoxKind::from_display(style.display).is_some_and(BoxKind::establishes_bfc)
}

fn body_overflow_propagates(ctx: &LayoutCtx<'_>, box_id: BoxId) -> bool {
    ctx.boxes
        .get(box_id)
        .is_some_and(|node| crate::fc::body_overflow_propagates(ctx, node))
}

pub(super) fn establishes_bfc_ctx(
    ctx: &LayoutCtx<'_>,
    box_id: BoxId,
    style: &BoxStyle,
    multicol: bool,
) -> bool {
    if body_overflow_propagates(ctx, box_id) {
        let mut effective = style.clone();
        effective.overflow_x = OverflowMode::Visible;
        effective.overflow_y = OverflowMode::Visible;
        return establishes_bfc(&effective, multicol);
    }
    establishes_bfc(style, multicol) || crate::fc::fieldset::is_fieldset(ctx, box_id)
}

fn clips_overflow_ctx(ctx: &LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle) -> bool {
    crate::fc::clips_own_overflow(ctx, box_id, style)
        || style.clips_paint_contain()
        || style.has_contain_cb()
}

// The overflow of the root and of the body can belong to the viewport. That scrolls over all of
// it, so nothing is cut at their boxes.
fn is_scroll_container(ctx: &LayoutCtx<'_>, box_id: BoxId, style: &BoxStyle) -> bool {
    let scrolls =
        overflow_establishes_bfc(style.overflow_x) && overflow_establishes_bfc(style.overflow_y);
    let node = ctx.boxes.get(box_id).and_then(|node| node.node_id);
    scrolls && !is_root_element_box(ctx, box_id, node) && !body_overflow_propagates(ctx, box_id)
}

fn is_root_element_box(
    ctx: &LayoutCtx<'_>,
    box_id: BoxId,
    node_id: Option<wave_dom::NodeId>,
) -> bool {
    if Some(box_id) == ctx.boxes.root() {
        return true;
    }
    let Some(doc) = ctx.doc else { return false };
    node_id
        .and_then(|id| doc.element(id))
        .is_some_and(|el| &**doc.tag_name(el) == "html")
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

pub(crate) fn root_effective_mode_dir(
    ctx: &LayoutCtx<'_>,
    root_box: BoxId,
    root_style: &BoxStyle,
) -> (WritingMode, Direction) {
    let mut mode = root_style.writing_mode;
    let mut dir = root_style.direction;
    let Some(root_node) = ctx.boxes.get(root_box) else {
        return (mode, dir);
    };
    let (Some(root_node_id), Some(doc)) = (root_node.node_id, ctx.doc) else {
        return (mode, dir);
    };
    if !doc
        .element(root_node_id)
        .is_some_and(|el| &**doc.tag_name(el) == "html")
    {
        return (mode, dir);
    }
    let Ok(Some(body_node_id)) = doc.query_selector(doc.root(), "body") else {
        return (mode, dir);
    };
    let mut stack = vec![root_box];
    let mut body_box = None;
    while let Some(id) = stack.pop() {
        let Some(node) = ctx.boxes.get(id) else {
            continue;
        };
        if node.node_id == Some(body_node_id) {
            body_box = Some(id);
            break;
        }
        stack.extend(ctx.boxes.children(id));
    }
    let Some(body_box) = body_box else {
        return (mode, dir);
    };
    let Some(body_node) = ctx.boxes.get(body_box) else {
        return (mode, dir);
    };
    let body_style = ctx.boxes.style_by_id(body_node.style_id);
    if body_style.display == DisplayMode::None || body_style.display == DisplayMode::Contents {
        return (mode, dir);
    }
    if root_style.is_size_container() || body_style.is_size_container() {
        return (mode, dir);
    }
    dir = body_style.direction;
    if !is_table_internal_display(body_style.display) {
        mode = body_style.writing_mode;
    }
    (mode, dir)
}

pub(super) fn place_fragment(ctx: &mut LayoutCtx<'_>, fragment_id: FragmentId, x: f32, y: f32) {
    let Some(fragment) = ctx.fragments.get(fragment_id) else {
        return;
    };
    let old = fragment.border_rect;
    let ink = fragment.ink_overflow(ctx.fragments);
    let local_ink = if ink == old {
        PhysicalRect {
            x: 0.0,
            y: 0.0,
            width: old.width,
            height: old.height,
        }
    } else {
        ink
    };
    if let Some(fragment) = ctx.fragments.get_mut(fragment_id) {
        fragment.border_rect.x = x;
        fragment.border_rect.y = y;
    }
    ctx.fragments.set_ink_overflow(fragment_id, local_ink);
}
