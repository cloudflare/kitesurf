// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The table kernel: column widths, row heights and the places of the cells, rows, sections and
//! captions of a table, from the style of the table and the answers of `ItemSizes`. It builds
//! nothing and knows no DOM. The arithmetic is the one of `fc::table` and `fc::table::columns`.

use super::walk::nested::copy_at;
use crate::fc::table::{
    apply_fixed_single_cell, axis_positions, baseline_aligned, box_border_size, caption_extra,
    cell_block_edges, cell_border, collect_structure, column_width, distribute_fixed_span,
    distribute_row_extra, edges, effective_table, fixed_cell_target, margin_edges, padding_edges,
    relative_offset_dir, relative_offset_table, resolve_fixed_columns, spanned_size, specified_px,
    table_edges, track_spacing, width_is_definite, Cell, Collapsed, Columns, FixedColumn,
};
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::ConstraintSpace;
use wave_dom::Document;
use crate::geometry::{LogicalPoint, LogicalRect, LogicalSize, PhysicalRect, PhysicalSize};
use crate::sort::stable_by;
use crate::style_extract::{
    BorderCollapse, BoxStyle, DisplayMode, FloatSide, LengthPctAuto, PositionKind, TableLayoutMode,
};
use crate::BoxId;

/// What one item answers when it is laid out at a used inline size.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct ItemSize {
    /// Border-box block size.
    pub(super) block: f32,
    /// Offsets from the border box's block-start edge.
    pub(super) first_baseline: Option<f32>,
    pub(super) last_baseline: Option<f32>,
}

/// Answers about the items of one table. An item is a cell, a row, a row group or a caption, by
/// the index that the input gives it. `intrinsic` answers the content-box min-content and
/// max-content inline sizes of a cell: `fc::table` adds the cell's padding, border and width
/// bounds itself, in a fixed order that the result depends on.
pub(super) trait ItemSizes {
    fn style(&self, item: usize) -> &BoxStyle;
    fn intrinsic(&mut self, item: usize) -> (f32, f32);
    fn at(&mut self, _item: usize, _inline: f32, _block: Option<f32>) -> ItemSize {
        ItemSize::default()
    }
}

/// One cell of the grid, with the item that answers for it. The grid bounds the spans by
/// `MAX_SPAN` and the columns by `MAX_COLUMNS`, so a `u16` holds each of them.
#[derive(Clone, Copy)]
pub(super) struct CellPart {
    pub(super) item: u32,
    pub(super) row: u32,
    pub(super) col: u32,
    pub(super) row_span: u16,
    pub(super) col_span: u16,
}

impl CellPart {
    /// The cell as `fc::table` sees it, for the edges of a collapsed border grid.
    #[inline]
    pub(super) fn as_cell(&self, box_id: BoxId) -> Cell {
        Cell {
            box_id,
            row: self.row(),
            col: self.col(),
            row_span: self.row_span(),
            col_span: self.col_span(),
        }
    }
    #[inline]
    pub(super) fn item(&self) -> usize {
        self.item as usize
    }
    #[inline]
    pub(super) fn row(&self) -> usize {
        self.row as usize
    }
    #[inline]
    pub(super) fn col(&self) -> usize {
        self.col as usize
    }
    #[inline]
    pub(super) fn row_span(&self) -> usize {
        self.row_span as usize
    }
    #[inline]
    pub(super) fn col_span(&self) -> usize {
        self.col_span as usize
    }
}

/// One row of the grid, with the item that answers for it and the item of its group, if any.
#[derive(Clone, Copy)]
pub(super) struct RowPart {
    pub(super) item: u32,
    /// The item of the group of the row, or `u32::MAX` when it has none.
    pub(super) group: u32,
}

impl RowPart {
    #[inline]
    pub(super) fn item(&self) -> usize {
        self.item as usize
    }
    #[inline]
    pub(super) fn group(&self) -> Option<usize> {
        if self.group == u32::MAX {
            return None;
        }
        Some(self.group as usize)
    }
}

/// One caption, with the item that answers for it and the side it sits on.
#[derive(Clone, Copy)]
pub(super) struct CaptionPart {
    pub(super) item: u32,
    pub(super) bottom: bool,
}

impl CaptionPart {
    #[inline]
    pub(super) fn item(&self) -> usize {
        self.item as usize
    }
}

/// What the kernel is told about one table besides its items.
pub(super) struct TableInput<'a> {
    pub(super) style: &'a BoxStyle,
    /// The content inline size that the containing block gives the table.
    pub(super) available: f32,
    /// The definite content block size, if the parent imposes one.
    pub(super) content_block: Option<f32>,
    /// What percentage block sizes of the table refer to: its containing block's block size.
    pub(super) pct_block: Option<f32>,
    /// What percentage paddings of the table refer to: its containing block's inline size.
    pub(super) basis: f32,
    pub(super) quirks: bool,
    pub(super) cols: usize,
    /// How many items there are: cells, rows, row groups, then captions.
    pub(super) items: usize,
    pub(super) cells: &'a [CellPart],
    pub(super) rows: &'a [RowPart],
    pub(super) captions: &'a [CaptionPart],
    /// The collapsed borders of the table, when it collapses them.
    pub(super) collapsed: Option<&'a Collapsed>,
    /// The table's own box, which `cell_border` asks for a `Cell` to build.
    pub(super) table: BoxId,
    /// The border-box inline size that a parent imposes on the table, if one does.
    pub(super) imposed: Option<f32>,
    /// The width that a `<col>` or `<colgroup>` gives each column, for automatic layout.
    pub(super) col_auto: &'a [LengthPctAuto],
    /// The same for fixed layout, which also takes a calc() width.
    pub(super) col_fixed: &'a [LengthPctAuto],
    pub(super) collapsed_tracks: bool,
}

