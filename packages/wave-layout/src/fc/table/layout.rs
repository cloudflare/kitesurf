// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Laying out a table into its grid, captions, and cells.

use super::fixed::{specified_px, width_is_definite};
use super::measure::{
    effective_table, stretches_between_insets, style_edges, table_is_flex_or_grid_item,
};
use super::model::{cell_column_visible, cell_visible, Collapsed};
use super::parts::{
    accumulate_overflow, allocate_column_fragments, allocate_empty_group_fragments,
    allocate_part_fragments, claim_cell_oof, claim_oof, part_rects, place_captions, record_sticky,
    table_padding_rect, PartTracks,
};
use super::run::{table_layout_space, vertical_table_style, CapPlan, Run, TableScratch};
use super::structure::collect_structure;
use super::tracks::{
    axis_positions, distribute_row_extra, row_positions, spanned_size, table_edges, track_spacing,
    visible_tracks,
};
use super::vertical_align::{
    apply_cell_vertical_align, cell_baseline, cell_content_height, row_table_baseline,
};
use super::{
    baseline_aligned, caption_extra, cell_block_edges, logical_slot_indices, margin_edges, pe,
    size, style_of, Ctx,
};
#[cfg(test)]
use super::{GIVE_UP_TRIALS, KEPT_TRIALS};
use crate::box_tree::BoxKind;
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::block::{cell_block_sizing, ratio_border_box, solve_auto_margins};
use crate::fc::replaced_oof::attach_in_tree_order;
use crate::fc::{box_border_size, content_box_size, rect, relative_offset, union_rect};
use crate::fragment::FragmentInit;
use crate::geometry::{
    LogicalRect, LogicalSize, PhysicalEdges, PhysicalRect, PhysicalSize, WritingMode,
};
use crate::style_extract::{
    BorderCollapse, BoxSizing, BoxStyle, DisplayMode, FloatSide, LengthPctAuto, PositionKind,
    TableLayoutMode, VerticalAlign,
};
use crate::{BoxId, FragmentId};

