// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The table kernel: column widths, row heights and the places of the cells, rows and sections
//! of a table, from the style of the table and the answers of `ItemSizes`. It builds nothing and
//! knows no DOM. The arithmetic is the one of `fc::table` and `fc::table::columns`.

use crate::fc::table::{
    axis_positions, baseline_aligned, box_border_size, cell_block_edges, distribute_row_extra,
    edges, padding_edges, relative_offset_dir, relative_offset_table, spanned_size, specified_px,
    table_edges, width_is_definite, Columns,
};
use crate::geometry::{Direction, PhysicalRect};
use crate::style_extract::{BorderCollapse, BoxStyle, LengthPctAuto, TableLayoutMode};

/// What one item answers when it is laid out at a used inline size.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ItemSize {
    /// Border-box block size.
    pub(super) block: f32,
    /// Offsets from the border box's block-start edge.
    pub(super) first_baseline: Option<f32>,
    pub(super) last_baseline: Option<f32>,
}

/// Answers about the items of one table. An item is a cell, a row or a row group, by the index
/// that the input gives it. `intrinsic` answers the content-box min-content and max-content inline
/// sizes of a cell: `fc::table` adds the cell's padding, border and width bounds itself, in a
/// fixed order that the result depends on.
pub(super) trait ItemSizes {
    fn style(&self, item: usize) -> &BoxStyle;
    fn intrinsic(&mut self, item: usize) -> (f32, f32);
    fn at(&mut self, item: usize, inline: f32, block: Option<f32>) -> ItemSize;
}

/// One cell of the grid, with the item that answers for it.
#[derive(Clone, Copy)]
pub(super) struct CellPart {
    pub(super) item: usize,
    pub(super) row: usize,
    pub(super) col: usize,
    pub(super) row_span: usize,
    pub(super) col_span: usize,
}

/// One row of the grid, with the item that answers for it and the item of its group, if any.
#[derive(Clone, Copy)]
pub(super) struct RowPart {
    pub(super) item: usize,
    pub(super) group: Option<usize>,
}

/// What the kernel is told about one table besides its items.
pub(super) struct TableInput<'a> {
    pub(super) style: &'a BoxStyle,
    /// The content inline size of the table.
    pub(super) content_inline: f32,
    /// The definite content block size, if the table has one.
    pub(super) content_block: Option<f32>,
    /// What percentage paddings of the table refer to: its containing block's inline size.
    pub(super) basis: f32,
    pub(super) quirks: bool,
    pub(super) cols: usize,
    /// How many items there are: cells, then rows, then row groups.
    pub(super) items: usize,
    pub(super) cells: &'a [CellPart],
    pub(super) rows: &'a [RowPart],
    pub(super) captions: bool,
    pub(super) column_specs: bool,
    pub(super) collapsed_tracks: bool,
}

/// What the kernel found for one table. Rectangles are relative to the border box of the table.
#[derive(Default)]
pub(super) struct TableOut {
    pub(super) rects: Vec<PhysicalRect>,
    /// The border-box block size of the table.
    pub(super) block_size: f32,
    pub(super) first_baseline: Option<f32>,
    pub(super) last_baseline: Option<f32>,
    /// Answers asked of `ItemSizes`: intrinsic sizes, then layouts.
    pub(super) questions: [u32; 2],
}

/// Why a table is not handled.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Refusal {
    Empty,
    FixedLayout,
    CollapsedBorders,
    Captions,
    ColumnSpec,
    CollapsedTrack,
    PercentPadding,
    PercentHeight,
    GroupHeight,
    DefiniteHeight,
    NotHorizontal,
    Rtl,
}

pub(super) const REFUSALS: [(Refusal, &str); 12] = [
    (Refusal::Empty, "empty"),
    (Refusal::FixedLayout, "fixedLayout"),
    (Refusal::CollapsedBorders, "collapsedBorders"),
    (Refusal::Captions, "captions"),
    (Refusal::ColumnSpec, "columnSpec"),
    (Refusal::CollapsedTrack, "collapsedTrack"),
    (Refusal::PercentPadding, "percentPadding"),
    (Refusal::PercentHeight, "percentHeight"),
    (Refusal::GroupHeight, "groupHeight"),
    (Refusal::DefiniteHeight, "definiteHeight"),
    (Refusal::NotHorizontal, "notHorizontal"),
    (Refusal::Rtl, "rtl"),
];

/// The scratch of one kernel, kept between tables.
pub(super) struct TableScratch {
    columns: Columns,
    widths: Vec<f32>,
    col_x: Vec<f32>,
    rows: Vec<f32>,
    definite: Vec<bool>,
    row_y: Vec<f32>,
    natural: Vec<f32>,
    first: Vec<Option<f32>>,
    cell_width: Vec<f32>,
    cell_rect: Vec<PhysicalRect>,
    offsets: Vec<(f32, f32)>,
    row_cells: Vec<Vec<usize>>,
    spanning: Vec<usize>,
    singles: Vec<usize>,
}