/// What the kernel found for one table. Rectangles are relative to the border box of the table.
#[derive(Default)]
pub(super) struct TableOut {
    pub(super) rects: Vec<PhysicalRect>,
    /// The border-box block size of the table.
    pub(super) block_size: f32,
    /// The border-box inline size of the table.
    pub(super) inline_size: f32,
    /// The block size of the top captions: where the grid of rows starts in the table's box.
    pub(super) top: f32,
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
    CollapsedTrack,
    PercentPadding,
    PercentHeight,
    NotHorizontal,
}

pub(super) const REFUSALS: [(Refusal, &str); 8] = [
    (Refusal::Empty, "empty"),
    (Refusal::FixedLayout, "fixedLayout"),
    (Refusal::CollapsedBorders, "collapsedBorders"),
    (Refusal::Captions, "captions"),
    (Refusal::CollapsedTrack, "collapsedTrack"),
    (Refusal::PercentPadding, "percentPadding"),
    (Refusal::PercentHeight, "percentHeight"),
    (Refusal::NotHorizontal, "notHorizontal"),
];

/// The scratch of one kernel, kept between tables.
pub(super) struct TableScratch {
    columns: Columns,
    slots: Vec<Option<FixedColumn>>,
    widths: Vec<f32>,
    col_x: Vec<f32>,
    rows: Vec<f32>,
    definite: Vec<bool>,
    row_y: Vec<f32>,
    natural: Vec<f32>,
    first: Vec<Option<f32>>,
    cell_width: Vec<f32>,
    offsets: Vec<(f32, f32)>,
    row_start: Vec<usize>,
    row_order: Vec<usize>,
    row_fill: Vec<usize>,
    spanning: Vec<usize>,
    singles: Vec<usize>,
    caption_rects: Vec<PhysicalRect>,
    row_percent: Vec<f32>,
    missing: Vec<f32>,
    pub(super) cached: Option<Columns>,
}

