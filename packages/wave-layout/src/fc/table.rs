// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Tables Level 3 sizing, border models, and grid layout.

use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::LayoutCtx;
use crate::fragment::FragmentInit;
use crate::geometry::{Direction, IntrinsicSizes, PhysicalEdges, PhysicalRect, PhysicalSize};
use crate::style_extract::{
    BorderCollapse, BoxSizing, BoxStyle, CaptionSide, FloatSide, LengthPctAuto, OverflowMode,
    PositionKind, TableLayoutMode,
};
use crate::{BoxId, FragmentId};
type Ctx<'a> = LayoutCtx<'a>;
type E4 = [f32; 4];
const MAX_SPAN: usize = 1000;
const MAX_COLUMNS: usize = 1024;
const MAX_SEGMENTS: usize = 100_000;
#[derive(Clone, Copy, Debug)]
struct Cell {
    box_id: BoxId,
    row: usize,
    col: usize,
    row_span: usize,
    col_span: usize,
}
#[derive(Default)]
struct Structure {
    rows: Vec<(Option<BoxId>, Option<BoxId>)>,
    cells: Vec<Cell>,
    top_caps: Vec<BoxId>,
    bottom_caps: Vec<BoxId>,
    cols: usize,
}
#[derive(Default)]
struct OccGrid {
    cells: Vec<bool>,
    cols: usize,
    rows: usize,
}
impl OccGrid {
    fn len(&self) -> usize {
        self.rows
    }
    fn ensure_rows(&mut self, rows: usize, cols: usize) {
        let new_cols = self.cols.max(cols);
        let new_rows = self.rows.max(rows);
        if new_cols == self.cols {
            if new_rows != self.rows {
                self.cells.resize(new_rows * new_cols, false);
                self.rows = new_rows;
            }
            return;
        }
        let mut next = vec![false; new_rows * new_cols];
        if self.cols > 0 {
            for row in 0..self.rows {
                let old_start = row * self.cols;
                let new_start = row * new_cols;
                next[new_start..new_start + self.cols]
                    .copy_from_slice(&self.cells[old_start..old_start + self.cols]);
            }
        }
        self.cells = next;
        self.cols = new_cols;
        self.rows = new_rows;
    }
    fn is_occupied(&self, row: usize, col: usize) -> bool {
        if row >= self.rows || col >= self.cols {
            return false;
        }
        self.cells
            .get(row * self.cols + col)
            .copied()
            .unwrap_or(false)
    }
    fn mark(&mut self, row: usize, col_start: usize, col_end: usize) {
        if row >= self.rows || self.cols == 0 {
            return;
        }
        let end = col_end.min(self.cols);
        if col_start >= end {
            return;
        }
        let start = row * self.cols + col_start;
        let stop = row * self.cols + end;
        if let Some(slice) = self.cells.get_mut(start..stop) {
            for cell in slice {
                *cell = true;
            }
        }
    }
}
#[derive(Default)]
struct Collapsed {
    h: Vec<f32>,
    v: Vec<f32>,
    rows: usize,
    cols: usize,
}
#[rustfmt::skip]
impl Collapsed {
    fn build(boxes: &BoxTree, table: BoxId, st: &Structure) -> Self {
        let (rows, cols) = (st.rows.len(), st.cols);
        if rows == 0 || cols == 0 || (rows + 1) * cols + rows * (cols + 1) > MAX_SEGMENTS { return Self::default(); }
        let mut g = Self { h: vec![0.0; (rows + 1) * cols], v: vec![0.0; rows * (cols + 1)], rows, cols };
        let tb = border_of(boxes, Some(table));
        for c in 0..cols { offer(&mut g.h, c, tb[0]); offer(&mut g.h, rows * cols + c, tb[2]); }
        for r in 0..rows {
            offer(&mut g.v, r * (cols + 1), tb[3]);
            offer(&mut g.v, r * (cols + 1) + cols, tb[1]);
            let (rid, gid) = st.rows[r];
            let (rb, gb) = (border_of(boxes, rid), border_of(boxes, gid));
            let gs = r == 0 || st.rows[r - 1].1 != gid;
            let ge = r + 1 == rows || st.rows[r + 1].1 != gid;
            let top = rb[0].max(if gs { gb[0] } else { 0.0 });
            let bottom = rb[2].max(if ge { gb[2] } else { 0.0 });
            for c in 0..cols { offer(&mut g.h, r * cols + c, top); offer(&mut g.h, (r + 1) * cols + c, bottom); }
            offer(&mut g.v, r * (cols + 1), rb[3].max(gb[3]));
            offer(&mut g.v, r * (cols + 1) + cols, rb[1].max(gb[1]));
        }
        for cell in &st.cells {
            let b = border_of(boxes, Some(cell.box_id));
            let (re, ce) = ((cell.row + cell.row_span).min(rows), (cell.col + cell.col_span).min(cols));
            for r in cell.row..re { offer(&mut g.v, r * (cols + 1) + cell.col, b[3]); offer(&mut g.v, r * (cols + 1) + ce, b[1]); }
            for c in cell.col..ce { offer(&mut g.h, cell.row * cols + c, b[0]); offer(&mut g.h, re * cols + c, b[2]); }
        }
        g
    }
    fn outer(&self) -> E4 {
        if self.rows == 0 || self.cols == 0 { return [0.0; 4]; }
        let (cols, rows) = (self.cols, self.rows);
        let h = |l: usize| (0..cols).map(|c| self.h[l * cols + c]).fold(0.0, f32::max);
        let v = |l: usize| (0..rows).map(|r| self.v[r * (cols + 1) + l]).fold(0.0, f32::max);
        [h(0), v(cols), h(rows), v(0)]
    }
    fn cell_edges(&self, cell: &Cell) -> E4 {
        let (cols, re) = (self.cols, (cell.row + cell.row_span).min(self.rows));
        let ce = (cell.col + cell.col_span).min(self.cols);
        let h = |l: usize| (cell.col..ce).map(|c| self.h[l * cols + c]).fold(0.0, f32::max);
        let v = |l: usize| (cell.row..re).map(|r| self.v[r * (cols + 1) + l]).fold(0.0, f32::max);
        [h(cell.row) * 0.5, v(ce) * 0.5, h(re) * 0.5, v(cell.col) * 0.5]
    }
}
struct CellPlan {
    cell: Cell,
    natural: f32,
    padding: E4,
    border: E4,
    width: f32,
    frag: Option<FragmentId>,
}
#[derive(Clone, Copy)]
struct CapPlan {
    id: BoxId,
    margin: E4,
    padding: E4,
    border: E4,
    width: f32,
    height: f32,
    y: f32,
    frag: Option<FragmentId>,
}
struct Run<'a, 'b, 'c> {
    ctx: &'a mut Ctx<'b>,
    boxes: &'b BoxTree,
    space: &'c ConstraintSpace,
    exclusions: ExclusionSpace,
}
#[rustfmt::skip]
impl<'a, 'b, 'c> Run<'a, 'b, 'c> {
    fn basis(&self) -> f32 { self.space.pct_inline.unwrap_or(self.space.available.inline).max(0.0) }
    fn columns(&mut self, st: &Structure, col: Option<&Collapsed>, basis: f32) -> (Vec<f32>, Vec<f32>) {
        let (boxes, space) = (self.boxes, self.space);
        let mut out = (vec![0.0f32; st.cols], vec![0.0f32; st.cols]);
        for pass in 0..2 {
        for (cell, style) in st.cells.iter().filter_map(|c| style_of(boxes, c.box_id).map(|s| (c, s))) {
            if (cell.col_span == 1) != (pass == 0) { continue; }
            let p = padding_edges(style, basis);
            let b = cell_border(style, col, cell);
            let inset = p[1] + p[3] + b[1] + b[3];
            let m = self.ctx.measure_intrinsic(cell.box_id, space);
            let min = (m.min_content.max(0.0) + inset).max(inset);
            let mut max = m.max_content.max(0.0) + inset;
            if let Some(w) = style.width.resolve(Some(basis)) { max = max.max(box_border_size(style, w.max(0.0), inset)); }
            let max = max.max(min);
            if cell.col_span == 1 {
                out.0[cell.col] = out.0[cell.col].max(min);
                out.1[cell.col] = out.1[cell.col].max(max);
                continue;
            }
            let end = (cell.col + cell.col_span).min(st.cols);
            if cell.col < end { distribute(&mut out.0[cell.col..end], min); distribute(&mut out.1[cell.col..end], max); }
        }
        }
        for i in 0..st.cols { out.1[i] = out.1[i].max(out.0[i]); }
        out
    }
    fn fixed(&self, st: &Structure, col: Option<&Collapsed>, grid: f32, basis: f32) -> Vec<f32> {
        let boxes = self.boxes;
        let mut w: Vec<Option<f32>> = vec![None; st.cols];
        for (cell, style) in st.cells.iter().filter_map(|c| style_of(boxes, c.box_id).map(|s| (c, s))) {
            if cell.row != 0 || cell.col_span != 1 { continue; }
            let Some(raw) = style.width.resolve(Some(grid.max(0.0))) else { continue };
            let p = padding_edges(style, basis);
            let b = cell_border(style, col, cell);
            let inset = p[1] + p[3] + b[1] + b[3];
            let target = box_border_size(style, raw.max(0.0), inset).max(inset);
            w[cell.col] = Some(w[cell.col].map_or(target, |o| o.max(target)));
        }
        let fixed: f32 = w.iter().filter_map(|v| *v).sum();
        let auto = w.iter().filter(|v| v.is_none()).count();
        let share = if auto > 0 { (grid - fixed).max(0.0) / auto as f32 } else { 0.0 };
        w.into_iter().map(|v| v.unwrap_or(share).max(0.0)).collect()
    }
    fn leaf_space(&self, width: f32, p: E4, b: E4) -> ConstraintSpace {
        let inset = p[1] + p[3] + b[1] + b[3];
        let content = (width - inset).max(0.0);
        let mut child = self.space.clone();
        child.available.inline = content;
        child.pct_inline = Some(content);
        child.fixed_inline = Some(content);
        child.fixed_block = None;
        child.is_new_bfc = true;
        child
    }
    fn layout_leaf_at(&mut self, id: BoxId, width: f32, p: E4, b: E4, abs_y: f32) -> FragmentId {
        let mut child = self.leaf_space(width, p, b);
        child.abs_block_y = abs_y;
        self.ctx.layout_child(id, &child, &mut self.exclusions)
    }
    fn plan_captions(&mut self, caps: &[BoxId], content: f32) -> Vec<CapPlan> {
        let boxes = self.boxes;
        let mut laid = Vec::with_capacity(caps.len());
        for (id, style) in caps.iter().filter_map(|id| style_of(boxes, *id).map(|s| (*id, s))) {
            let (p, b, m) = (padding_edges(style, content), edges(style.border), margin_edges(style.margin, content));
            let inset = p[1] + p[3] + b[1] + b[3];
            let auto_w = (content - m[1] - m[3]).max(0.0);
            let width = match style.width.resolve(Some(content)) {
                Some(v) => box_border_size(style, v.max(0.0), inset),
                None => auto_w.max(inset),
            };
            laid.push(CapPlan { id, margin: m, padding: p, border: b, width, height: 0.0, y: 0.0, frag: None });
        }
        laid
    }
    fn layout_captions(&mut self, caps: &mut [CapPlan], start_y: f32) {
        let mut cursor = start_y;
        for cap in caps.iter_mut() {
            cursor += cap.margin[0];
            cap.y = cursor;
            let abs_y = self.space.abs_block_y + cap.y;
            let frag = self.layout_leaf_at(cap.id, cap.width, cap.padding, cap.border, abs_y);
            cap.frag = Some(frag);
            cap.height = self.ctx.fragments.get(frag).map_or(0.0, |f| f.border_rect.height);
            cursor += cap.height + cap.margin[2];
        }
    }
    fn plan_cells(&mut self, st: &Structure, col: Option<&Collapsed>, widths: &[f32], sx: f32) -> Vec<CellPlan> {
        let boxes = self.boxes;
        let mut laid = Vec::with_capacity(st.cells.len());
        for (cell, style) in st.cells.iter().filter_map(|c| style_of(boxes, c.box_id).map(|s| (c, s))) {
            let width = spanned_size(widths, cell.col, cell.col_span, sx);
            let b = cell_border(style, col, cell);
            let p = padding_edges(style, width);
            laid.push(CellPlan { cell: *cell, natural: 0.0, padding: p, border: b, width, frag: None });
        }
        laid
    }
    fn row_offsets(&self, st: &Structure, table: &BoxStyle, width: f32) -> Vec<(f32, f32)> {
        let boxes = self.boxes;
        let wb = Some(width);
        let hb = table.height.resolve(self.space.pct_block.or(Some(self.space.available.block)));
        let dir = table.direction;
        let rel = |s: &BoxStyle, hb: Option<f32>| -> (f32, f32) {
            if s.position != PositionKind::Relative { return (0.0, 0.0); }
            let [top, right, bottom, left] = s.inset;
            let (l, r) = (left.resolve(wb), right.resolve(wb));
            let (t, b) = (top.resolve(hb), bottom.resolve(hb));
            let x = match dir { Direction::Rtl => r.map(|v| -v).or(l), Direction::Ltr => l.or(r.map(|v| -v)) };
            (x.unwrap_or(0.0), t.or(b.map(|v| -v)).unwrap_or(0.0))
        };
        st.rows.iter().map(|&(rid, gid)| {
            let group = gid.and_then(|id| style_of(boxes, id));
            let gh = group.and_then(|s| s.height.resolve(hb));
            let (gx, gy) = group.map_or((0.0, 0.0), |s| rel(s, hb));
            let row = rid.and_then(|id| style_of(boxes, id));
            let (rx, ry) = row.map_or((0.0, 0.0), |s| rel(s, gh.or(hb)));
            (gx + rx, gy + ry)
        }).collect()
    }
    fn row_heights(&self, st: &Structure, laid: &[CellPlan], sy: f32) -> Vec<f32> {
        let boxes = self.boxes;
        let mut heights = vec![0.0f32; st.rows.len()];
        let block = self.space.pct_block.or(Some(self.space.available.block));
        for (i, &(rid, _)) in st.rows.iter().enumerate() {
            let h = rid.and_then(|id| style_of(boxes, id)).and_then(|s| s.height.resolve(block));
            heights[i] = heights[i].max(h.unwrap_or(0.0).max(0.0));
        }
        for cell in laid.iter().filter(|c| c.cell.row_span == 1) {
            let row = cell.cell.row;
            heights[row] = heights[row].max(cell.natural);
        }
        for cell in laid.iter().filter(|c| c.cell.row_span > 1) {
            let (row, end) = (cell.cell.row, (cell.cell.row + cell.cell.row_span).min(heights.len()));
            if row >= end { continue; }
            let spanned = heights[row..end].iter().sum::<f32>() + sy * (end - row - 1) as f32;
            if cell.natural <= spanned { continue; }
            let share = (cell.natural - spanned) / (end - row) as f32;
            for slot in &mut heights[row..end] { *slot += share; }
        }
        heights
    }
}
/// Measure the table's content-box min-content and max-content inline sizes.
#[rustfmt::skip]
pub fn measure_table(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
    let boxes = ctx.boxes;
    let Some(table) = boxes.get(box_id) else { return IntrinsicSizes::default() };
    let table_style = boxes.style_by_id(table.style_id);
    let st = collect_structure(boxes, box_id);
    let collapse = table_style.border_collapse == BorderCollapse::Collapse;
    let collapsed = collapse.then(|| Collapsed::build(boxes, box_id, &st));
    let mut run = Run { ctx, boxes, space, exclusions: ExclusionSpace::new() };
    let basis = run.basis();
    let cols = run.columns(&st, collapsed.as_ref(), basis);
    let sx = if collapse { 0.0 } else { table_style.border_spacing.0 };
    let spacing = sx * (st.cols as f32 + 1.0);
    let mut min = cols.0.iter().sum::<f32>() + spacing;
    let mut max = cols.1.iter().sum::<f32>() + spacing;
    for caption in st.top_caps.iter().chain(&st.bottom_caps) {
        let m = run.ctx.measure_intrinsic(*caption, space);
        let Some(style) = style_of(boxes, *caption) else { continue };
        let extra = caption_extra(style, basis);
        min = min.max(m.min_content.max(0.0) + extra);
        max = max.max(m.max_content.max(0.0) + extra);
    }
    IntrinsicSizes { min_content: min, max_content: max.max(min) }
}
/// Lay out a table into its grid, captions, and cells.
#[rustfmt::skip]
pub fn layout_table(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace) -> FragmentId {
    let boxes = ctx.boxes;
    let Some(table) = boxes.get(box_id) else { return ctx.layout_child(box_id, space, &mut ExclusionSpace::new()); };
    let style = boxes.style_by_id(table.style_id);
    let st = collect_structure(boxes, box_id);
    let collapse = style.border_collapse == BorderCollapse::Collapse;
    let collapsed = collapse.then(|| Collapsed::build(boxes, box_id, &st));
    let mut run = Run { ctx, boxes, space, exclusions: ExclusionSpace::new() };
    let basis = run.basis();
    let (border, padding, sx, sy) = table_edges(style, collapsed.as_ref(), basis);
    let cols = run.columns(&st, collapsed.as_ref(), basis);
    let spacing = sx * (st.cols as f32 + 1.0);
    let (grid_min, grid_max) = (cols.0.iter().sum::<f32>() + spacing, cols.1.iter().sum::<f32>() + spacing);
    let bp = border[1] + border[3] + padding[1] + padding[3];
    let avail = space.fixed_inline.unwrap_or(space.available.inline).max(0.0);
    let (min_b, max_b) = (grid_min + bp, grid_max + bp);
    let border_box_width = match style.width.resolve(Some(basis)) {
        Some(w) => box_border_size(style, w.max(0.0), bp),
        None => max_b.min(avail.max(min_b)).max(min_b),
    };
    let content_width = (border_box_width - bp).max(0.0);
    let grid_avail = (content_width - spacing).max(0.0);
    let widths = match style.table_layout {
        TableLayoutMode::Fixed => run.fixed(&st, collapsed.as_ref(), grid_avail, content_width),
        TableLayoutMode::Auto => auto_widths(&cols, grid_avail),
    };
    let margin = margin_edges(style.margin, basis);
    let r0 = rect(0.0, 0.0, border_box_width, 0.0);
    let absolute = matches!(style.position, PositionKind::Absolute | PositionKind::Fixed);
    let table_frag = run.ctx.fragments.alloc_fragment(
        FragmentInit::new(box_id, table.node_id, r0)
            .padding(pe(padding))
            .border(pe(border))
            .margin(pe(margin))
            .z_index(style.z_index)
            .stacking_context(style.z_index.is_some() || style.opacity < 1.0 || style.has_transform || style.has_backdrop_filter)
            .positioned(style.position != PositionKind::Static)
            .float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !absolute)
            .clips_overflow(!matches!(style.overflow_x, OverflowMode::Visible) || !matches!(style.overflow_y, OverflowMode::Visible)),
    );
    let offsets = run.row_offsets(&st, style, border_box_width);
    let (left, top) = (border[3] + padding[3], border[0] + padding[0]);
    let mut top_caps = run.plan_captions(&st.top_caps, content_width);
    run.layout_captions(&mut top_caps, top);
    let total = |caps: &[CapPlan]| caps.iter().map(|c| c.margin[0] + c.height + c.margin[2]).sum::<f32>();
    let top_total = total(&top_caps);
    let mut bottom_caps = run.plan_captions(&st.bottom_caps, content_width);
    let mut laid = run.plan_cells(&st, collapsed.as_ref(), &widths, sx);
    let (grid_top, grid_x) = (top + top_total, left + sx);
    let col_x = axis_positions(&widths, grid_x, sx);
    let block_basis = space.pct_block.or(Some(space.available.block));
    let mut row_heights = vec![0.0f32; st.rows.len()];
    for (i, &(rid, _)) in st.rows.iter().enumerate() {
        let h = rid.and_then(|id| style_of(boxes, id)).and_then(|s| s.height.resolve(block_basis));
        row_heights[i] = h.unwrap_or(0.0).max(0.0);
    }
    let mut row_cells: Vec<Vec<usize>> = vec![Vec::new(); st.rows.len()];
    for (idx, lc) in laid.iter().enumerate() {
        if lc.cell.row < row_cells.len() { row_cells[lc.cell.row].push(idx); }
    }
    let mut row_y = grid_top + sy;
    for row_idx in 0..st.rows.len() {
        let (_, oy) = offsets.get(row_idx).copied().unwrap_or((0.0, 0.0));
        for &idx in &row_cells[row_idx] {
            let cell = laid[idx].cell;
            let abs_y = space.abs_block_y + row_y + oy;
            let frag = run.layout_leaf_at(cell.box_id, laid[idx].width, laid[idx].padding, laid[idx].border, abs_y);
            let natural = run.ctx.fragments.get(frag).map_or(0.0, |f| f.border_rect.height);
            laid[idx].frag = Some(frag);
            laid[idx].natural = natural;
            if cell.row_span == 1 { row_heights[row_idx] = row_heights[row_idx].max(natural); }
        }
        row_y += row_heights[row_idx] + sy;
    }
    let rows = run.row_heights(&st, &laid, sy);
    let row_y = axis_positions(&rows, grid_top + sy, sy);
    let grid_h = if st.rows.is_empty() { 0.0 } else { rows.iter().sum::<f32>() + sy * (st.rows.len() as f32 + 1.0) };
    run.layout_captions(&mut bottom_caps, top + top_total + grid_h);
    let bottom_total = total(&bottom_caps);
    place_captions(run.ctx, table_frag, &top_caps, left);
    for lc in &laid {
        let cell = lc.cell;
        let (ox, oy) = offsets.get(cell.row).copied().unwrap_or((0.0, 0.0));
        let x = col_x.get(cell.col).copied().unwrap_or(grid_x) + ox;
        let y = row_y.get(cell.row).copied().unwrap_or(grid_top + sy) + oy;
        let w = lc.width;
        let h = spanned_size(&rows, cell.row, cell.row_span, sy).max(lc.natural);
        let Some(frag) = lc.frag else { continue };
        place_fragment(run.ctx, frag, rect(x, y, w, h), lc.padding, lc.border, [0.0; 4]);
        run.ctx.fragments.append_child(table_frag, frag);
    }
    place_captions(run.ctx, table_frag, &bottom_caps, left);
    let height = border[0] + padding[0] + top_total + grid_h + bottom_total + padding[2] + border[2];
    let r = rect(0.0, 0.0, border_box_width, height);
    if let Some(f) = run.ctx.fragments.get_mut(table_frag) {
        f.border_rect = r;
    }
    run.ctx.fragments.set_ink_overflow(table_frag, r);
    run.ctx.fragments.set_scroll_overflow(table_frag, size(r.width, r.height));
    table_frag
}
#[rustfmt::skip]
fn collect_structure(boxes: &BoxTree, table: BoxId) -> Structure {
    let mut st = Structure::default();
    let mut ordered = Vec::new();
    for child in boxes.children(table) {
        let Some(node) = boxes.get(child) else { continue };
        match node.kind {
            BoxKind::TableCaption => if boxes.style_by_id(node.style_id).caption_side == CaptionSide::Bottom { st.bottom_caps.push(child) } else { st.top_caps.push(child) },
            BoxKind::TableHeaderGroup => ordered.push((0u8, child)),
            BoxKind::TableFooterGroup => ordered.push((2u8, child)),
            BoxKind::TableRowGroup | BoxKind::TableRow => ordered.push((1u8, child)),
            _ => {}
        }
    }
    ordered.sort_by_key(|&(k, _)| k);
    let mut occ = OccGrid::default();
    for (_, child) in ordered {
        let Some(node) = boxes.get(child) else { continue };
        if node.kind == BoxKind::TableRow {
            let row = st.rows.len();
            st.rows.push((Some(child), None));
            add_row_cells(boxes, &mut st, &mut occ, row, child);
            continue;
        }
        for rc in boxes.children(child) {
            if boxes.get(rc).map(|n| n.kind) != Some(BoxKind::TableRow) { continue; }
            let row = st.rows.len();
            st.rows.push((Some(rc), Some(child)));
            add_row_cells(boxes, &mut st, &mut occ, row, rc);
        }
    }
    let count = st.rows.len().max(occ.len());
    st.rows.resize(count, (None, None)); st
}
#[rustfmt::skip]
fn add_row_cells(boxes: &BoxTree, st: &mut Structure, occ: &mut OccGrid, row: usize, rid: BoxId) {
    for child in boxes.children(rid) {
        if boxes.get(child).map(|n| n.kind) == Some(BoxKind::TableCell) { place_cell(boxes, st, occ, row, child); }
    }
}
#[rustfmt::skip]
fn place_cell(boxes: &BoxTree, st: &mut Structure, occ: &mut OccGrid, row: usize, id: BoxId) {
    let Some(node) = boxes.get(id) else { return };
    let meta = boxes.meta_of(node);
    let cs = usize::from(meta.col_span.max(1)).clamp(1, MAX_SPAN);
    let rs = usize::from(meta.row_span.max(1)).clamp(1, MAX_SPAN);
    let limit = MAX_COLUMNS.saturating_sub(cs);
    let mut col = 0;
    while col <= limit && (col..col + cs).any(|c| occ.is_occupied(row, c)) { col += 1; }
    let col_end = (col + cs).min(MAX_COLUMNS);
    occ.ensure_rows(row + rs, col_end);
    for r in row..row + rs { occ.mark(r, col, col_end); }
    st.cols = st.cols.max(col_end);
    st.cells.push(Cell { box_id: id, row, col, row_span: rs, col_span: col_end - col });
}
#[rustfmt::skip]
fn distribute(cols: &mut [f32], required: f32) {
    let sum: f32 = cols.iter().sum();
    if cols.is_empty() || required <= sum { return; }
    let share = (required - sum) / cols.len() as f32;
    for col in cols { *col += share; }
}
#[rustfmt::skip]
fn auto_widths(cols: &(Vec<f32>, Vec<f32>), available: f32) -> Vec<f32> {
    let (mins, maxs) = cols;
    let count = mins.len();
    if count == 0 { return Vec::new(); }
    let (sum_min, sum_max) = (mins.iter().sum::<f32>(), maxs.iter().sum::<f32>());
    if available <= sum_min { return mins.clone(); }
    if available <= sum_max {
        let extra = available - sum_min;
        let room = (sum_max - sum_min).max(0.0);
        if room > 0.0 { return mins.iter().zip(maxs).map(|(&a, &b)| a + extra * (b - a) / room).collect(); }
        return mins.iter().map(|&a| a + extra / count as f32).collect();
    }
    let leftover = available - sum_max;
    if sum_max > 0.0 { return maxs.iter().map(|&b| b + leftover * b / sum_max).collect(); }
    vec![leftover / count as f32; count]
}
#[rustfmt::skip]
fn table_edges(style: &BoxStyle, col: Option<&Collapsed>, basis: f32) -> (E4, E4, f32, f32) {
    let (padding, sx, sy) = match style.border_collapse {
        BorderCollapse::Collapse => ([0.0; 4], 0.0, 0.0),
        BorderCollapse::Separate => (padding_edges(style, basis), style.border_spacing.0, style.border_spacing.1),
    };
    let border = col.map_or_else(|| edges(style.border), |g| g.outer());
    let border = if style.border_collapse == BorderCollapse::Collapse { border.map(|w| w * 0.5) } else { border };
    (border, padding, sx, sy)
}
#[rustfmt::skip]
fn axis_positions(sizes: &[f32], origin: f32, gap: f32) -> Vec<f32> {
    let (mut out, mut cursor) = (Vec::with_capacity(sizes.len()), origin);
    for &size in sizes { out.push(cursor); cursor += size + gap; }
    out
}
#[rustfmt::skip]
fn spanned_size(sizes: &[f32], start: usize, span: usize, gap: f32) -> f32 {
    let end = (start + span).min(sizes.len());
    if start >= end { return 0.0; }
    sizes[start..end].iter().sum::<f32>() + gap * (end - start - 1) as f32
}
#[rustfmt::skip]
fn place_captions(ctx: &mut Ctx<'_>, table_frag: FragmentId, caps: &[CapPlan], left: f32) {
    for cap in caps {
        let Some(frag) = cap.frag else { continue };
        place_fragment(ctx, frag, rect(left + cap.margin[3], cap.y, cap.width, cap.height), cap.padding, cap.border, cap.margin);
        ctx.fragments.append_child(table_frag, frag);
    }
}
#[rustfmt::skip]
fn place_fragment(ctx: &mut Ctx<'_>, frag_id: FragmentId, r: PhysicalRect, padding: E4, border: E4, margin: E4) {
    if let Some(f) = ctx.fragments.get_mut(frag_id) {
        f.border_rect = r;
    }
    ctx.fragments.set_padding(frag_id, pe(padding));
    ctx.fragments.set_border(frag_id, pe(border));
    ctx.fragments.set_margin(frag_id, pe(margin));
    ctx.fragments.set_ink_overflow(frag_id, r);
    ctx.fragments.set_scroll_overflow(frag_id, size(r.width, r.height));
}
#[rustfmt::skip]
fn style_of(boxes: &BoxTree, id: BoxId) -> Option<&BoxStyle> { boxes.style(id) }
#[rustfmt::skip]
fn border_of(boxes: &BoxTree, id: Option<BoxId>) -> E4 { id.and_then(|id| style_of(boxes, id)).map_or([0.0; 4], |s| edges(s.border)) }
#[rustfmt::skip]
fn caption_extra(style: &BoxStyle, basis: f32) -> f32 {
    let (p, b, m) = (padding_edges(style, basis), edges(style.border), margin_edges(style.margin, basis));
    p[1] + p[3] + b[1] + b[3] + m[1] + m[3]
}
#[rustfmt::skip]
fn offer(slice: &mut [f32], index: usize, width: f32) { if let Some(slot) = slice.get_mut(index) { *slot = slot.max(width); } }
#[rustfmt::skip]
fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect { PhysicalRect { x, y, width, height } }
#[rustfmt::skip]
fn size(width: f32, height: f32) -> PhysicalSize { PhysicalSize { width, height } }
#[rustfmt::skip]
fn pe([top, right, bottom, left]: E4) -> PhysicalEdges { PhysicalEdges { top, right, bottom, left } }
#[rustfmt::skip]
fn edges(values: E4) -> E4 { values.map(|v| v.max(0.0)) }
#[rustfmt::skip]
fn padding_edges(style: &BoxStyle, basis: f32) -> E4 { style.padding.map(|v| v.resolve(basis).max(0.0)) }
#[rustfmt::skip]
fn margin_edges(margin: [LengthPctAuto; 4], basis: f32) -> E4 { margin.map(|v| v.resolve(Some(basis)).unwrap_or(0.0)) }
#[rustfmt::skip]
fn box_border_size(style: &BoxStyle, value: f32, inset: f32) -> f32 {
    match style.box_sizing { BoxSizing::BorderBox => value.max(inset), BoxSizing::ContentBox => value + inset }
}
#[rustfmt::skip]
fn cell_border(style: &BoxStyle, collapsed: Option<&Collapsed>, cell: &Cell) -> E4 {
    collapsed.map_or_else(|| edges(style.border), |grid| grid.cell_edges(cell))
}
#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*; use crate::box_tree::BoxNode;
    use crate::fragment::{Fragment, FragmentPayload, FragmentTree, LayoutCache};
    use crate::geometry::WritingMode;
    use crate::style_extract::LengthPct;
    use wave_text::TextContext;
    fn space() -> ConstraintSpace {
        ConstraintSpace::for_viewport(800.0, 600.0, WritingMode::HorizontalTb, Direction::Ltr, false)
    }
    fn add(tree: &mut BoxTree, parent: Option<BoxId>, kind: BoxKind, style: BoxStyle) -> BoxId {
        let id = tree.alloc_box_with_style(kind, None, style);
        if let Some(parent) = parent { tree.append_child(parent, id); }
        id
    }
    fn row(tree: &mut BoxTree, parent: BoxId, style: BoxStyle) -> BoxId {
        add(tree, Some(parent), BoxKind::TableRow, style)
    }
    fn cell(tree: &mut BoxTree, parent: BoxId, style: BoxStyle, cs: u16, rs: u16) -> BoxId {
        let sid = tree.push_style(style);
        let mid = tree.push_meta(crate::box_tree::BoxMetadata { col_span: cs, row_span: rs, ..Default::default() });
        let mut node = BoxNode::new(BoxKind::TableCell, None, sid);
        node.extra_idx = mid;
        let id = tree.alloc_box(node);
        tree.append_child(parent, id);
        id
    }
    fn px(w: f32, h: f32) -> BoxStyle {
        BoxStyle { width: LengthPctAuto::Px(w), height: LengthPctAuto::Px(h), ..BoxStyle::default() }
    }
    fn text(tree: &mut BoxTree, parent: BoxId, value: &str, style: BoxStyle) {
        let sid = tree.push_style(style);
        let id = tree.alloc_synthetic_text(value.into(), sid);
        tree.append_child(parent, id);
    }
    fn layout_banded(boxes: &BoxTree, table: BoxId, band: (f32, f32)) -> (FragmentTree, FragmentId) {
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut space = space();
        space.keep_inline_band = band;
        let root = {
            let mut ctx = LayoutCtx::new(None, boxes, &mut text, &mut fragments, &mut cache);
            layout_table(&mut ctx, table, &space)
        };
        (fragments, root)
    }
    fn layout(boxes: &BoxTree, table: BoxId) -> (FragmentTree, FragmentId) {
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let space = space();
        let root = {
            let mut ctx = LayoutCtx::new(None, boxes, &mut text, &mut fragments, &mut cache);
            layout_table(&mut ctx, table, &space)
        };
        (fragments, root)
    }
    fn find(frags: &FragmentTree, root: FragmentId, box_id: BoxId) -> &Fragment {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let frag = frags.get(id).expect("fragment");
            if frag.box_id == box_id { return frag; }
            stack.extend(frags.children(id));
        }
        panic!("missing fragment");
    }
    fn close(a: f32, b: f32) { assert!((a - b).abs() < 1e-3, "expected {b}, got {a}"); }
    fn rect_is(a: PhysicalRect, e: (f32, f32, f32, f32)) {
        close(a.x, e.0); close(a.y, e.1); close(a.width, e.2); close(a.height, e.3);
    }
    #[test]
    fn separate_2x2_border_spacing_positions_cells() {
        let mut tree = BoxTree::new();
        let style = BoxStyle { width: LengthPctAuto::Px(95.0), border_spacing: (5.0, 7.0), ..BoxStyle::default() };
        let table = add(&mut tree, None, BoxKind::Table, style);
        let (r0, r1) = (row(&mut tree, table, BoxStyle::default()), row(&mut tree, table, BoxStyle::default()));
        let (c00, c01) = (cell(&mut tree, r0, px(40.0, 20.0), 1, 1), cell(&mut tree, r0, px(40.0, 20.0), 1, 1));
        let (c10, c11) = (cell(&mut tree, r1, px(40.0, 20.0), 1, 1), cell(&mut tree, r1, px(40.0, 20.0), 1, 1));
        let (frags, root) = layout(&tree, table);
        close(find(&frags, root, table).border_rect.height, 61.0);
        rect_is(find(&frags, root, c00).border_rect, (5.0, 7.0, 40.0, 20.0));
        rect_is(find(&frags, root, c01).border_rect, (50.0, 7.0, 40.0, 20.0));
        rect_is(find(&frags, root, c10).border_rect, (5.0, 34.0, 40.0, 20.0));
        rect_is(find(&frags, root, c11).border_rect, (50.0, 34.0, 40.0, 20.0));
    }
    #[test]
    fn tall_table_evicts_far_below_glyphs() {
        let mut tree = BoxTree::new();
        let style = BoxStyle { width: LengthPctAuto::Px(300.0), ..BoxStyle::default() };
        let table = add(&mut tree, None, BoxKind::Table, style);
        let mut cells = Vec::new();
        for _ in 0..10 {
            let r = row(&mut tree, table, BoxStyle::default());
            let c = cell(&mut tree, r, px(300.0, 500.0), 1, 1);
            text(&mut tree, c, "hello world", BoxStyle { font_size: 16.0, ..BoxStyle::default() });
            cells.push(c);
        }
        let (frags, root) = layout_banded(&tree, table, (-1600.0, 2400.0));
        close(find(&frags, root, cells[0]).border_rect.y, 0.0);
        close(find(&frags, root, cells[9]).border_rect.y, 4500.0);
        assert!(matches!(find(&frags, root, cells[0]).payload(), FragmentPayload::LineRange { .. }));
        assert!(matches!(find(&frags, root, cells[9]).payload(), FragmentPayload::EvictedInline { .. }));
        assert!(!frags.glyphs().is_empty());
    }
    #[test]
    fn fixed_percentage_auto_and_padding_floor() {
        let mut tree = BoxTree::new();
        let style = BoxStyle { width: LengthPctAuto::Px(300.0), table_layout: TableLayoutMode::Fixed, ..BoxStyle::default() };
        let table = add(&mut tree, None, BoxKind::Table, style);
        let r = row(&mut tree, table, BoxStyle::default());
        let pct = BoxStyle { width: LengthPctAuto::Percent(0.5), height: LengthPctAuto::Px(10.0), ..BoxStyle::default() };
        let pad = [LengthPct::Px(0.0), LengthPct::Px(20.0), LengthPct::Px(0.0), LengthPct::Px(20.0)];
        let floor = BoxStyle { width: LengthPctAuto::Px(10.0), height: LengthPctAuto::Px(10.0), box_sizing: BoxSizing::BorderBox, padding: pad, ..BoxStyle::default() };
        let c0 = cell(&mut tree, r, pct, 1, 1);
        let c1 = cell(&mut tree, r, floor, 1, 1);
        let c2 = cell(&mut tree, r, BoxStyle { height: LengthPctAuto::Px(10.0), ..BoxStyle::default() }, 1, 1);
        let (frags, root) = layout(&tree, table);
        close(find(&frags, root, c0).border_rect.width, 150.0);
        close(find(&frags, root, c1).border_rect.width, 40.0);
        close(find(&frags, root, c2).border_rect.width, 110.0);
    }
    #[test]
    fn auto_proportional_spare_colspan_and_rowspan() {
        let mut tree = BoxTree::new();
        let style = BoxStyle { width: LengthPctAuto::Px(600.0), ..BoxStyle::default() };
        let table = add(&mut tree, None, BoxKind::Table, style);
        let (r0, r1, r2) = (row(&mut tree, table, BoxStyle::default()), row(&mut tree, table, BoxStyle::default()), row(&mut tree, table, BoxStyle::default()));
        let a = cell(&mut tree, r0, px(500.0, 10.0), 2, 1);
        let b = cell(&mut tree, r1, px(100.0, 80.0), 1, 2);
        let c = cell(&mut tree, r1, px(300.0, 20.0), 1, 1);
        let d = cell(&mut tree, r2, px(0.0, 20.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        rect_is(find(&frags, root, a).border_rect, (0.0, 0.0, 600.0, 10.0));
        rect_is(find(&frags, root, b).border_rect, (0.0, 10.0, 180.0, 80.0));
        rect_is(find(&frags, root, c).border_rect, (180.0, 10.0, 420.0, 40.0));
        rect_is(find(&frags, root, d).border_rect, (180.0, 50.0, 420.0, 40.0));
    }
    #[test]
    fn collapsed_drops_padding_and_resolves_widest_borders() {
        let mut tree = BoxTree::new();
        let pad = [LengthPct::Px(12.0); 4];
        let style = BoxStyle { width: LengthPctAuto::Px(100.0), border_collapse: BorderCollapse::Collapse, padding: pad, border: [2.0, 4.0, 2.0, 5.0], ..BoxStyle::default() };
        let table = add(&mut tree, None, BoxKind::Table, style);
        let row_style = BoxStyle { border: [6.0, 0.0, 7.0, 0.0], ..BoxStyle::default() };
        let r = row(&mut tree, table, row_style);
        let c0 = BoxStyle { width: LengthPctAuto::Px(40.0), border: [1.0, 8.0, 1.0, 2.0], ..BoxStyle::default() };
        let c1 = BoxStyle { width: LengthPctAuto::Px(40.0), border: [1.0, 6.0, 1.0, 3.0], ..BoxStyle::default() };
        let (a, b) = (cell(&mut tree, r, c0, 1, 1), cell(&mut tree, r, c1, 1, 1));
        let (frags, root) = layout(&tree, table);
        let table_frag = find(&frags, root, table);
        assert_eq!(table_frag.padding(&frags), PhysicalEdges::default());
        let tb = table_frag.border(&frags);
        close(tb.top, 3.0); close(tb.right, 3.0);
        close(tb.bottom, 3.5); close(tb.left, 2.5);
        let (fa, fb) = (find(&frags, root, a), find(&frags, root, b));
        let (ba, bb) = (fa.border(&frags), fb.border(&frags));
        close(ba.top, 3.0); close(ba.right, 4.0);
        close(ba.bottom, 3.5); close(ba.left, 2.5);
        close(bb.left, 4.0); close(bb.right, 3.0);
    }
    #[test]
    fn captions_section_order_and_row_relative_inset() {
        let mut tree = BoxTree::new();
        let style = BoxStyle { width: LengthPctAuto::Px(200.0), ..BoxStyle::default() };
        let table = add(&mut tree, None, BoxKind::Table, style);
        let footer = add(&mut tree, Some(table), BoxKind::TableFooterGroup, BoxStyle::default());
        let fr = row(&mut tree, footer, BoxStyle::default());
        let fc = cell(&mut tree, fr, px(0.0, 10.0), 1, 1);
        let bottom_style = BoxStyle { caption_side: CaptionSide::Bottom, height: LengthPctAuto::Px(25.0), ..BoxStyle::default() };
        let bottom = add(&mut tree, Some(table), BoxKind::TableCaption, bottom_style);
        let body = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle::default());
        let row_style = BoxStyle { position: PositionKind::Relative, inset: [LengthPctAuto::Px(5.0), LengthPctAuto::Auto, LengthPctAuto::Auto, LengthPctAuto::Px(7.0)], ..BoxStyle::default() };
        let br = row(&mut tree, body, row_style);
        let bc = cell(&mut tree, br, px(0.0, 30.0), 1, 1);
        let header = add(&mut tree, Some(table), BoxKind::TableHeaderGroup, BoxStyle::default());
        let hr = row(&mut tree, header, BoxStyle::default());
        let hc = cell(&mut tree, hr, px(0.0, 20.0), 1, 1);
        let top = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle { height: LengthPctAuto::Px(15.0), ..BoxStyle::default() });
        let (frags, root) = layout(&tree, table);
        rect_is(find(&frags, root, top).border_rect, (0.0, 0.0, 200.0, 15.0));
        rect_is(find(&frags, root, hc).border_rect, (0.0, 15.0, 200.0, 20.0));
        rect_is(find(&frags, root, bc).border_rect, (7.0, 40.0, 200.0, 30.0));
        rect_is(find(&frags, root, fc).border_rect, (0.0, 65.0, 200.0, 10.0));
        rect_is(find(&frags, root, bottom).border_rect, (0.0, 75.0, 200.0, 25.0));
        let order: Vec<BoxId> = frags.children(root).filter_map(|id| frags.get(id).map(|f| f.box_id)).collect();
        assert_eq!(order, vec![top, hc, bc, fc, bottom]);
        close(find(&frags, root, table).border_rect.height, 100.0);
    }
}