impl Default for TableScratch {
    fn default() -> Self {
        Self {
            columns: Columns::new(0),
            widths: Vec::new(),
            col_x: Vec::new(),
            rows: Vec::new(),
            definite: Vec::new(),
            row_y: Vec::new(),
            natural: Vec::new(),
            first: Vec::new(),
            cell_width: Vec::new(),
            cell_rect: Vec::new(),
            offsets: Vec::new(),
            row_cells: Vec::new(),
            spanning: Vec::new(),
            singles: Vec::new(),
        }
    }
}

/// Lay out one table, or say why not.
pub(super) fn layout(
    input: &TableInput<'_>,
    sizes: &mut impl ItemSizes,
    scratch: &mut TableScratch,
    out: &mut TableOut,
) -> Result<(), Refusal> {
    let style = input.style;
    out.questions = [0, 0];
    if style.table_layout == TableLayoutMode::Fixed {
        return Err(Refusal::FixedLayout);
    }
    if style.border_collapse == BorderCollapse::Collapse {
        return Err(Refusal::CollapsedBorders);
    }
    if style.writing_mode.is_vertical() {
        return Err(Refusal::NotHorizontal);
    }
    if style.direction != Direction::Ltr {
        return Err(Refusal::Rtl);
    }
    if input.captions {
        return Err(Refusal::Captions);
    }
    if input.column_specs {
        return Err(Refusal::ColumnSpec);
    }
    if input.collapsed_tracks {
        return Err(Refusal::CollapsedTrack);
    }
    if input.content_block.is_some()
        || !style.height.is_auto()
        || !style.min_height.is_auto()
        || !style.max_height.is_auto()
    {
        return Err(Refusal::DefiniteHeight);
    }
    if padding_edges(style, 0.0) != padding_edges(style, 100.0) {
        return Err(Refusal::PercentPadding);
    }
    let nrows = input.rows.len();
    if input.cells.is_empty() || nrows == 0 {
        return Err(Refusal::Empty);
    }
    for cell in input.cells {
        let s = sizes.style(cell.item);
        if padding_edges(s, 0.0) != padding_edges(s, 100.0) {
            return Err(Refusal::PercentPadding);
        }
        if matches!(
            s.height,
            LengthPctAuto::Percent(_) | LengthPctAuto::Calc { .. }
        ) {
            return Err(Refusal::PercentHeight);
        }
    }
    for row in input.rows {
        if let Some(group) = row.group {
            if !sizes.style(group).height.is_auto() {
                return Err(Refusal::GroupHeight);
            }
        }
    }
    let TableScratch {
        columns,
        widths,
        col_x,
        rows,
        definite,
        row_y,
        natural,
        first,
        cell_width,
        cell_rect,
        offsets,
        row_cells,
        spanning,
        singles,
    } = scratch;
    let (border, padding, sx, sy) = table_edges(style, None, input.basis);
    let pb_block = border[0] + border[2] + padding[0] + padding[2];
    let content_width = input.content_inline;
    let spacing = sx * (input.cols as f32 + 1.0);
    let grid_avail = (content_width - spacing).max(0.0);

    // The columns, in the order of `Run::columns`: the single cells first, then the wide ones.
    columns.min.clear();
    columns.min.resize(input.cols, 0.0);
    columns.max.clear();
    columns.max.resize(input.cols, 0.0);
    columns.fixed.clear();
    columns.fixed.resize(input.cols, false);
    columns.percent.clear();
    columns.percent.resize(input.cols, None);
    singles.clear();
    spanning.clear();
    for (idx, cell) in input.cells.iter().enumerate() {
        if cell.col_span > 1 {
            spanning.push(idx);
        } else {
            singles.push(idx);
        }
    }
    spanning.sort_by_key(|&idx| input.cells[idx].col_span);
    for &idx in singles.iter().chain(spanning.iter()) {
        let cell = &input.cells[idx];
        let cs = sizes.style(cell.item);
        let p = padding_edges(cs, 0.0);
        let b = edges(cs.border);
        let (min_inline, max_inline, inline_style) = (cs.min_width, cs.max_width, cs.width);
        let inset = p[1] + p[3] + b[1] + b[3];
        let content = sizes.intrinsic(cell.item);
        out.questions[0] += 1;
        let cs = sizes.style(cell.item);
        let min_bound = min_inline
            .resolve(None)
            .map(|v| box_border_size(cs, v.max(0.0), inset))
            .unwrap_or(inset)
            .max(inset);
        let max_bound = max_inline
            .resolve(None)
            .map(|v| box_border_size(cs, v.max(0.0), inset))
            .unwrap_or(f32::INFINITY)
            .max(min_bound);
        let min = (content.0.max(0.0) + inset).max(min_bound).min(max_bound);
        let mut max = (content.1.max(content.0).max(0.0) + inset)
            .max(min_bound)
            .min(max_bound)
            .max(min);
        let percent = match inline_style {
            LengthPctAuto::Percent(percent) => Some(percent),
            _ => None,
        };
        let width = matches!(inline_style, LengthPctAuto::Px(_))
            .then(|| inline_style.resolve(None))
            .flatten()
            .map(|w| {
                box_border_size(cs, w.max(0.0), inset)
                    .max(min_bound)
                    .min(max_bound)
            });
        if let Some(w) = width {
            max = w;
        }
        max = max.max(min);
        if cell.col_span == 1 {
            if cell.col < columns.min.len() {
                columns.min[cell.col] = columns.min[cell.col].max(min);
                columns.max[cell.col] = columns.max[cell.col].max(max);
                if width.is_some() {
                    columns.fixed[cell.col] = true;
                }
                if let Some(percent) = percent {
                    columns.ask_percent(cell.col, percent);
                }
            }
            continue;
        }
        let end = (cell.col + cell.col_span).min(input.cols);
        let span_gap = sx * end.saturating_sub(cell.col).saturating_sub(1) as f32;
        if cell.col < end {
            if let Some(percent) = percent {
                columns.ask_percent_across(cell.col..end, percent);
            }
            columns.ask_across(
                cell.col..end,
                (min - span_gap).max(0.0),
                (max - span_gap).max(0.0),
                width.is_some(),
            );
        }
    }
    columns.finish();
    widths.clear();
    widths.extend(columns.widths(grid_avail));

    cell_width.clear();
    for cell in input.cells {
        cell_width.push(spanned_size(widths, cell.col, cell.col_span, sx));
    }

    // The heights of the rows, in the order of `layout_table`.
    rows.clear();
    rows.resize(nrows, 0.0);
    definite.clear();
    definite.resize(nrows, false);
    for (i, row) in input.rows.iter().enumerate() {
        let h = specified_px(sizes.style(row.item).height);
        rows[i] = h.unwrap_or(0.0).max(0.0);
    }
    natural.clear();
    natural.resize(input.cells.len(), 0.0);
    first.clear();
    first.resize(input.cells.len(), None);
    row_cells.clear();
    row_cells.resize_with(nrows, Vec::new);
    for list in row_cells.iter_mut() {
        list.clear();
    }
    for (idx, cell) in input.cells.iter().enumerate() {
        if cell.row < nrows {
            row_cells[cell.row].push(idx);
        }
    }
    for row_idx in 0..nrows {
        for &idx in &row_cells[row_idx] {
            let cell = input.cells[idx];
            let size = sizes.at(cell.item, cell_width[idx], None);
            out.questions[1] += 1;
            let height = size.block.max(0.0);
            natural[idx] = height;
            first[idx] = size.first_baseline;
            if cell.row_span == 1 {
                rows[row_idx] = rows[row_idx].max(height);
            }
        }
    }
    for cell in input.cells {
        if cell.row_span != 1 || cell.row >= nrows {
            continue;
        }
        let cs = sizes.style(cell.item);
        let Some(h) = cs.height.resolve(None).filter(|v| v.is_finite()) else {
            continue;
        };
        let p = padding_edges(cs, content_width);
        let b = edges(cs.border);
        let inset = p[0] + p[2] + b[0] + b[2];
        // Quirks mode counts the padding and border of a cell in its height.
        let border_box = if input.quirks {
            h.max(inset)
        } else {
            box_border_size(cs, h.max(0.0), inset)
        };
        rows[cell.row] = rows[cell.row].max(border_box);
        definite[cell.row] = true;
    }
    for (idx, cell) in input.cells.iter().enumerate() {
        if cell.row_span <= 1 {
            continue;
        }
        let (row, end) = (cell.row, (cell.row + cell.row_span).min(nrows));
        if row >= end {
            continue;
        }
        let spanned = rows[row..end].iter().sum::<f32>() + sy * (end - row - 1) as f32;
        if natural[idx] <= spanned {
            continue;
        }
        distribute_row_extra(
            &mut rows[row..end],
            &definite[row..end],
            natural[idx] - spanned,
        );
    }
    let grid_border_h = pb_block + rows.iter().sum::<f32>() + sy * (nrows as f32 + 1.0);
    let grid_top = border[0] + padding[0];
    let grid_x = border[3] + padding[3] + sx;
    row_y.clear();
    row_y.extend(axis_positions(rows, grid_top + sy, sy));
    col_x.clear();
    col_x.extend(axis_positions(widths, grid_x, sx));

    let table_inline = specified_px(style.width);
    offsets.clear();
    for row in input.rows {
        let group = row.group.map(|g| sizes.style(g));
        let (gx, gy) = group.map_or((0.0, 0.0), |s| {
            relative_offset_dir(s, table_inline, None, style.direction)
        });
        let group_block = group.and_then(|s| specified_px(s.height));
        let (rx, ry) = relative_offset_dir(
            sizes.style(row.item),
            table_inline,
            group_block,
            style.direction,
        );
        offsets.push((gx + rx, gy + ry));
    }

    let definite_width = width_is_definite(style.width);
    cell_rect.clear();
    for (idx, cell) in input.cells.iter().enumerate() {
        let (ox, oy) = offsets.get(cell.row).copied().unwrap_or((0.0, 0.0));
        let x = col_x.get(cell.col).copied().unwrap_or(grid_x) + ox;
        let y = row_y.get(cell.row).copied().unwrap_or(grid_top + sy) + oy;
        let cs = sizes.style(cell.item);
        let row_def = definite.get(cell.row).copied().unwrap_or(false);
        let explicit_h = !cs.height.is_auto();
        let spanned = spanned_size(rows, cell.row, cell.row_span, sy);
        let h = if row_def || !explicit_h || definite_width {
            spanned.max(natural[idx])
        } else {
            natural[idx]
        };
        let row_block = input
            .rows
            .get(cell.row)
            .and_then(|row| specified_px(sizes.style(row.item).height));
        let (rel_x, rel_y) = relative_offset_table(cs, Some(cell_width[idx]), row_block);
        cell_rect.push(PhysicalRect {
            x: x + rel_x,
            y: y + rel_y,
            width: cell_width[idx],
            height: h,
        });
    }

    out.rects.clear();
    out.rects.resize(input.items, PhysicalRect::default());
    for (idx, cell) in input.cells.iter().enumerate() {
        if cell.item < out.rects.len() {
            out.rects[cell.item] = cell_rect[idx];
        }
    }
    let inline_end = col_x
        .iter()
        .zip(widths.iter())
        .map(|(x, w)| x + w)
        .fold(grid_x, f32::max);
    let inline_width = (inline_end - grid_x).max(0.0);
    let mut i = 0;
    while i < nrows {
        let group = input.rows[i].group;
        let mut end = i + 1;
        while end < nrows && input.rows[end].group == group {
            end += 1;
        }
        let top = row_y[i];
        let bottom = row_y[end - 1] + rows[end - 1];
        let offset = group.map_or((0.0, 0.0), |g| {
            relative_offset_dir(sizes.style(g), table_inline, None, style.direction)
        });
        let group_rect = if group.is_some() {
            PhysicalRect {
                x: grid_x + offset.0,
                y: top + offset.1,
                width: inline_width,
                height: (bottom - top).max(0.0),
            }
        } else {
            PhysicalRect::default()
        };
        for r in i..end {
            let item = input.rows[r].item;
            if item < out.rects.len() {
                out.rects[item] = PhysicalRect {
                    x: grid_x + offsets[r].0,
                    y: row_y[r] + offsets[r].1,
                    width: inline_width,
                    height: rows[r].max(0.0),
                };
            }
            if let Some(g) = group {
                if g < out.rects.len() {
                    out.rects[g] = group_rect;
                }
            }
        }
        i = end;
    }

    // The baseline of the table comes from the first row that holds a cell.
    let mut table_baseline: Option<f32> = None;
    for r in 0..nrows {
        if row_cells[r].is_empty() {
            continue;
        }
        let (mut row_baseline, mut has_baseline, mut has_content) = (0.0f32, false, false);
        let mut first_block: Option<f32> = None;
        for &idx in &row_cells[r] {
            let cell = input.cells[idx];
            let block = cell_rect[idx].y;
            first_block = Some(first_block.map_or(block, |old| old.min(block)));
            let cs = sizes.style(cell.item);
            let p = padding_edges(cs, content_width);
            let b = edges(cs.border);
            let cell_pb = cell_block_edges(p, b, style.writing_mode, style.direction);
            if baseline_aligned(cs.vertical_align) {
                let baseline =
                    first[idx].unwrap_or_else(|| (natural[idx] - (b[2] + p[2])).max(b[0] + p[0]));
                row_baseline = row_baseline.max(baseline);
                has_baseline = true;
                has_content |= first[idx].is_some() || natural[idx] > cell_pb + 1e-4;
            }
        }
        table_baseline = Some(match first_block {
            Some(first_block) if has_baseline && has_content => first_block + row_baseline,
            _ => row_y[r] + rows[r],
        });
        break;
    }
    out.block_size = grid_border_h;
    out.first_baseline = table_baseline;
    out.last_baseline = table_baseline;
    Ok(())
}