impl Default for TableScratch {
    fn default() -> Self {
        Self {
            columns: Columns::new(0),
            slots: Vec::new(),
            widths: Vec::new(),
            col_x: Vec::new(),
            rows: Vec::new(),
            definite: Vec::new(),
            row_y: Vec::new(),
            natural: Vec::new(),
            first: Vec::new(),
            cell_width: Vec::new(),
            offsets: Vec::new(),
            row_start: Vec::new(),
            row_order: Vec::new(),
            row_fill: Vec::new(),
            spanning: Vec::new(),
            singles: Vec::new(),
            caption_rects: Vec::new(),
            row_percent: Vec::new(),
            missing: Vec::new(),
            cached: None,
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
    if style.writing_mode.is_vertical() {
        return Err(Refusal::NotHorizontal);
    }
    if input.collapsed_tracks {
        return Err(Refusal::CollapsedTrack);
    }
    if style.border_collapse() == BorderCollapse::Collapse && input.collapsed.is_none() {
        return Err(Refusal::CollapsedBorders);
    }
    // A percentage height of the table needs its block basis, which the probe does not know.
    if matches!(
        style.height,
        LengthPctAuto::Percent(_) | LengthPctAuto::Calc { .. }
    ) && input.pct_block.is_none()
    {
        return Err(Refusal::PercentHeight);
    }
    if padding_edges(style, 0.0) != padding_edges(style, 100.0) {
        return Err(Refusal::PercentPadding);
    }
    let nrows = input.rows.len();
    if input.cells.is_empty() || nrows == 0 {
        return Err(Refusal::Empty);
    }
    let collapsed = input.collapsed;
    let cell_of = |cell: &CellPart| Cell {
        box_id: input.table,
        row: cell.row(),
        col: cell.col(),
        row_span: cell.row_span(),
        col_span: cell.col_span(),
    };
    for cell in input.cells {
        let s = sizes.style(cell.item());
        if padding_edges(s, 0.0) != padding_edges(s, 100.0) {
            return Err(Refusal::PercentPadding);
        }
    }
    let (border, padding, sx, sy) = table_edges(style, collapsed, input.basis);
    let bp = border[1] + border[3] + padding[1] + padding[3];
    let pb_block = border[0] + border[2] + padding[0] + padding[2];
    let own_limit = |value: LengthPctAuto| {
        if input.content_block.is_some() && value.has_percentage() {
            LengthPctAuto::Auto
        } else {
            value
        }
    };
    let min_h = own_limit(style.min_height())
        .resolve(input.pct_block)
        .filter(|v| v.is_finite())
        .map(|v| box_border_size(style, v.max(0.0), pb_block))
        .unwrap_or(pb_block)
        .max(pb_block);
    let max_h = own_limit(style.max_height())
        .resolve(input.pct_block)
        .filter(|v| v.is_finite())
        .map(|v| box_border_size(style, v.max(0.0), pb_block))
        .unwrap_or(f32::INFINITY)
        .max(min_h);
    let block_basis = match input.content_block {
        Some(used) => Some(used.max(0.0)),
        None => style
            .height
            .resolve(input.pct_block)
            .filter(|v| v.is_finite()),
    };
    let explicit_border_h = match input.content_block {
        Some(used) => Some((used.max(0.0) + pb_block).max(min_h).min(max_h)),
        None => block_basis
            .map(|v| box_border_size(style, v.max(0.0), pb_block))
            .map(|v| v.max(min_h).min(max_h)),
    };
    let table_block = explicit_border_h.map(|height| (height - pb_block).max(0.0));
    let spacing = track_spacing(sx, input.cols);
    let (min_b, max_b) = measure_columns(input, &mut *sizes, scratch, out);
    let avail = input.available.max(0.0);
    let absolute = matches!(style.position, PositionKind::Absolute | PositionKind::Fixed);
    let is_float = matches!(style.float, FloatSide::Left | FloatSide::Right) && !absolute;
    let width = match input.imposed {
        Some(used) => used.max(min_b),
        None => match style.width.resolve(Some(input.basis)) {
            Some(w) => box_border_size(style, w.max(0.0), bp).max(min_b),
            None if absolute || is_float || style.display == DisplayMode::InlineTable => {
                max_b.min(avail).max(min_b)
            }
            None => {
                let margin =
                    |side: usize| style.margin[side].resolve(Some(input.basis)).unwrap_or(0.0);
                max_b.min(avail - margin(1) - margin(3)).max(min_b)
            }
        },
    };
    let min_w = style
        .min_width()
        .resolve(Some(input.basis))
        .map(|v| box_border_size(style, v.max(0.0), bp))
        .unwrap_or(bp)
        .max(bp);
    let max_w = style
        .max_width()
        .resolve(Some(input.basis))
        .map(|v| box_border_size(style, v.max(0.0), bp))
        .unwrap_or(f32::INFINITY)
        .max(min_w);
    let border_box_width = width.max(min_w).min(max_w.max(min_b)).max(bp);
    let content_width = (border_box_width - bp).max(0.0);
    let grid_avail = (content_width - spacing).max(0.0);
    let TableScratch {
        columns,
        slots,
        widths,
        col_x,
        rows,
        definite,
        row_y,
        natural,
        first,
        cell_width,
        offsets,
        row_start,
        row_order,
        row_fill,
        spanning,
        singles,
        caption_rects,
        row_percent,
        missing,
        cached: _,
    } = scratch;

    // The captions, top ones and bottom ones, each from their own edge of the table.
    caption_rects.clear();
    caption_rects.resize(input.captions.len(), PhysicalRect::default());
    let mut top_total = 0.0f32;
    let mut bottom_total = 0.0f32;
    for (cap, rect) in input.captions.iter().zip(caption_rects.iter_mut()) {
        let cs = sizes.style(cap.item());
        let p = padding_edges(cs, border_box_width);
        let b = edges(cs.border);
        let m = margin_edges(cs.margin, border_box_width);
        let inset = p[1] + p[3] + b[1] + b[3];
        let auto_w = (border_box_width - m[1] - m[3]).max(0.0);
        let width = match cs.width.resolve(Some(border_box_width)) {
            Some(v) => box_border_size(cs, v.max(0.0), inset),
            None => auto_w.max(inset),
        };
        let offset = relative_offset_dir(cs, Some(border_box_width), table_block, style.direction);
        let size = sizes.at(cap.item(), width, None);
        out.questions[1] += 1;
        let height = size.block;
        let cursor = if cap.bottom {
            &mut bottom_total
        } else {
            &mut top_total
        };
        *cursor += m[0];
        let y = *cursor;
        *cursor += height + m[2];
        *rect = PhysicalRect {
            x: m[3] + offset.0,
            y: y + offset.1,
            width,
            height,
        };
    }

    let definite_width = width_is_definite(style.width);
    let fixed_layout = style.table_layout() == TableLayoutMode::Fixed && definite_width;
    let border_box_width = if fixed_layout {
        slots.clear();
        slots.resize(input.cols, None);
        for (i, slot) in slots.iter_mut().enumerate() {
            *slot = match input
                .col_fixed
                .get(i)
                .copied()
                .unwrap_or(LengthPctAuto::Auto)
            {
                LengthPctAuto::Px(v) => Some(FixedColumn::Length(v.max(0.0))),
                LengthPctAuto::Percent(pct) => Some(FixedColumn::Percent {
                    pct: pct.max(0.0),
                    extra: 0.0,
                }),
                LengthPctAuto::Calc { px, pct } => Some(FixedColumn::Percent {
                    pct: pct.max(0.0),
                    extra: px.max(0.0),
                }),
                _ => None,
            };
        }
        for cell in input.cells {
            if cell.row() != 0 {
                continue;
            }
            let cs = sizes.style(cell.item());
            let p = padding_edges(cs, input.basis);
            let b = cell_border(cs, collapsed, &cell_of(cell));
            let inset = p[1] + p[3] + b[1] + b[3];
            let end = (cell.col() + cell.col_span()).min(input.cols);
            if cell.col() >= end {
                continue;
            }
            let Some(target) = fixed_cell_target(cs, content_width, inset) else {
                continue;
            };
            if cell.col_span() == 1 {
                // CSS 2.1 §17.5.2.1: a column element width wins over a first-row cell width.
                if let Some(slot) = slots.get_mut(cell.col()) {
                    if slot.is_none() {
                        apply_fixed_single_cell(cs, slot, target, inset);
                    }
                }
                continue;
            }
            let span = end - cell.col();
            let available = (target - sx * (span.saturating_sub(1) as f32)).max(0.0);
            if let Some(span_slots) = slots.get_mut(cell.col()..end) {
                distribute_fixed_span(span_slots, available, span);
            }
        }
        widths.clear();
        widths.extend(resolve_fixed_columns(slots, grid_avail));
        let fixed_sum: f32 = widths.iter().sum();
        border_box_width.max(fixed_sum + spacing + bp)
    } else {
        widths.clear();
        widths.extend(columns.widths(grid_avail));
        border_box_width
    };

    cell_width.clear();
    cell_width.extend(
        input
            .cells
            .iter()
            .map(|cell| spanned_size(widths, &[], cell.col(), cell.col_span(), sx)),
    );

    // The heights of the rows, in the order of `layout_table`.
    rows.clear();
    rows.resize(nrows, 0.0);
    definite.clear();
    definite.resize(nrows, false);
    row_percent.clear();
    row_percent.resize(nrows, 0.0);
    for (((row, percent), row_h), def) in input
        .rows
        .iter()
        .zip(row_percent.iter_mut())
        .zip(rows.iter_mut())
        .zip(definite.iter_mut())
    {
        let height = sizes.style(row.item()).height;
        if let LengthPctAuto::Percent(value) = height {
            *percent = value.max(0.0);
        } else if let Some(h) = height.resolve(block_basis).filter(|v| v.is_finite()) {
            *row_h = row_h.max(h.max(0.0));
            *def = true;
        }
    }
    natural.clear();
    natural.resize(input.cells.len(), 0.0);
    first.clear();
    first.resize(input.cells.len(), None);
    // The cells of each row in one flat list: row_start[r]..row_start[r + 1].
    row_start.clear();
    row_start.resize(nrows + 1, 0);
    for cell in input.cells {
        if cell.row() < nrows {
            if let Some(slot) = row_start.get_mut(cell.row() + 1) {
                *slot += 1;
            }
        }
    }
    let mut running = 0usize;
    for slot in row_start.iter_mut() {
        running += *slot;
        *slot = running;
    }
    let total_cells = row_start.get(nrows).copied().unwrap_or(0);
    row_order.clear();
    row_order.resize(total_cells, 0);
    row_fill.clear();
    row_fill.extend(row_start.iter().take(nrows).copied());
    for (idx, cell) in input.cells.iter().enumerate() {
        if let Some(fill) = row_fill.get_mut(cell.row()) {
            if let Some(order) = row_order.get_mut(*fill) {
                *order = idx;
                *fill += 1;
            }
        }
    }
    for row_idx in 0..nrows {
        let (Some(&start), Some(&end)) = (row_start.get(row_idx), row_start.get(row_idx + 1))
        else {
            continue;
        };
        let Some(order) = row_order.get(start..end) else {
            continue;
        };
        for &idx in order {
            let Some(&cell) = input.cells.get(idx) else {
                continue;
            };
            let width = cell_width.get(idx).copied().unwrap_or(0.0);
            let size = sizes.at(cell.item(), width, None);
            out.questions[1] += 1;
            let height = size.block.max(0.0);
            if let Some(slot) = natural.get_mut(idx) {
                *slot = height;
            }
            if let Some(slot) = first.get_mut(idx) {
                *slot = size.first_baseline;
            }
            if cell.row_span() == 1 {
                if let Some(slot) = rows.get_mut(row_idx) {
                    *slot = slot.max(height);
                }
            }
        }
    }
    for cell in input.cells {
        if cell.row_span() != 1 || cell.row() >= nrows {
            continue;
        }
        let cs = sizes.style(cell.item());
        if let LengthPctAuto::Percent(percent) = cs.height {
            if let Some(slot) = row_percent.get_mut(cell.row()) {
                *slot = slot.max(percent);
            }
            continue;
        }
        let Some(h) = cs.height.resolve(block_basis).filter(|v| v.is_finite()) else {
            continue;
        };
        let p = padding_edges(cs, content_width);
        let b = cell_border(cs, collapsed, &cell_of(cell));
        let inset = p[0] + p[2] + b[0] + b[2];
        // Quirks mode counts the padding and border of a cell in its height.
        let border_box = if input.quirks {
            h.max(inset)
        } else {
            box_border_size(cs, h.max(0.0), inset)
        };
        if let Some(slot) = rows.get_mut(cell.row()) {
            *slot = slot.max(border_box);
        }
        if let Some(slot) = definite.get_mut(cell.row()) {
            *slot = true;
        }
    }
    for (idx, cell) in input.cells.iter().enumerate() {
        if cell.row_span() <= 1 {
            continue;
        }
        let (row, end) = (cell.row(), (cell.row() + cell.row_span()).min(nrows));
        if row >= end {
            continue;
        }
        let Some(natural_at) = natural.get(idx).copied() else {
            continue;
        };
        let spanned = rows
            .get(row..end)
            .map_or(0.0, |span| span.iter().sum::<f32>())
            + sy * (end - row - 1) as f32;
        if natural_at <= spanned {
            continue;
        }
        if let (Some(rows_span), Some(def_span)) =
            (rows.get_mut(row..end), definite.get_mut(row..end))
        {
            distribute_row_extra(rows_span, def_span, natural_at - spanned);
        }
    }
    // A row group with a height of its own shares the extra height out among its rows.
    let mut start = 0;
    while start < nrows {
        let group = input.rows.get(start).and_then(|row| row.group());
        let mut end = start + 1;
        while end < nrows && input.rows.get(end).and_then(|row| row.group()) == group {
            end += 1;
        }
        if let Some(gid) = group {
            let h = sizes
                .style(gid)
                .height
                .resolve(block_basis)
                .filter(|v| v.is_finite());
            if let Some(h) = h {
                let spanned = rows
                    .get(start..end)
                    .map_or(0.0, |span| span.iter().sum::<f32>())
                    + sy * (end - start).saturating_sub(1) as f32;
                if h > spanned + 1e-4 {
                    if let (Some(rows_span), Some(def_span)) =
                        (rows.get_mut(start..end), definite.get_mut(start..end))
                    {
                        distribute_row_extra(rows_span, def_span, h - spanned);
                    }
                }
                if let Some(def_span) = definite.get_mut(start..end) {
                    for slot in def_span {
                        *slot = true;
                    }
                }
            }
        }
        start = end;
    }
    let base_grid_border = pb_block
        + if rows.is_empty() {
            0.0
        } else {
            axis_positions(rows, &[], 0.0, sy, |_| false).1 + 2.0 * sy
        };
    // A height or a maximum height never makes a table shorter than its rows.
    let desired_grid = explicit_border_h.unwrap_or(base_grid_border);
    let target_grid_border = desired_grid
        .max(min_h)
        .min(max_h.max(min_h))
        .max(base_grid_border);
    if target_grid_border > base_grid_border + 1e-4 && !rows.is_empty() {
        let mut extra = target_grid_border - base_grid_border;
        if explicit_border_h.is_some() {
            let share_basis = target_grid_border - pb_block - 2.0 * sy;
            missing.clear();
            missing.extend(
                rows.iter()
                    .zip(row_percent.iter())
                    .map(|(row, percent)| (percent * share_basis - row).max(0.0)),
            );
            let asked: f32 = missing.iter().sum();
            if asked > 0.0 {
                let given = asked.min(extra);
                for (row, missing) in rows.iter_mut().zip(missing.iter()) {
                    *row += missing * given / asked;
                }
                extra -= given;
            }
            // A row that asks for a share stays out of the rest, even when its content is higher.
            for (definite, percent) in definite.iter_mut().zip(row_percent.iter()) {
                *definite |= *percent > 0.0;
            }
        }
        distribute_row_extra(rows, definite, extra);
        for slot in definite.iter_mut() {
            *slot = true;
        }
    }
    let grid_border_h = target_grid_border;
    let phys_table_size = PhysicalSize {
        width: border_box_width,
        height: grid_border_h,
    };
    let grid_border_top = top_total;
    let grid_top = grid_border_top + border[0] + padding[0];
    let grid_x = border[3] + padding[3] + sx;
    row_y.clear();
    row_y.extend(axis_positions(rows, &[], grid_top + sy, sy, |_| false).0);
    col_x.clear();
    col_x.extend(axis_positions(widths, &[], grid_x, sx, |_| false).0);

    let table_inline = specified_px(style.width);
    offsets.clear();
    offsets.extend(input.rows.iter().map(|row| {
        let group = row.group().map(|g| sizes.style(g));
        let (gx, gy) = group.map_or((0.0, 0.0), |s| {
            relative_offset_dir(s, table_inline, table_block, style.direction)
        });
        let group_block = group.and_then(|s| specified_px(s.height));
        let (rx, ry) = relative_offset_dir(
            sizes.style(row.item()),
            table_inline,
            group_block,
            style.direction,
        );
        (gx + rx, gy + ry)
    }));

    out.rects.clear();
    out.rects.resize(input.items, PhysicalRect::default());
    for (idx, cell) in input.cells.iter().enumerate() {
        let (ox, oy) = offsets.get(cell.row()).copied().unwrap_or((0.0, 0.0));
        let x = col_x.get(cell.col()).copied().unwrap_or(grid_x) + ox;
        let y = row_y.get(cell.row()).copied().unwrap_or(grid_top + sy) + oy;
        let cs = sizes.style(cell.item());
        let row_def = definite.get(cell.row()).copied().unwrap_or(false);
        let explicit_h = !cs.height.is_auto();
        let spanned = spanned_size(rows, &[], cell.row(), cell.row_span(), sy);
        let natural_at = natural.get(idx).copied().unwrap_or(0.0);
        let h = if row_def || !explicit_h || definite_width {
            spanned.max(natural_at)
        } else {
            natural_at
        };
        let row_block = input
            .rows
            .get(cell.row())
            .and_then(|row| specified_px(sizes.style(row.item()).height));
        let width = cell_width.get(idx).copied().unwrap_or(0.0);
        let (rel_x, rel_y) = relative_offset_table(cs, Some(width), row_block);
        let logical = LogicalRect {
            origin: LogicalPoint {
                inline: x + rel_x,
                block: y + rel_y,
            },
            size: LogicalSize {
                inline: width,
                block: h,
            },
        };
        let rect = logical.to_physical(phys_table_size, style.writing_mode, style.direction);
        if let Some(slot) = out.rects.get_mut(cell.item()) {
            *slot = rect;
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
        let group = input.rows.get(i).and_then(|row| row.group());
        let mut end = i + 1;
        while end < nrows && input.rows.get(end).and_then(|row| row.group()) == group {
            end += 1;
        }
        let (Some(&top), Some(&last_y), Some(&last_h)) =
            (row_y.get(i), row_y.get(end - 1), rows.get(end - 1))
        else {
            i = end;
            continue;
        };
        let bottom = last_y + last_h;
        let offset = group.map_or((0.0, 0.0), |g| {
            relative_offset_dir(sizes.style(g), table_inline, table_block, style.direction)
        });
        let group_rect = if group.is_some() {
            LogicalRect {
                origin: LogicalPoint {
                    inline: grid_x + offset.0,
                    block: top + offset.1,
                },
                size: LogicalSize {
                    inline: inline_width,
                    block: (bottom - top).max(0.0),
                },
            }
            .to_physical(phys_table_size, style.writing_mode, style.direction)
        } else {
            PhysicalRect::default()
        };
        if let Some(g) = group {
            if let Some(slot) = out.rects.get_mut(g) {
                *slot = group_rect;
            }
        }
        let Some(range_rows) = input.rows.get(i..end) else {
            i = end;
            continue;
        };
        for (r, row) in (i..end).zip(range_rows) {
            let Some(slot) = out.rects.get_mut(row.item()) else {
                continue;
            };
            let (ox, oy) = offsets.get(r).copied().unwrap_or((0.0, 0.0));
            let ry = row_y.get(r).copied().unwrap_or(0.0);
            let rh = rows.get(r).copied().unwrap_or(0.0);
            // `part_rects` takes the height of a row as the difference of its edges.
            *slot = LogicalRect {
                origin: LogicalPoint {
                    inline: grid_x + ox,
                    block: ry + oy,
                },
                size: LogicalSize {
                    inline: inline_width,
                    block: ((ry + rh) - ry).max(0.0),
                },
            }
            .to_physical(phys_table_size, style.writing_mode, style.direction);
        }
        i = end;
    }
    let grid_border_bottom = grid_border_top + grid_border_h;
    for (cap, rect) in input.captions.iter().zip(caption_rects.iter()) {
        if let Some(slot) = out.rects.get_mut(cap.item()) {
            let mut rect = *rect;
            if cap.bottom {
                rect.y += grid_border_bottom;
            }
            *slot = rect;
        }
    }

    // The baseline of the table comes from the first row that holds a cell.
    let mut table_baseline: Option<f32> = None;
    for r in 0..nrows {
        let (Some(&start), Some(&end)) = (row_start.get(r), row_start.get(r + 1)) else {
            continue;
        };
        if start == end {
            continue;
        }
        let (mut row_baseline, mut has_baseline) = (0.0f32, false);
        let mut first_block: Option<f32> = None;
        let mut content_end: Option<f32> = None;
        let Some(order) = row_order.get(start..end) else {
            continue;
        };
        for &idx in order {
            let Some(&cell) = input.cells.get(idx) else {
                continue;
            };
            let (Some(rect), Some(&natural_at), Some(&first_at)) =
                (out.rects.get(idx), natural.get(idx), first.get(idx))
            else {
                continue;
            };
            let block = rect.y;
            first_block = Some(first_block.map_or(block, |old| old.min(block)));
            let cs = sizes.style(cell.item());
            let p = padding_edges(cs, content_width);
            let b = cell_border(cs, collapsed, &cell_of(&cell));
            let cell_pb = cell_block_edges(p, b, style.writing_mode, style.direction);
            let end = block + rect.height - p[2] - b[2];
            content_end = Some(content_end.map_or(end, |old: f32| old.max(end)));
            if baseline_aligned(cs.vertical_align) {
                let baseline =
                    first_at.unwrap_or_else(|| (natural_at - (b[2] + p[2])).max(b[0] + p[0]));
                row_baseline = row_baseline.max(baseline);
                has_baseline |= first_at.is_some() || natural_at > cell_pb + 1e-4;
            }
        }
        table_baseline = Some(match first_block {
            Some(first_block) if has_baseline => first_block + row_baseline,
            _ => content_end.unwrap_or(
                row_y.get(r).copied().unwrap_or(0.0) + rows.get(r).copied().unwrap_or(0.0),
            ),
        });
        break;
    }
    out.block_size = grid_border_bottom + bottom_total;
    out.top = grid_border_top;
    out.inline_size = border_box_width;
    out.first_baseline = table_baseline;
    out.last_baseline = table_baseline;
    Ok(())
}

/// The columns of the table, and the smallest and largest border-box inline size it asks for.
fn measure_columns(
    input: &TableInput<'_>,
    sizes: &mut dyn ItemSizes,
    scratch: &mut TableScratch,
    out: &mut TableOut,
) -> (f32, f32) {
    let style = input.style;
    let collapsed = input.collapsed;
    let cell_of = |cell: &CellPart| Cell {
        box_id: input.table,
        row: cell.row(),
        col: cell.col(),
        row_span: cell.row_span(),
        col_span: cell.col_span(),
    };
    let (border, padding, sx, _) = table_edges(style, collapsed, input.basis);
    let bp = border[1] + border[3] + padding[1] + padding[3];
    let spacing = track_spacing(sx, input.cols);
    if let Some(cached) = scratch.cached.take() {
        let grid_min = cached.min_sum() + spacing;
        let grid_max_probe = cached.max_sum() + spacing;
        let fixed_layout =
            style.table_layout() == TableLayoutMode::Fixed && width_is_definite(style.width);
        let min_b = (if fixed_layout { 0.0 } else { grid_min }) + bp;
        let max_b = (grid_max_probe + bp).max(min_b);
        scratch.columns = cached;
        return (min_b, max_b);
    }
    let TableScratch {
        columns,
        singles,
        spanning,
        ..
    } = scratch;
    // The columns, in the order of `Run::columns`: the single cells first, then the wide ones.
    columns.min.clear();
    columns.min.resize(input.cols, 0.0);
    columns.max.clear();
    columns.max.resize(input.cols, 0.0);
    columns.fixed.clear();
    columns.fixed.resize(input.cols, false);
    columns.percent.clear();
    columns.percent.resize(input.cols, None);
    for i in 0..input.cols {
        match input
            .col_auto
            .get(i)
            .copied()
            .unwrap_or(LengthPctAuto::Auto)
        {
            LengthPctAuto::Px(width) => {
                if let Some(min) = columns.min.get_mut(i) {
                    *min = width.max(0.0);
                }
                if let Some(max) = columns.max.get_mut(i) {
                    *max = width.max(0.0);
                }
                if let Some(fixed) = columns.fixed.get_mut(i) {
                    *fixed = true;
                }
            }
            LengthPctAuto::Percent(percent) => columns.ask_percent(i, percent),
            _ => {}
        }
    }
    singles.clear();
    spanning.clear();
    for (idx, cell) in input.cells.iter().enumerate() {
        if cell.col_span() > 1 {
            spanning.push(idx);
        } else {
            singles.push(idx);
        }
    }
    stable_by(spanning, &mut |a: &usize, b: &usize| {
        input.cells[*a].col_span().cmp(&input.cells[*b].col_span())
    });
    for &idx in singles.iter().chain(spanning.iter()) {
        let Some(cell) = input.cells.get(idx) else {
            continue;
        };
        let cs = sizes.style(cell.item());
        let p = padding_edges(cs, 0.0);
        let b = cell_border(cs, collapsed, &cell_of(cell));
        let (min_inline, max_inline, inline_style) = (cs.min_width(), cs.max_width(), cs.width);
        let inset = p[1] + p[3] + b[1] + b[3];
        let content = sizes.intrinsic(cell.item());
        out.questions[0] += 1;
        let cs = sizes.style(cell.item());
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
        if cell.col_span() == 1 {
            if cell.col() < columns.min.len() {
                if let (Some(min_slot), Some(max_slot)) = (
                    columns.min.get_mut(cell.col()),
                    columns.max.get_mut(cell.col()),
                ) {
                    *min_slot = min_slot.max(min);
                    *max_slot = max_slot.max(max);
                }
                if width.is_some() {
                    if let Some(fixed) = columns.fixed.get_mut(cell.col()) {
                        *fixed = true;
                    }
                }
                if let Some(percent) = percent {
                    columns.ask_percent(cell.col(), percent);
                }
            }
            continue;
        }
        let end = (cell.col() + cell.col_span()).min(input.cols);
        let span_gap = sx * end.saturating_sub(cell.col()).saturating_sub(1) as f32;
        if cell.col() < end {
            if let Some(percent) = percent {
                columns.ask_percent_across(cell.col()..end, percent);
            }
            columns.ask_across(
                cell.col()..end,
                (min - span_gap).max(0.0),
                (max - span_gap).max(0.0),
                width.is_some(),
            );
        }
    }
    columns.finish();
    let grid_min = columns.min_sum() + spacing;
    let grid_max_probe = columns.max_sum() + spacing;
    let mut caption_min = 0.0f32;
    let mut caption_max = 0.0f32;
    for cap in input.captions {
        let cs = sizes.style(cap.item());
        let extra = caption_extra(cs, input.basis, false);
        let m = sizes.intrinsic(cap.item());
        out.questions[0] += 1;
        caption_min = caption_min.max(m.0.max(0.0) + extra);
        caption_max = caption_max.max(m.1.max(0.0) + extra);
    }
    let caption_cap = if input.cells.is_empty() {
        caption_max
    } else {
        caption_min
    };
    let fixed_layout =
        style.table_layout() == TableLayoutMode::Fixed && width_is_definite(style.width);
    let min_b = ((if fixed_layout { 0.0 } else { grid_min }) + bp).max(caption_min);
    let max_b = (grid_max_probe + bp).max(caption_cap).max(min_b);
    (min_b, max_b)
}

pub(super) fn intrinsic_with_columns(
    input: &TableInput<'_>,
    sizes: &mut dyn ItemSizes,
    scratch: &mut TableScratch,
) -> (f32, f32, Columns) {
    let mut out = TableOut::default();
    let sizes = measure_columns(input, &mut *sizes, scratch, &mut out);
    (sizes.0, sizes.1, scratch.columns.clone())
}

/// The name of a refusal, for the leaf reasons of the sweep.
pub(in crate::sweep) fn refusal_name(reason: Refusal) -> &'static str {
    REFUSALS
        .iter()
        .find(|(r, _)| *r == reason)
        .map_or("refused", |(_, name)| name)
}

/// What an item of a table is.
#[derive(Clone, Copy, Eq, PartialEq)]
pub(in crate::sweep) enum Kind {
    Cell,
    Row,
    Group,
    Caption,
}

/// The grid of one table in the index order of the kernel: cells, rows, groups, captions. The
/// structure that the grid was read from is dropped once the parts hold all that the kernel asks.
pub(in crate::sweep) struct TableParts {
    pub table: BoxId,
    pub cols: usize,
    pub collapsed: Option<Collapsed>,
    pub col_auto: Vec<LengthPctAuto>,
    pub col_fixed: Vec<LengthPctAuto>,
    pub cells: Vec<CellPart>,
    pub rows: Vec<RowPart>,
    pub captions: Vec<CaptionPart>,
    pub items: Vec<BoxId>,
    pub kinds: Vec<Kind>,
    /// The row index of an item, or `u32::MAX`; the cells of a table are its first items.
    pub row_of: Vec<u32>,
    /// Document order of each item, for the record order of the sweep.
    pub order: Vec<u32>,
    pub collapsed_rows: Vec<bool>,
    pub collapsed_cols: Vec<bool>,
}

/// What the kernel is asked besides the style of the table.
#[derive(Clone, Copy)]
pub(in crate::sweep) struct Ask {
    pub available: f32,
    pub basis: f32,
    pub pct_block: Option<f32>,
    pub imposed: Option<f32>,
    pub quirks: bool,
}

/// The question a table is asked in a parent's constraint space, as `layout_table` asks it.
pub(in crate::sweep) fn ask(space: &ConstraintSpace, style: &BoxStyle, is_item: bool) -> Ask {
    let available = space
        .fixed_inline
        .unwrap_or(space.available.inline)
        .max(0.0);
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let collapse = style.border_collapse() == BorderCollapse::Collapse;
    let imposed = space
        .used_inline
        .filter(|_| {
            matches!(
                style.width,
                LengthPctAuto::Percent(_) | LengthPctAuto::Calc { .. }
            ) || is_item
        })
        .map(|used| {
            let edges = if collapse && is_item {
                let own = edges(style.border);
                let p = padding_edges(style, basis);
                own[1] + own[3] + p[1] + p[3]
            } else {
                let (border, padding, ..) = table_edges(style, None, basis);
                border[1] + border[3] + padding[1] + padding[3]
            };
            used.max(0.0) + edges
        });
    Ask {
        available,
        basis,
        pct_block: space.pct_block,
        imposed,
        quirks: space.quirks_mode,
    }
}

impl TableParts {
    /// Gather the grid of `table`. `None` when a part has no style or the table has no grid.
    pub(in crate::sweep) fn new(
        boxes: &BoxTree,
        doc: Option<&Document>,
        table: BoxId,
    ) -> Option<Self> {
        let table = effective_table(boxes, table);
        let style = boxes.style(table)?;
        let structure = collect_structure(boxes, doc, table, false);
        let collapsed = (style.border_collapse() == BorderCollapse::Collapse)
            .then(|| Collapsed::build(boxes, doc, table, &structure));
        let cols = structure.cols;
        let col_auto: Vec<LengthPctAuto> = (0..cols)
            .map(|i| column_width(boxes, &structure, i, false))
            .collect();
        let mut col_fixed = vec![LengthPctAuto::Auto; cols];
        for &(col, id) in &structure.col_specs {
            let Some(slot) = col_fixed.get_mut(col) else {
                continue;
            };
            if matches!(*slot, LengthPctAuto::Auto) {
                if let Some(width) = boxes.style(id).map(|s| s.width) {
                    if matches!(
                        width,
                        LengthPctAuto::Px(_)
                            | LengthPctAuto::Percent(_)
                            | LengthPctAuto::Calc { .. }
                    ) {
                        *slot = width;
                    }
                }
            }
        }
        let mut cells: Vec<CellPart> = Vec::with_capacity(structure.cells.len());
        for (item, cell) in structure.cells.iter().enumerate() {
            boxes.style(cell.box_id)?;
            cells.push(CellPart {
                item: item as u32,
                row: cell.row as u32,
                col: cell.col as u32,
                row_span: cell.row_span as u16,
                col_span: cell.col_span as u16,
            });
        }
        if structure
            .rows
            .iter()
            .any(|&(rid, _)| !rid.is_some_and(|id| boxes.style(id).is_some()))
        {
            return None;
        }
        for &id in structure
            .top_caps
            .iter()
            .chain(structure.bottom_caps.iter())
        {
            boxes.style(id)?;
        }
        let cap_count = structure.top_caps.len() + structure.bottom_caps.len();
        // The number of group items the rows below create, so the item lists allocate once.
        let mut groups = 0usize;
        let mut seen: Option<BoxId> = None;
        for &(_, gid) in &structure.rows {
            let Some(gid) = gid.filter(|id| boxes.style(*id).is_some()) else {
                continue;
            };
            if seen != Some(gid) {
                groups += 1;
                seen = Some(gid);
            }
        }
        let room = structure.cells.len() + structure.rows.len() + groups + cap_count;
        let mut items: Vec<BoxId> = Vec::with_capacity(room);
        items.extend(structure.cells.iter().map(|cell| cell.box_id));
        let mut kinds: Vec<Kind> = Vec::with_capacity(room);
        kinds.resize(items.len(), Kind::Cell);
        let mut rows: Vec<RowPart> = Vec::with_capacity(structure.rows.len());
        let mut row_ids = structure.rows.iter().filter_map(|&(rid, _)| rid);
        let mut last_group: Option<(BoxId, usize)> = None;
        let mut next = items.len();
        for &(_, gid) in &structure.rows {
            let row_item = next;
            next += 1;
            let fresh = next;
            let group = gid.filter(|id| boxes.style(*id).is_some()).and_then(|gid| {
                if let Some((_, item)) = last_group.filter(|(known, _)| *known == gid) {
                    return Some((item, None));
                }
                next += 1;
                last_group = Some((gid, fresh));
                Some((fresh, Some(gid)))
            });
            rows.push(RowPart {
                item: row_item as u32,
                group: group.map_or(u32::MAX, |(item, _)| item as u32),
            });
            kinds.push(Kind::Row);
            let new = group.and_then(|(_, new)| new);
            if new.is_some() {
                kinds.push(Kind::Group);
            }
            if let Some(rid) = row_ids.next() {
                items.push(rid);
                if let Some(gid) = new {
                    items.push(gid);
                }
            }
        }
        let base = items.len();
        let mut captions: Vec<CaptionPart> = Vec::with_capacity(cap_count);
        for i in 0..structure.top_caps.len() {
            captions.push(CaptionPart {
                item: (base + i) as u32,
                bottom: false,
            });
        }
        for i in 0..structure.bottom_caps.len() {
            captions.push(CaptionPart {
                item: (base + structure.top_caps.len() + i) as u32,
                bottom: true,
            });
        }
        items.extend(structure.top_caps.iter().copied());
        items.extend(structure.bottom_caps.iter().copied());
        kinds.extend(std::iter::repeat(Kind::Caption).take(cap_count));
        let mut by_id: Vec<u32> = (0..items.len() as u32).collect();
        stable_by(&mut by_id, &mut |a: &u32, b: &u32| {
            copy_at(&items, *a as usize, table).cmp(&copy_at(&items, *b as usize, table))
        });
        let mut order: Vec<u32> = (0..items.len() as u32).collect();
        // Walk only this table's own rows, groups and captions, not nested table subtrees.
        let mut stack = vec![table];
        let mut counter = 0u32;
        while let Some(id) = stack.pop() {
            let Some(node) = boxes.get(id) else {
                continue;
            };
            if id != table && node.parent.is_some() {
                if let Some(sibling) = node.next_sibling {
                    stack.push(sibling);
                }
            }
            let mut descend = true;
            if let Ok(pos) =
                by_id.binary_search_by_key(&id, |&index| copy_at(&items, index as usize, table))
            {
                let index = copy_at(&by_id, pos, u32::MAX) as usize;
                if let Some(slot) = order.get_mut(index) {
                    *slot = counter;
                }
                counter += 1;
                descend = !matches!(kinds.get(index), Some(Kind::Cell | Kind::Caption));
            }
            if descend {
                if let Some(child) = node.first_child {
                    stack.push(child);
                }
            }
        }
        let mut row_of: Vec<u32> = vec![u32::MAX; items.len()];
        for (index, row) in rows.iter().enumerate() {
            if let Some(slot) = row_of.get_mut(row.item as usize) {
                *slot = index as u32;
            }
        }
        let collapsed_rows = structure.collapsed_rows;
        let collapsed_cols = structure.collapsed_cols;
        Some(Self {
            table,
            cols,
            collapsed,
            col_auto,
            col_fixed,
            cells,
            rows,
            captions,
            items,
            kinds,
            row_of,
            order,
            collapsed_rows,
            collapsed_cols,
        })
    }

    pub(in crate::sweep) fn input<'a>(&'a self, style: &'a BoxStyle, ask: Ask) -> TableInput<'a> {
        TableInput {
            style,
            available: ask.available,
            content_block: None,
            pct_block: ask.pct_block,
            basis: ask.basis,
            imposed: ask.imposed,
            quirks: ask.quirks,
            cols: self.cols,
            items: self.items.len(),
            cells: &self.cells,
            rows: &self.rows,
            captions: &self.captions,
            collapsed: self.collapsed.as_ref(),
            table: self.table,
            col_auto: &self.col_auto,
            col_fixed: &self.col_fixed,
            collapsed_tracks: self.collapsed_rows.iter().any(|&v| v)
                || self.collapsed_cols.iter().any(|&v| v),
        }
    }

    pub(in crate::sweep) fn kind_of(id: BoxId, boxes: &BoxTree) -> BoxKind {
        let table = effective_table(boxes, id);
        boxes.get(table).map_or(BoxKind::Block, |node| node.kind)
    }
}