/// Lay out a table into its grid, captions, and cells.
#[rustfmt::skip]
#[cfg_attr(hotpath_wasm, hotpath::measure)]
pub fn layout_table(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace) -> FragmentId {
    let boxes = ctx.boxes;
    let doc = ctx.doc;
    let table_id = effective_table(boxes, box_id);
    let Some(table) = boxes.get(table_id) else { return ctx.layout_child(box_id, space, &mut ExclusionSpace::new()); };
    let raw_style = boxes.style_by_id(table.style_id);
    let content_sized = (space.content_sized == Some(box_id)).then_some(()).and_then(|()| {
        let mut sized = space.clone();
        sized.set_content_sized(Some(table_id));
        sized.content_sized_box(table_id, raw_style)
    });
    let (raw_style, space) = content_sized.as_deref().map_or((raw_style, space), |own| (&own.0, &own.1));
    let limited = ctx.own_limits(table_id, raw_style, space);
    let raw_style = limited.as_deref().unwrap_or(raw_style);
    let is_root = ctx.boxes.root() == Some(box_id) || table.parent.is_none() || table.node_id.and_then(|id| ctx.doc.and_then(|d| d.element(id).map(|el| (d, el)))).is_some_and(|(d, el)| &**d.tag_name(el) == "html");
    let (table_mode, table_dir) = if is_root {
        crate::fc::block::root_effective_mode_dir(ctx, box_id, raw_style)
    } else {
        (raw_style.writing_mode, raw_style.direction)
    };
    let owned_style;
    let style = if table_mode.is_vertical() {
        let mut s = vertical_table_style(raw_style, table_mode, table_dir);
        s.writing_mode = table_mode;
        s.direction = table_dir;
        owned_style = s;
        &owned_style
    } else if table_mode != raw_style.writing_mode || table_dir != raw_style.direction {
        let mut s = raw_style.clone();
        s.writing_mode = table_mode;
        s.direction = table_dir;
        owned_style = s;
        &owned_style
    } else {
        raw_style
    };
    let vertical = table_mode.is_vertical();
    let original_space = space;
    let owned_space = table_layout_space(original_space, table_mode, table_dir);
    let space = &owned_space;
    let is_item = table_is_flex_or_grid_item(boxes, box_id) || stretches_between_insets(style);
    let imposed_width = space.used_inline.filter(|_| {
        matches!(style.width, LengthPctAuto::Percent(_) | LengthPctAuto::Calc { .. }) || is_item
    });
    let definite_width = imposed_width.is_some() || width_is_definite(style.width);
    let fixed_layout = style.table_layout() == TableLayoutMode::Fixed && definite_width;
    let st = collect_structure(boxes, doc, table_id, fixed_layout);
    let collapse = style.border_collapse() == BorderCollapse::Collapse;
    let collapsed = collapse.then(|| Collapsed::build(boxes, doc, table_id, &st));
    let mut run = Run { ctx, boxes, space, table_mode, table_dir, percent_basis: 0.0, exclusions: ExclusionSpace::new() };
    let TableScratch {
        mut probe_heights,
        mut definite,
        mut rows,
        mut row_definite,
        mut row_percent,
    } = run.ctx.take_table_scratch();
    let basis = run.basis();
    let (border, padding, sx, sy) = table_edges(style, collapsed.as_ref(), basis);
    let bp = border[1] + border[3] + padding[1] + padding[3];
    let pb_block = border[0] + border[2] + padding[0] + padding[2];
    let used_block = space.used_block.filter(|_| {
        matches!(style.height, LengthPctAuto::Percent(_) | LengthPctAuto::Calc { .. }) || is_item
    });
    // The parent already applied percentage limits to the height it imposed.
    let own_limit = |value: LengthPctAuto| if used_block.is_some() && value.has_percentage() { LengthPctAuto::Auto } else { value };
    let min_h = own_limit(style.min_height()).resolve(space.pct_block).filter(|v| v.is_finite()).map(|v| box_border_size(style, v.max(0.0), pb_block)).unwrap_or(pb_block).max(pb_block);
    let max_h = own_limit(style.max_height()).resolve(space.pct_block).filter(|v| v.is_finite()).map(|v| box_border_size(style, v.max(0.0), pb_block)).unwrap_or(f32::INFINITY).max(min_h);
    let block_basis = match used_block {
        Some(used) => Some(used.max(0.0)),
        None => style.height.resolve(space.pct_block).filter(|v| v.is_finite()),
    };
    // The parent took the borders of the style off, which collapsed ones differ from.
    let imposed_edges = if collapse && is_item { style_edges(style, basis) } else { [bp, pb_block] };
    // It sizes the box with its captions, unless it passes on a height that the table asked for.
    let holds_captions = is_item && used_block.is_some_and(|used| {
        let own = style.height.resolve(space.pct_block).map(|v| box_border_size(style, v.max(0.0), imposed_edges[1]));
        let is = |limit: f32| (used.max(0.0) + imposed_edges[1] - limit).abs() < 0.01;
        !own.is_some_and(is) && !is(max_h)
    });
    let explicit_border_h = match used_block {
        Some(used) => Some((used.max(0.0) + imposed_edges[1]).max(min_h).min(max_h)),
        None => block_basis.map(|v| box_border_size(style, v.max(0.0), pb_block)).map(|v| v.max(min_h).min(max_h)),
    };
    let avail = space.fixed_inline.unwrap_or(space.available.inline).max(0.0);
    let probe_cols = run.columns(&st, collapsed.as_ref(), sx, table_id, fixed_layout);
    let spacing = track_spacing(sx, visible_tracks(&st.collapsed_cols, st.cols));
    let grid_min = probe_cols.min_sum() + spacing;
    let grid_max_probe = probe_cols.max_sum() + spacing;
    let mut caption_min = 0.0f32;
    let mut caption_max = 0.0f32;
    for caption in st.top_caps.iter().chain(&st.bottom_caps) {
        let m = run.ctx.measure_intrinsic(*caption, space);
        let Some(cs) = style_of(boxes, *caption) else { continue };
        let extra = caption_extra(cs, basis, vertical);
        caption_min = caption_min.max(m.min_content.max(0.0) + extra);
        caption_max = caption_max.max(m.max_content.max(0.0) + extra);
    }
    let caption_cap = if st.cells.is_empty() { caption_max } else { caption_min };
    let min_b = ((if fixed_layout { 0.0 } else { grid_min }) + bp).max(caption_min);
    let max_b = (grid_max_probe + bp).max(caption_cap).max(min_b);
    let absolute = matches!(style.position, PositionKind::Absolute | PositionKind::Fixed);
    let is_float = matches!(style.float, FloatSide::Left | FloatSide::Right) && !absolute;
    let width = match imposed_width {
        Some(used) => (used.max(0.0) + imposed_edges[0]).max(min_b),
        None => match style.width.resolve(Some(basis)) {
            Some(w) => box_border_size(style, w.max(0.0), bp).max(min_b),
            // The room of a table that is not a block in the flow already excludes its margins.
            None if absolute || is_float || style.display == DisplayMode::InlineTable => max_b.min(avail).max(min_b),
            None => {
                let margin = |side: usize| style.margin[side].resolve(Some(basis)).unwrap_or(0.0);
                max_b.min(avail - margin(1) - margin(3)).max(min_b)
            }
        },
    };
    let min_w = style.min_width().resolve(Some(basis)).map(|v| box_border_size(style, v.max(0.0), bp)).unwrap_or(bp).max(bp);
    let max_w = style.max_width().resolve(Some(basis)).map(|v| box_border_size(style, v.max(0.0), bp)).unwrap_or(f32::INFINITY).max(min_w);
    let border_box_width = width.max(min_w).min(max_w.max(min_b)).max(bp);
    let content_width = (border_box_width - bp).max(0.0);
    let grid_avail = (content_width - spacing).max(0.0);
    let widths = if fixed_layout {
        run.fixed(&st, collapsed.as_ref(), grid_avail, content_width, basis, sx)
    } else {
        probe_cols.widths(grid_avail)
    };
    let border_box_width = if fixed_layout {
        let fixed_sum: f32 = widths.iter().sum();
        border_box_width.max(fixed_sum + spacing + bp)
    } else {
        border_box_width
    };
    let mut margin = margin_edges(style.margin, basis);
    if space.used_inline.is_none() && !absolute && !is_float {
        let left_m = style.margin[3].resolve(Some(basis));
        let right_m = style.margin[1].resolve(Some(basis));
        if left_m.is_none() || right_m.is_none() {
            let free = avail - border_box_width - left_m.unwrap_or(0.0) - right_m.unwrap_or(0.0);
            let (ml, mr) = solve_auto_margins(left_m, right_m, free, style.direction);
            margin[3] = ml;
            margin[1] = mr;
        }
    }
    let r0 = rect(0.0, 0.0, border_box_width, 0.0);
    let clips = crate::fc::clips_own_overflow(run.ctx, table_id, style) || style.clips_paint_contain();
    let has_captions = !st.top_caps.is_empty() || !st.bottom_caps.is_empty();
    let mut table_init = FragmentInit::new(table_id, table.node_id, r0)
        .margin(pe(margin))
        .z_index(style.z_index())
        .stacking_context(run.ctx.creates_stacking_context(table_id))
        .positioned(style.position != PositionKind::Static)
        .float(is_float)
        .clips_overflow(clips && !has_captions);
    if !has_captions {
        table_init = table_init.padding(pe(padding)).border(pe(border));
    }
    let table_frag = run.ctx.fragments.alloc_fragment(table_init);
    run.ctx.fragments.set_visibility_hidden(table_frag, style.visibility_hidden());
    run.ctx.fragments.set_pointer_events_none(table_frag, style.pointer_events_none());
    let (left, top_inset) = (border[3] + padding[3], border[0] + padding[0]);
    let (_, _, block_start, block_end) = logical_slot_indices(table_mode, table_dir);
    let total = |caps: &[CapPlan]| caps.iter().map(|c| c.margin[block_start] + c.height + c.margin[block_end]).sum::<f32>();
    run.percent_basis = border_box_width;
    let table_block = explicit_border_h.map(|height| (height - pb_block).max(0.0));
    let mut top_caps = run.plan_captions(&st.top_caps, border_box_width, (content_width, table_block));
    run.layout_captions(&mut top_caps, 0.0);
    let top_total = total(&top_caps);
    let mut bottom_caps = run.plan_captions(&st.bottom_caps, border_box_width, (content_width, table_block));
    run.layout_captions(&mut bottom_caps, 0.0);
    let bottom_total = total(&bottom_caps);
    let caption_part = if holds_captions { top_total + bottom_total } else { 0.0 };
    let explicit_border_h = explicit_border_h.map(|height| (height - caption_part).max(0.0));
    let table_block = explicit_border_h.map(|height| (height - pb_block).max(0.0));
    let grid_border_top = top_total;
    let grid_top = grid_border_top + top_inset;
    let grid_x = left + sx;
    let offsets = run.row_offsets(&st, style, table_block);
    run.percent_basis = content_width;
    let mut laid = run.plan_cells(&st, collapsed.as_ref(), &widths, sx);
    let col_x = axis_positions(&widths, &st.collapsed_cols, grid_x, sx, |_| false).0;
    let mut row_cells: Vec<Vec<usize>> = vec![Vec::new(); st.rows.len()];
    for (idx, lc) in laid.iter().enumerate() {
        if lc.cell.row < row_cells.len() { row_cells[lc.cell.row].push(idx); }
    }
    probe_heights.resize(st.rows.len(), 0.0);
    for (i, &(rid, _)) in st.rows.iter().enumerate() {
        let h = rid.and_then(|id| style_of(boxes, id)).and_then(|s| specified_px(s.height));
        probe_heights[i] = h.unwrap_or(0.0).max(0.0);
    }
    definite.resize(st.rows.len(), false);
    run.apply_group_heights(&st, &mut probe_heights, &mut definite, sy, block_basis);
    let mut probe_y = grid_top + sy;
    for row_idx in 0..st.rows.len() {
        let (_, oy) = offsets.get(row_idx).copied().unwrap_or((0.0, 0.0));
        for &idx in &row_cells[row_idx] {
            let cell = laid[idx].cell;
            if !cell_visible(&st, &cell) {
                laid[idx].natural = 0.0;
                continue;
            }
            let abs_y = space.abs_block_y + probe_y + oy;
            let (raw, content, line) = if vertical {
                let p = laid[idx].padding;
                let b = laid[idx].border;
                let content_h = (laid[idx].width - p[0] - p[2] - b[0] - b[2]).max(0.0);
                let mut child = run.cell_space(cell.box_id, 0.0, content_h, true, false);
                child.set_border_override(Some(laid[idx].border));
                child.abs_block_y = abs_y;
                let width = run.probe_cell_width(cell.box_id, &child);
                (width, width, None)
            } else {
                let (raw, content, line, trial) = run.probe_leaf(cell.box_id, laid[idx].width, laid[idx].padding, laid[idx].border, abs_y, !style.height.is_auto() && explicit_border_h.is_some());
                laid[idx].trial = trial;
                laid[idx].trial_y = abs_y;
                (raw, content, line)
            };
            let natural = raw.max(0.0);
            laid[idx].natural = natural;
            laid[idx].content = content.max(0.0);
            laid[idx].line = line;
            if cell.row_span == 1 { probe_heights[row_idx] = probe_heights[row_idx].max(natural); }
        }
        probe_y += probe_heights[row_idx] + sy;
    }
    rows.resize(st.rows.len(), 0.0);
    row_definite.resize(st.rows.len(), false);
    // The shares of the table that rows ask for, which are given out once all rows have a height.
    row_percent.resize(st.rows.len(), 0.0);
    for (i, &(rid, _)) in st.rows.iter().enumerate() {
        if st.collapsed_rows.get(i).copied().unwrap_or(false) { continue; }
        let height = rid.and_then(|id| style_of(boxes, id)).map_or(LengthPctAuto::Auto, |s| s.height);
        if let LengthPctAuto::Percent(percent) = height {
            row_percent[i] = percent.max(0.0);
        } else if let Some(h) = height.resolve(block_basis).filter(|v| v.is_finite()) {
            rows[i] = rows[i].max(h.max(0.0));
            row_definite[i] = true;
        }
    }
    for cell in laid.iter().filter(|c| c.cell.row_span == 1) {
        if cell.cell.row >= rows.len() { continue; }
        rows[cell.cell.row] = rows[cell.cell.row].max(cell.natural);
        let Some(cs) = style_of(boxes, cell.cell.box_id) else { continue };
        let block_style = if vertical { cs.width } else { cs.height };
        if let LengthPctAuto::Percent(percent) = block_style {
            let slot = &mut row_percent[cell.cell.row];
            *slot = slot.max(percent);
            continue;
        }
        let Some(h) = block_style.resolve(block_basis).filter(|v| v.is_finite()) else { continue };
        let inset = if vertical {
            cell.padding[1] + cell.padding[3] + cell.border[1] + cell.border[3]
        } else {
            cell.padding[0] + cell.padding[2] + cell.border[0] + cell.border[2]
        };
        // Quirks mode counts the padding and border of a cell in its height.
        let border_box = if space.quirks_mode { h.max(inset) } else { box_border_size(cs, h.max(0.0), inset) };
        rows[cell.cell.row] = rows[cell.cell.row].max(border_box);
        row_definite[cell.cell.row] = true;
    }
    run.fit_baselines(&st, &mut laid, &row_cells, &mut rows);
    for cell in laid.iter().filter(|c| c.cell.row_span > 1) {
        let (row, end) = (cell.cell.row, (cell.cell.row + cell.cell.row_span).min(rows.len()));
        if row >= end { continue; }
        let spanned = rows[row..end].iter().sum::<f32>() + sy * (end - row - 1) as f32;
        if cell.natural <= spanned { continue; }
        distribute_row_extra(&mut rows[row..end], &row_definite[row..end], cell.natural - spanned);
    }
    run.apply_group_heights(&st, &mut rows, &mut row_definite, sy, block_basis);
    for i in 0..st.rows.len() {
        if st.collapsed_rows.get(i).copied().unwrap_or(false) {
            rows[i] = 0.0;
            row_definite[i] = true;
        }
    }
    let base_grid_border = pb_block + if st.rows.is_empty() { 0.0 } else { row_positions(&st, &rows, 0.0, sy).1 + 2.0 * sy };
    let desired_grid = explicit_border_h.unwrap_or(base_grid_border);
    // A height or a maximum height never makes a table shorter than its rows.
    let target_grid_border = desired_grid.max(min_h).min(max_h.max(min_h)).max(base_grid_border);
    if target_grid_border > base_grid_border + 1e-4 && !rows.is_empty() {
        let mut extra = target_grid_border - base_grid_border;
        if explicit_border_h.is_some() {
            let share_basis = target_grid_border - pb_block - 2.0 * sy;
            let missing: Vec<f32> = rows.iter().zip(&row_percent).map(|(row, percent)| (percent * share_basis - row).max(0.0)).collect();
            let asked: f32 = missing.iter().sum();
            if asked > 0.0 {
                let given = asked.min(extra);
                for (row, missing) in rows.iter_mut().zip(&missing) { *row += missing * given / asked; }
                extra -= given;
            }
            // A row that asks for a share stays out of the rest, even when its content is higher.
            for (definite, percent) in row_definite.iter_mut().zip(&row_percent) { *definite |= *percent > 0.0; }
        }
        distribute_row_extra(&mut rows, &row_definite, extra);
        for slot in &mut row_definite { *slot = true; }
    }
    for i in 0..st.rows.len() {
        if st.collapsed_rows.get(i).copied().unwrap_or(false) { rows[i] = 0.0; }
    }
    let grid_border_h = target_grid_border;
    let row_y_positions = row_positions(&st, &rows, grid_top + sy, sy).0;
    let grid_border_bottom = grid_border_top + grid_border_h;
    let height = grid_border_bottom + bottom_total;
    // The rects of the parts count from the table box, which includes the captions.
    let phys_table_size = LogicalSize { inline: border_box_width, block: height }.to_physical(table_mode);
    let grid_rect = LogicalRect {
        origin: crate::geometry::LogicalPoint { inline: 0.0, block: top_total },
        size: LogicalSize { inline: border_box_width, block: grid_border_h },
    }
    .to_physical(phys_table_size, table_mode, table_dir);
    let grid_origin = (grid_rect.x, grid_rect.y);
    let mut cell_heights = vec![0.0f32; laid.len()];
    let mut cell_base_y = vec![0.0f32; laid.len()];
    let mut cell_rects = vec![rect(0.0, 0.0, 0.0, 0.0); laid.len()];
    for idx in 0..laid.len() {
        let cell = laid[idx].cell;
        let (ox, oy) = offsets.get(cell.row).copied().unwrap_or((0.0, 0.0));
        let x = col_x.get(cell.col).copied().unwrap_or(grid_x) + ox;
        let y = row_y_positions.get(cell.row).copied().unwrap_or(grid_top + sy) + oy;
        if !cell_visible(&st, &cell) {
            let row_collapsed = st.collapsed_rows.get(cell.row).copied().unwrap_or(false);
            let col_collapsed = !cell_column_visible(&st, &cell);
            let spanned = spanned_size(&rows, &st.collapsed_rows, cell.row, cell.row_span, sy);
            let w = if col_collapsed { 0.0 } else { laid[idx].width };
            let h = if row_collapsed { 0.0 } else { spanned };
            cell_heights[idx] = h;
            let logical = LogicalRect {
                origin: crate::geometry::LogicalPoint { inline: x, block: y },
                size: LogicalSize { inline: w, block: h },
            };
            let physical = logical.to_physical(phys_table_size, table_mode, table_dir);
            cell_base_y[idx] = physical.y;
            cell_rects[idx] = physical;
            continue;
        }
        let cs = style_of(boxes, cell.box_id);
        let row_def = row_definite.get(cell.row).copied().unwrap_or(false);
        let explicit_h = cs.is_some_and(|s| if vertical { !s.width.is_auto() } else { !s.height.is_auto() });
        let spanned = spanned_size(&rows, &st.collapsed_rows, cell.row, cell.row_span, sy);
        let h = if row_def || !explicit_h || definite_width { spanned.max(laid[idx].natural) } else { laid[idx].natural };
        cell_heights[idx] = h;
        let row_style = st.rows.get(cell.row).and_then(|row| row.0).and_then(|id| style_of(boxes, id));
        let row_block = row_style.and_then(|s| specified_px(s.height));
        let (rel_x, rel_y) = cs.map_or((0.0, 0.0), |s| relative_offset(s, Some(laid[idx].width), row_block, s.direction));
        let logical = LogicalRect {
            origin: crate::geometry::LogicalPoint { inline: x + rel_x, block: y + rel_y },
            size: LogicalSize { inline: laid[idx].width, block: h },
        };
        let physical = logical.to_physical(phys_table_size, table_mode, table_dir);
        cell_base_y[idx] = physical.y;
        cell_rects[idx] = physical;
    }
    // A trial stays the layout of its cell only while the trials before it stay too: giving one up
    // frees what was laid out since its mark, which is the ones after it. Nothing is placed yet.
    let mut staying = true;
    #[cfg(test)]
    if GIVE_UP_TRIALS.with(|flag| flag.get()) { staying = false; }
    let mut dropped: Vec<usize> = Vec::new();
    for cells in &row_cells {
        for &idx in cells {
            let Some(trial) = laid[idx].trial else { continue };
            let cell = laid[idx].cell;
            let own_block = style_of(boxes, cell.box_id).map_or(LengthPctAuto::Auto, |s| if vertical { s.width } else { s.height });
            let definite = own_block.resolve(block_basis).is_some() || !style.height.is_auto() && explicit_border_h.is_some();
            let h = cell_heights[idx];
            // Which lines a cell keeps depends on where it is, unless it is far from the viewport.
            let final_y = space.abs_block_y + cell_base_y[idx];
            let same_lines = (laid[idx].trial_y - final_y).abs() < 0.01
                || !space.keeps_inline_block(laid[idx].trial_y, h) && !space.keeps_inline_block(final_y, h);
            staying = staying && !vertical && !definite && !space.pct_block_from_cell && !run.needs_normalize(cell.box_id)
                && trial.left == 0 && same_lines && run.ctx.can_settle(trial, true);
            if !staying { dropped.push(idx); }
        }
    }
    if let Some(&first) = dropped.first() {
        if let Some(trial) = laid[first].trial.take() { run.ctx.give_up(trial); }
        for &idx in &dropped[1..] {
            if laid[idx].trial.take().is_some() { run.ctx.fragments.release(); }
        }
    }
    let mut b_ink = rect(0.0, 0.0, grid_rect.width, 0.0);
    let (mut b_max_x, mut b_max_y) = (grid_rect.width, 0.0);
    let grid_frag = if has_captions {
        let frag = run.ctx.fragments.alloc_fragment(
            FragmentInit::new(table_id, None, grid_rect)
                .padding(pe(padding))
                .border(pe(border))
                .clips_overflow(clips),
        );
        run.ctx.fragments.append_child(table_frag, frag);
        frag
    } else {
        table_frag
    };
    let mut grid_last: Option<FragmentId> = None;
    allocate_column_fragments(
        run.ctx, boxes, &st, grid_frag, &mut grid_last, &widths, &col_x, &rows, grid_top, grid_origin, sy,
        phys_table_size, table_mode, table_dir,
    );
    let inline_end = col_x.iter().zip(&widths).enumerate()
        .filter(|(i, _)| !st.collapsed_cols.get(*i).copied().unwrap_or(false))
        .map(|(_, (x, w))| x + w).fold(grid_x, f32::max);
    let block: Vec<_> = row_y_positions.iter().zip(&rows).map(|(&y, &h)| (y, y + h)).collect();
    let (row_rects, group_rects) = part_rects(boxes, &st, &PartTracks {
        inline: (grid_x, inline_end),
        block: &block,
        offsets: &offsets,
        basis: (specified_px(style.width), table_block),
        relative_dir: style.direction,
        table: phys_table_size,
        mode: table_mode,
        dir: table_dir,
    });
    let parts = allocate_part_fragments(run.ctx, boxes, &st, grid_frag, &mut grid_last, row_rects, group_rects, grid_origin);
    allocate_empty_group_fragments(
        run.ctx, boxes, &st, grid_frag, &mut grid_last, grid_x, inline_end, grid_origin, grid_top, &block,
        phys_table_size, table_mode, table_dir,
    );
    let mut table_baseline: Option<f32> = None;
    // Every positioned row and group puts its boxes in this one table fragment, so ordering
    // them per row would scan all the other rows once for each.
    let mut claimed = Vec::new();
    let mut row_idx = 0;
    while row_idx < st.rows.len() {
        let gid = st.rows[row_idx].1;
        let mut end = row_idx + 1;
        while end < st.rows.len() && st.rows[end].1 == gid { end += 1; }
        let group_oof_mark = run.ctx.oof_candidates.len();
        for r in row_idx..end {
            let row_oof_mark = run.ctx.oof_candidates.len();
            let row_frag = parts.row_frags[r];
            let mut row_last: Option<FragmentId> = None;
            let row_origin = parts.row_origins[r];
            let mut row_baseline = 0.0f32;
            let mut has_baseline = false;
            for &idx in &row_cells[r] {
                let cell = laid[idx].cell;
                let visible = cell_visible(&st, &cell);
                let w = laid[idx].width;
                let h = cell_heights[idx];
                let cr = cell_rects[idx];
                let cell_mode = style_of(boxes, cell.box_id).map_or(table_mode, |s| s.writing_mode);
                let cell_dir = style_of(boxes, cell.box_id).map_or(table_dir, |s| s.direction);
                let cell_pb = cell_block_edges(laid[idx].padding, laid[idx].border, cell_mode, cell_dir);
                let cell_content_h = (h - cell_pb).max(0.0);
                // Percentages in a cell need a height on the table or on that cell. One on its row
                // does not count.
                let cell_style = style_of(boxes, cell.box_id);
                let own_block = cell_style.map_or(LengthPctAuto::Auto, |s| if vertical { s.width } else { s.height });
                let has_own_block = own_block.resolve(block_basis).is_some();
                let own_content_h = specified_px(own_block).map(|v| {
                    let inset = if vertical {
                        laid[idx].padding[1] + laid[idx].padding[3] + laid[idx].border[1] + laid[idx].border[3]
                    } else {
                        laid[idx].padding[0] + laid[idx].padding[2] + laid[idx].border[0] + laid[idx].border[2]
                    };
                    let sizing = cell_style.map_or(BoxSizing::ContentBox, |s| cell_block_sizing(BoxKind::TableCell, s, space));
                    content_box_size(v, inset, sizing)
                });
                let definite = has_own_block || !style.height.is_auto() && explicit_border_h.is_some();
                let mut child = if vertical {
                    let p = laid[idx].padding;
                    let b = laid[idx].border;
                    let content_w = (cr.width - p[1] - p[3] - b[1] - b[3]).max(0.0);
                    let content_h = (cr.height - p[0] - p[2] - b[0] - b[2]).max(0.0);
                    run.cell_space(cell.box_id, content_w, content_h, true, true)
                } else {
                    run.leaf_space(cell.box_id, w, laid[idx].padding, laid[idx].border)
                };
                child.set_border_override(Some(laid[idx].border));
                child.abs_block_y = space.abs_block_y + cell_base_y[idx];
                if !vertical {
                    child.pct_block = definite.then_some(cell_content_h);
                    child.set_replaced_block(own_content_h);
                    child.fixed_block = None;
                    child.definite_block = definite;
                    child.pct_block_from_cell = definite;
                }
                let cell_oof_mark = run.ctx.oof_candidates.len();
                let frag = match laid[idx].trial.take() {
                    // Only the final space says whether a far cell can lay its children out again.
                    Some(trial) => {
                        #[cfg(test)]
                        KEPT_TRIALS.with(|count| count.set(count.get() + 1));
                        run.ctx.fragments.release();
                        run.ctx.free_far_block_children(cell.box_id, trial.fragment, &child, cell_oof_mark);
                        trial.fragment
                    }
                    None => run.layout_cell(cell.box_id, &child),
                };
                if !visible {
                    run.ctx.fragments.set_visibility_hidden(frag, true);
                }
                laid[idx].frag = Some(frag);
                if definite && !vertical && own_block.is_auto() {
                    // Boxes with a percentage height can be lower than their content was.
                    let height = run.ctx.fragments.get(frag).map_or(f32::INFINITY, |f| f.border_rect.height);
                    laid[idx].natural = laid[idx].natural.min(height);
                }
                let target = rect(cr.x - row_origin.0, cr.y - row_origin.1, cr.width, cr.height);
                crate::fc::flex::helpers::place_fragment(run.ctx, frag, target, pe(laid[idx].padding), pe(laid[idx].border), pe([0.0; 4]));
                let cell_style = style_of(boxes, cell.box_id);
                let cell_is_cb = cell_style.is_some_and(|s| s.is_abs_cb())
                    && run.ctx.boxes.split_block_node(cell.box_id).is_none();
                if cell_is_cb && cell_oof_mark < run.ctx.oof_candidates.len() {
                    let border = laid[idx].border;
                    let area = rect(border[3], border[0], (cr.width - border[1] - border[3]).max(0.0), (cr.height - border[0] - border[2]).max(0.0));
                    claim_cell_oof(&mut run, cell.box_id, cell_oof_mark, frag, area, space);
                }
                let va = style_of(boxes, cell.box_id).map_or(VerticalAlign::Baseline, |s| s.vertical_align);
                let has_line = run.ctx.fragments.get(frag).and_then(|f| f.first_baseline()).is_some();
                // An empty cell has no baseline.
                let is_empty = !has_line && laid[idx].content <= cell_pb + 1e-4;
                if visible && baseline_aligned(va) && !is_empty {
                    let baseline = cell_baseline(
                        run.ctx.fragments, frag, laid[idx].content, laid[idx].padding, laid[idx].border,
                        cell_mode, cell_dir,
                    );
                    row_baseline = row_baseline.max(baseline);
                    has_baseline = true;
                }
                let parent = row_frag.unwrap_or(grid_frag);
                let tail = if row_frag.is_some() { &mut row_last } else { &mut grid_last };
                *tail = run.ctx.fragments.append_child_after(parent, *tail, frag);
                if visible {
                    accumulate_overflow(run.ctx, frag, cr.x - grid_origin.0, cr.y - grid_origin.1, &mut b_ink, &mut b_max_x, &mut b_max_y);
                }
            }
            if table_baseline.is_none() {
                let row_y = row_y_positions.get(r).copied().unwrap_or(grid_top + sy);
                let row_h = rows.get(r).copied().unwrap_or(0.0);
                table_baseline = row_table_baseline(
                    &row_cells[r], &laid, &cell_rects, &st, row_y, row_h,
                    has_baseline.then_some(row_baseline),
                    phys_table_size, table_mode, table_dir,
                );
            }
            for &idx in &row_cells[r] {
                let Some(frag) = laid[idx].frag else { continue };
                let cell = laid[idx].cell;
                let h = cell_heights[idx];
                let cell_mode = style_of(boxes, cell.box_id).map_or(table_mode, |s| s.writing_mode);
                let cell_dir = style_of(boxes, cell.box_id).map_or(table_dir, |s| s.direction);
                let cell_pb = cell_block_edges(laid[idx].padding, laid[idx].border, cell_mode, cell_dir);
                let cell_content_h = (h - cell_pb).max(0.0);
                let va = style_of(boxes, cell.box_id).map_or(VerticalAlign::Baseline, |s| s.vertical_align);
                let content = cell_content_height(run.ctx, boxes, frag, laid[idx].natural - cell_pb, cell_mode);
                let baseline = cell_baseline(
                    run.ctx.fragments, frag, laid[idx].content, laid[idx].padding, laid[idx].border,
                    cell_mode, cell_dir,
                );
                apply_cell_vertical_align(run.ctx, boxes, frag, va, cell_content_h, content, row_baseline, baseline, cell_mode);
            }
            let row_style = st.rows[r].0.and_then(|id| style_of(boxes, id));
            // A sticky row or group moves its own box, which carries the cells inside it.
            if let (Some(id), Some(frag), Some(rs)) = (st.rows[r].0, parts.row_frags[r], row_style.filter(|s| s.position == PositionKind::Sticky)) {
                let scroll = run.ctx.scroll_container_fragment(id);
                record_sticky(run.ctx, frag, rs, parts.group_for_row[r].unwrap_or(table_frag), parts.group_rects[r], scroll);
            }
            for &idx in &row_cells[r] {
                let Some(frag) = laid[idx].frag else { continue };
                let cell_id = laid[idx].cell.box_id;
                let cb_rect = table_padding_rect(border, border_box_width, grid_border_h);
                if let Some(cs) = style_of(boxes, cell_id).filter(|s| s.position == PositionKind::Sticky) {
                    let scroll = run.ctx.scroll_container_fragment(cell_id);
                    record_sticky(run.ctx, frag, cs, table_frag, cb_rect, scroll);
                }
            }
            if row_style.is_some_and(|s| s.is_abs_cb()) {
                claim_oof(&mut run, &mut claimed, row_oof_mark, table_frag, parts.row_rects[r], space);
            }
        }
        if let Some(gid) = gid {
            if let (Some(frag), Some(gs)) = (parts.group_for_row[row_idx], style_of(boxes, gid).filter(|s| s.position == PositionKind::Sticky)) {
                let scroll = run.ctx.scroll_container_fragment(gid);
                record_sticky(run.ctx, frag, gs, table_frag, table_padding_rect(border, border_box_width, grid_border_h), scroll);
            }
            if style_of(boxes, gid).is_some_and(|s| s.is_abs_cb()) {
                let area = parts.group_rects.get(row_idx).copied().unwrap_or_default();
                claim_oof(&mut run, &mut claimed, group_oof_mark, table_frag, area, space);
            }
        }
        row_idx = end;
    }
    attach_in_tree_order(run.ctx, table_frag, &claimed);
    let mut captions_last = run.ctx.fragments.last_child_of(table_frag).flatten();
    place_captions(run.ctx, table_frag, &top_caps, &mut captions_last, 0.0, phys_table_size, table_mode, table_dir);
    place_captions(run.ctx, table_frag, &bottom_caps, &mut captions_last, grid_border_bottom, phys_table_size, table_mode, table_dir);
    let grid_local = rect(0.0, 0.0, grid_rect.width, grid_rect.height);
    let grid_ink = union_rect(grid_local, b_ink);
    let grid_scroll = size(b_max_x.max(grid_rect.width), b_max_y.max(grid_rect.height));
    if has_captions {
        run.ctx.fragments.set_ink_overflow(grid_frag, grid_ink);
        run.ctx.fragments.set_scroll_overflow(grid_frag, grid_scroll);
    }
    let (final_width, final_height) = if st.cells.is_empty() && st.rows.is_empty() {
        empty_table_size(style, table_mode, sx, sy, bp, pb_block, min_w, max_w, min_h, max_h, border_box_width, height, basis, space.pct_block, imposed_width.is_some())
    } else {
        (border_box_width, height)
    };
    // Empty or rowless inline-tables synthesize baseline at bottom margin edge (CSS 2.1 §10.8.1).
    let final_baseline = table_baseline.or_else(|| {
        (style.display == DisplayMode::InlineTable).then(|| (final_height + margin[2]).max(0.0))
    });
    if let Some(fragment) = run.ctx.fragments.get_mut(table_frag) {
        fragment.set_first_baseline(final_baseline);
        fragment.set_last_baseline(final_baseline);
    }
    let (phys_width, phys_height) = if vertical { (final_height, final_width) } else { (final_width, final_height) };
    let mut r = rect(0.0, 0.0, phys_width, phys_height);
    if is_root {
        let containing_phys = if original_space.writing_mode.is_vertical() {
            PhysicalSize { width: original_space.available.block, height: original_space.available.inline }
        } else {
            PhysicalSize { width: original_space.available.inline, height: original_space.available.block }
        };
        let le = PhysicalEdges { top: margin[0], right: margin[1], bottom: margin[2], left: margin[3] }.to_logical(table_mode, table_dir);
        let (inline_size, block_size) = if table_mode.is_vertical() { (r.height, r.width) } else { (r.width, r.height) };
        let placed = crate::fc::block::logical_place(containing_phys, (0.0, 0.0), table_mode, table_dir, le.inline_start, le.block_start, inline_size, block_size);
        r.x = placed.x;
        r.y = placed.y;
    }
    let mut w_ink = union_rect(r, rect(grid_origin.0 + grid_ink.x, grid_origin.1 + grid_ink.y, grid_ink.width, grid_ink.height));
    let mut w_max_x = phys_table_size.width.max(grid_origin.0 + grid_scroll.width);
    let mut w_max_y = phys_table_size.height.max(grid_origin.1 + grid_scroll.height);
    for cap in top_caps.iter().chain(&bottom_caps) {
        if let Some(frag) = cap.frag {
            let (fx, fy) = run.ctx.fragments.get(frag).map_or((0.0, 0.0), |f| (f.border_rect.x, f.border_rect.y));
            accumulate_overflow(run.ctx, frag, fx, fy, &mut w_ink, &mut w_max_x, &mut w_max_y);
        }
    }
    if let Some(f) = run.ctx.fragments.get_mut(table_frag) {
        f.border_rect = r;
    }
    run.ctx.fragments.set_ink_overflow(table_frag, w_ink);
    run.ctx.fragments.set_scroll_overflow(table_frag, size(w_max_x.max(r.width), w_max_y.max(r.height)));
    if style.position == PositionKind::Sticky {
        let cb_frag = run.ctx.ancestor_fragment(table_id);
        let cb_rect = cb_frag.and_then(|id| run.ctx.fragments.get(id).map(|f| { let b = f.border(run.ctx.fragments); let p = f.padding_rect(run.ctx.fragments); PhysicalRect { x: b.left, y: b.top, width: p.width, height: p.height } })).unwrap_or(r);
        let scroll = run.ctx.scroll_container_fragment(table_id);
        crate::fc::replaced_oof::record_sticky_constraint_in(run.ctx, table_frag, style, cb_rect, cb_frag, scroll);
    }
    run.ctx.return_table_scratch(TableScratch {
        probe_heights,
        definite,
        rows,
        row_definite,
        row_percent,
    });
    table_frag
}
#[allow(clippy::too_many_arguments)]
fn empty_table_size(
    style: &BoxStyle,
    table_mode: WritingMode,
    sx: f32,
    _sy: f32,
    bp: f32,
    pb_block: f32,
    min_w: f32,
    max_w: f32,
    min_h: f32,
    max_h: f32,
    width: f32,
    height: f32,
    basis: f32,
    pct_block: Option<f32>,
    imposed: bool,
) -> (f32, f32) {
    let Some(ratio) = style.aspect_ratio().filter(|r| r.is_finite() && *r > 0.0) else {
        return (width, height);
    };
    let vertical = table_mode.is_vertical();
    let border_box = ratio_border_box(style);
    let inline_to_block = |iv: f32| {
        if border_box {
            if vertical {
                iv * ratio
            } else {
                iv / ratio
            }
        } else {
            let content_i = (iv - bp).max(0.0);
            let content_b = if vertical {
                content_i * ratio
            } else {
                content_i / ratio
            };
            content_b + pb_block
        }
    };
    let block_to_inline = |bv: f32| {
        if border_box {
            if vertical {
                bv / ratio
            } else {
                bv * ratio
            }
        } else {
            let content_b = (bv - pb_block).max(0.0);
            let content_i = if vertical {
                content_b / ratio
            } else {
                content_b * ratio
            };
            content_i + bp
        }
    };
    let mut max_w_eff = max_w;
    if max_h.is_finite() {
        max_w_eff = max_w_eff.min(block_to_inline(max_h)).max(min_w);
    }
    let mut max_h_eff = max_h;
    if max_w.is_finite() {
        max_h_eff = max_h_eff.min(inline_to_block(max_w)).max(min_h);
    }
    let width_spec = style
        .width
        .resolve(Some(basis))
        .filter(|v| v.is_finite())
        .map(|v| box_border_size(style, v.max(0.0), bp));
    let height_spec = style
        .height
        .resolve(pct_block)
        .filter(|v| v.is_finite())
        .map(|v| box_border_size(style, v.max(0.0), pb_block));
    let intrinsic_inline = 2.0 * sx + bp;
    let final_inline = if imposed {
        width
    } else if let Some(w) = width_spec {
        w.max(min_w).min(max_w_eff)
    } else if let Some(h) = height_spec {
        let h = h.max(min_h).min(max_h_eff);
        block_to_inline(h).max(min_w).min(max_w_eff)
    } else {
        intrinsic_inline.max(min_w).min(max_w_eff)
    };
    let final_block = if let Some(h) = height_spec {
        h.max(min_h).min(max_h_eff)
    } else {
        inline_to_block(final_inline).max(min_h).min(max_h_eff)
    };
    (final_inline.max(0.0).ceil(), final_block.max(0.0).ceil())
}
