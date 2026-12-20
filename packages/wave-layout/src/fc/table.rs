// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Tables Level 3 sizing, border models, and grid layout.

use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace};
use crate::fc::block::solve_auto_margins;
use crate::fc::LayoutCtx;
use crate::fragment::FragmentInit;
use crate::geometry::{Direction, IntrinsicSizes, PhysicalEdges, PhysicalRect, PhysicalSize};
use crate::style_extract::{
    BorderCollapse, BoxSizing, BoxStyle, CaptionSide, FloatSide, LengthPctAuto, OverflowMode,
    PositionKind, TableLayoutMode, VerticalAlign,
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
    col_specs: Vec<(usize, BoxId)>,
}
#[derive(Default)]
struct OccGrid {
    cells: Vec<bool>,
    cols: usize,
    rows: usize,
}
impl OccGrid {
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
        for col_index in 0..st.cols {
            if let Some(width) = column_explicit_width(boxes, st, col_index, basis) {
                out.0[col_index] = out.0[col_index].max(width);
                out.1[col_index] = out.1[col_index].max(width);
            }
        }
        for pass in 0..2 {
        for (cell, style) in st.cells.iter().filter_map(|c| style_of(boxes, c.box_id).map(|s| (c, s))) {
            if (cell.col_span == 1) != (pass == 0) { continue; }
            let p = padding_edges(style, basis);
            let b = cell_border(style, col, cell);
            let inset = p[1] + p[3] + b[1] + b[3];
            let percentage_width = matches!(style.width, LengthPctAuto::Percent(_)) || matches!(style.width, LengthPctAuto::Calc { pct, .. } if pct != 0.0);
            let m = if percentage_width {
                let mut measure_space = space.clone();
                measure_space.pct_inline = None;
                measure_space.available.inline = 0.0;
                self.ctx.measure_intrinsic(cell.box_id, &measure_space)
            } else {
                self.ctx.measure_intrinsic(cell.box_id, space)
            };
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
    fn fixed(&self, st: &Structure, col: Option<&Collapsed>, grid: f32, basis: f32, sx: f32) -> Vec<f32> {
        let boxes = self.boxes;
        let mut w: Vec<Option<f32>> = vec![None; st.cols];
        for (col_index, slot) in w.iter_mut().enumerate() {
            if let Some(width) = column_explicit_width(boxes, st, col_index, basis) {
                *slot = Some(width);
            }
        }
        for (cell, style) in st.cells.iter().filter_map(|c| style_of(boxes, c.box_id).map(|s| (c, s))) {
            if cell.row != 0 { continue; }
            let Some(raw) = style.width.resolve(Some(grid.max(0.0))) else { continue };
            let p = padding_edges(style, basis);
            let b = cell_border(style, col, cell);
            let inset = p[1] + p[3] + b[1] + b[3];
            let target = box_border_size(style, raw.max(0.0), inset).max(inset);
            let end = (cell.col + cell.col_span).min(st.cols);
            if cell.col >= end { continue; }
            if cell.col_span == 1 {
                w[cell.col] = Some(w[cell.col].map_or(target, |o| o.max(target)));
                continue;
            }
            let span = end - cell.col;
            let available = (target - sx * (span.saturating_sub(1) as f32)).max(0.0);
            let fixed_sum: f32 = w[cell.col..end].iter().filter_map(|v| *v).sum();
            let auto = w[cell.col..end].iter().filter(|v| v.is_none()).count();
            if auto > 0 {
                let share = (available - fixed_sum).max(0.0) / auto as f32;
                for slot in &mut w[cell.col..end] {
                    if slot.is_none() { *slot = Some(share); }
                }
            } else {
                let share = available / span as f32;
                for slot in &mut w[cell.col..end] {
                    *slot = Some(slot.unwrap_or(0.0).max(share));
                }
            }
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
        child.pct_block = None;
        child.fixed_block = None;
        child.definite_block = false;
        child.used_inline = None;
        child.used_block = None;
        child.is_new_bfc = true;
        child
    }
    fn probe_leaf_height(&mut self, id: BoxId, width: f32, p: E4, b: E4, abs_y: f32) -> f32 {
        let mark = self.ctx.fragments.mark();
        let oof_mark = self.ctx.oof_candidates.len();
        let prev_suppress = self.ctx.suppress_cache;
        self.ctx.suppress_cache = true;
        let mut child = self.leaf_space(width, p, b);
        child.abs_block_y = abs_y;
        let frag = self.ctx.layout_child(id, &child, &mut self.exclusions);
        let height = self.ctx.fragments.get(frag).map_or(0.0, |f| f.border_rect.height);
        self.ctx.fragments.rollback(mark);
        self.ctx.oof_candidates.truncate(oof_mark);
        self.ctx.suppress_cache = prev_suppress;
        height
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
    fn row_offsets(&self, st: &Structure, table: &BoxStyle, width: f32, hb: Option<f32>) -> Vec<(f32, f32)> {
        let boxes = self.boxes;
        let wb = Some(width);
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
    fn row_heights(&self, st: &Structure, laid: &[CellPlan], sy: f32, block: Option<f32>) -> Vec<f32> {
        let boxes = self.boxes;
        let mut heights = vec![0.0f32; st.rows.len()];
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
        self.apply_group_heights(st, &mut heights, sy, block);
        heights
    }
    fn apply_group_heights(&self, st: &Structure, heights: &mut [f32], sy: f32, block: Option<f32>) {
        let boxes = self.boxes;
        let mut i = 0;
        while i < st.rows.len() {
            let gid = st.rows[i].1;
            let mut end = i + 1;
            while end < st.rows.len() && st.rows[end].1 == gid { end += 1; }
            if let Some(gid) = gid {
                let h = style_of(boxes, gid).and_then(|s| s.height.resolve(block)).filter(|v| v.is_finite());
                if let Some(h) = h {
                    let spanned = heights[i..end].iter().sum::<f32>() + sy * (end - i).saturating_sub(1) as f32;
                    if h > spanned + 1e-4 { distribute_row_extra(&mut heights[i..end], h - spanned); }
                }
            }
            i = end;
        }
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
    let (border, padding, _, _) = table_edges(table_style, collapsed.as_ref(), basis);
    let bp = border[1] + border[3] + padding[1] + padding[3];
    let to_content = |v: f32| match table_style.box_sizing {
        BoxSizing::BorderBox => (v.max(0.0) - bp).max(0.0),
        BoxSizing::ContentBox => v.max(0.0),
    };
    if let Some(raw) = table_style.width.resolve(Some(basis)).filter(|v| v.is_finite()) {
        let content = to_content(raw);
        min = min.max(content);
        max = max.max(min);
    }
    let min_w = table_style.min_width.resolve(Some(basis)).filter(|v| v.is_finite()).map(to_content).unwrap_or(0.0).max(0.0);
    let max_w = table_style.max_width.resolve(Some(basis)).filter(|v| v.is_finite()).map(to_content).unwrap_or(f32::INFINITY).max(min_w);
    min = min.max(min_w).min(max_w).max(min_w);
    max = max.max(min).min(max_w).max(min);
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
    let pb_block = border[0] + border[2] + padding[0] + padding[2];
    let min_h = style.min_height.resolve(space.pct_block).filter(|v| v.is_finite()).map(|v| box_border_size(style, v.max(0.0), pb_block)).unwrap_or(pb_block).max(pb_block);
    let max_h = style.max_height.resolve(space.pct_block).filter(|v| v.is_finite()).map(|v| box_border_size(style, v.max(0.0), pb_block)).unwrap_or(f32::INFINITY).max(min_h);
    let block_basis = style.height.resolve(space.pct_block).filter(|v| v.is_finite());
    let explicit_border_h = block_basis.map(|v| box_border_size(style, v.max(0.0), pb_block)).map(|v| v.max(min_h).min(max_h));
    let table_explicit_height = block_basis.is_some();
    let avail = space.fixed_inline.unwrap_or(space.available.inline).max(0.0);
    let mut caption_min = 0.0f32;
    let mut caption_max = 0.0f32;
    for caption in st.top_caps.iter().chain(&st.bottom_caps) {
        let m = run.ctx.measure_intrinsic(*caption, space);
        let Some(cs) = style_of(boxes, *caption) else { continue };
        let extra = caption_extra(cs, basis);
        caption_min = caption_min.max(m.min_content.max(0.0) + extra);
        caption_max = caption_max.max(m.max_content.max(0.0) + extra);
    }
    let min_b = (grid_min + bp).max(caption_min);
    let max_b = (grid_max + bp).max(caption_max).max(min_b);
    let width_explicit = style.width.resolve(Some(basis)).is_some();
    let width = match style.width.resolve(Some(basis)) {
        Some(w) => box_border_size(style, w.max(0.0), bp).max(min_b),
        None => max_b.min(avail.max(min_b)).max(min_b),
    };
    let min_w = style.min_width.resolve(Some(basis)).map(|v| box_border_size(style, v.max(0.0), bp)).unwrap_or(bp).max(bp);
    let max_w = style.max_width.resolve(Some(basis)).map(|v| box_border_size(style, v.max(0.0), bp)).unwrap_or(f32::INFINITY).max(min_w);
    let border_box_width = width.max(min_w).min(max_w).max(bp);
    let content_width = (border_box_width - bp).max(0.0);
    let grid_avail = (content_width - spacing).max(0.0);
    let widths = match style.table_layout {
        TableLayoutMode::Fixed => run.fixed(&st, collapsed.as_ref(), grid_avail, content_width, sx),
        TableLayoutMode::Auto => auto_widths(&cols, grid_avail),
    };
    let mut margin = margin_edges(style.margin, basis);
    if width_explicit && space.used_inline.is_none() {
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
    let absolute = matches!(style.position, PositionKind::Absolute | PositionKind::Fixed);
    let clips = !matches!(style.overflow_x, OverflowMode::Visible)
        || !matches!(style.overflow_y, OverflowMode::Visible)
        || style.clips_paint_contain();
    let has_captions = !st.top_caps.is_empty() || !st.bottom_caps.is_empty();
    let mut table_init = FragmentInit::new(box_id, table.node_id, r0)
        .margin(pe(margin))
        .z_index(style.z_index)
        .stacking_context(run.ctx.creates_stacking_context(box_id))
        .positioned(style.position != PositionKind::Static)
        .float(matches!(style.float, FloatSide::Left | FloatSide::Right) && !absolute)
        .clips_overflow(clips && !has_captions);
    if !has_captions {
        table_init = table_init.padding(pe(padding)).border(pe(border));
    }
    let table_frag = run.ctx.fragments.alloc_fragment(table_init);
    run.ctx.fragments.set_visibility_hidden(table_frag, style.visibility_hidden);
    run.ctx.fragments.set_pointer_events_none(table_frag, style.pointer_events_none);
    let offsets = run.row_offsets(&st, style, border_box_width, block_basis);
    let (left, top_inset) = (border[3] + padding[3], border[0] + padding[0]);
    let mut top_caps = run.plan_captions(&st.top_caps, border_box_width);
    run.layout_captions(&mut top_caps, 0.0);
    let total = |caps: &[CapPlan]| caps.iter().map(|c| c.margin[0] + c.height + c.margin[2]).sum::<f32>();
    let top_total = total(&top_caps);
    let grid_border_top = top_total;
    let grid_content_top = grid_border_top + top_inset;
    let mut laid = run.plan_cells(&st, collapsed.as_ref(), &widths, sx);
    let (grid_top, grid_x) = (grid_content_top, left + sx);
    let col_x = axis_positions(&widths, grid_x, sx);
    let mut row_heights = vec![0.0f32; st.rows.len()];
    for (i, &(rid, _)) in st.rows.iter().enumerate() {
        let h = rid.and_then(|id| style_of(boxes, id)).and_then(|s| s.height.resolve(block_basis));
        row_heights[i] = h.unwrap_or(0.0).max(0.0);
    }
    run.apply_group_heights(&st, &mut row_heights, sy, block_basis);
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
            let natural = run.probe_leaf_height(cell.box_id, laid[idx].width, laid[idx].padding, laid[idx].border, abs_y);
            laid[idx].natural = natural;
            if cell.row_span == 1 { row_heights[row_idx] = row_heights[row_idx].max(natural); }
        }
        row_y += row_heights[row_idx] + sy;
    }
    let mut rows = run.row_heights(&st, &laid, sy, block_basis);
    let current_grid_h = if st.rows.is_empty() { 0.0 } else { rows.iter().sum::<f32>() + sy * (st.rows.len() as f32 + 1.0) };
    let base_grid_border = pb_block + current_grid_h;
    let target_grid_border = match explicit_border_h {
        Some(v) => v,
        None => base_grid_border.max(min_h).min(max_h),
    };
    if target_grid_border > base_grid_border + 1e-4 && !rows.is_empty() {
        distribute_row_extra(&mut rows, target_grid_border - base_grid_border);
    }
    let row_definite: Vec<bool> = vec![table_explicit_height; st.rows.len()];
    let row_y_positions = axis_positions(&rows, grid_top + sy, sy);
    let grid_h = if st.rows.is_empty() { 0.0 } else { rows.iter().sum::<f32>() + sy * (st.rows.len() as f32 + 1.0) };
    let grid_border_h = (pb_block + grid_h).max(min_h).min(max_h.max(min_h));
    let mut b_ink = rect(0.0, 0.0, border_box_width, 0.0);
    let (mut b_max_x, mut b_max_y) = (border_box_width, 0.0);
    let grid_frag = if has_captions {
        let frag = run.ctx.fragments.alloc_fragment(
            FragmentInit::new(box_id, None, rect(0.0, top_total, border_box_width, grid_border_h))
                .padding(pe(padding))
                .border(pe(border))
                .clips_overflow(clips),
        );
        run.ctx.fragments.append_child(table_frag, frag);
        frag
    } else {
        table_frag
    };
    let row_frags = allocate_row_fragments(run.ctx, &st, grid_frag, left, content_width, &rows, &row_y_positions, -top_total);
    for (row_idx, row_cell_indices) in row_cells.iter().enumerate().take(st.rows.len()) {
        let (ox, oy) = offsets.get(row_idx).copied().unwrap_or((0.0, 0.0));
        let base_y = row_y_positions.get(row_idx).copied().unwrap_or(grid_top + sy);
        let row_frag = row_frags.get(row_idx).copied().flatten();
        let (parent_x, parent_y) = if row_frag.is_some() { (left, base_y) } else { (0.0, top_total) };
        let mut row_baseline = 0.0f32;
        for &idx in row_cell_indices {
            let cell = laid[idx].cell;
            let x = col_x.get(cell.col).copied().unwrap_or(grid_x) + ox;
            let y = base_y + oy;
            let w = laid[idx].width;
            let h = spanned_size(&rows, cell.row, cell.row_span, sy).max(laid[idx].natural);
            let cell_pb = laid[idx].border[0] + laid[idx].border[2] + laid[idx].padding[0] + laid[idx].padding[2];
            let cell_content_h = (h - cell_pb).max(0.0);
            let definite = row_definite.get(row_idx).copied().unwrap_or(false);
            let mut child = run.leaf_space(w, laid[idx].padding, laid[idx].border);
            child.abs_block_y = space.abs_block_y + y;
            child.pct_block = definite.then_some(cell_content_h);
            child.fixed_block = None;
            child.definite_block = definite;
            let frag = run.ctx.layout_child(cell.box_id, &child, &mut run.exclusions);
            laid[idx].frag = Some(frag);
            let (rel_x, rel_y) = style_of(boxes, cell.box_id).map_or((0.0, 0.0), |s| relative_offset_table(s, Some(w), Some(h)));
            let parent = row_frag.unwrap_or(grid_frag);
            let target = rect(x + rel_x - parent_x, y + rel_y - parent_y, w, h);
            place_fragment(run.ctx, frag, target, laid[idx].padding, laid[idx].border, [0.0; 4]);
            let va = style_of(boxes, cell.box_id).map_or(VerticalAlign::Baseline, |s| s.vertical_align);
            if baseline_aligned(va) {
                let baseline = run.ctx.fragments.get(frag).and_then(|f| f.first_baseline()).unwrap_or(0.0);
                row_baseline = row_baseline.max(baseline);
            }
            run.ctx.fragments.append_child(parent, frag);
            accumulate_overflow(run.ctx, frag, x + rel_x, y + rel_y - top_total, &mut b_ink, &mut b_max_x, &mut b_max_y);
        }
        for &idx in row_cell_indices {
            let Some(frag) = laid[idx].frag else { continue };
            let cell = laid[idx].cell;
            let h = spanned_size(&rows, cell.row, cell.row_span, sy).max(laid[idx].natural);
            let cell_pb = laid[idx].border[0] + laid[idx].border[2] + laid[idx].padding[0] + laid[idx].padding[2];
            let cell_content_h = (h - cell_pb).max(0.0);
            let va = style_of(boxes, cell.box_id).map_or(VerticalAlign::Baseline, |s| s.vertical_align);
            let cell_baseline = run.ctx.fragments.get(frag).and_then(|f| f.first_baseline()).unwrap_or(0.0);
            apply_cell_vertical_align(run.ctx, frag, va, cell_content_h, laid[idx].natural, cell_pb, row_baseline, cell_baseline);
        }
    }
    let grid_border_bottom = grid_border_top + grid_border_h;
    let mut bottom_caps = run.plan_captions(&st.bottom_caps, border_box_width);
    run.layout_captions(&mut bottom_caps, grid_border_bottom);
    let bottom_total = total(&bottom_caps);
    let height = grid_border_top + grid_border_h + bottom_total;
    place_captions(run.ctx, table_frag, &top_caps, 0.0, 0.0);
    place_captions(run.ctx, table_frag, &bottom_caps, 0.0, 0.0);
    let grid_local = rect(0.0, 0.0, border_box_width, grid_border_h);
    let grid_ink = union_rect(grid_local, b_ink);
    let grid_scroll = size(b_max_x.max(border_box_width), b_max_y.max(grid_border_h));
    if has_captions {
        run.ctx.fragments.set_ink_overflow(grid_frag, grid_ink);
        run.ctx.fragments.set_scroll_overflow(grid_frag, grid_scroll);
    }
    let r = rect(0.0, 0.0, border_box_width, height);
    let grid_y = if has_captions { top_total } else { 0.0 };
    let mut w_ink = union_rect(r, rect(grid_ink.x, grid_y + grid_ink.y, grid_ink.width, grid_ink.height));
    let mut w_max_x = border_box_width.max(grid_scroll.width);
    let mut w_max_y = height.max(grid_y + grid_scroll.height);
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
        let cb_frag = run.ctx.ancestor_fragment(box_id);
        let cb_rect = cb_frag.and_then(|id| run.ctx.fragments.get(id).map(|f| { let b = f.border(run.ctx.fragments); let p = f.padding_rect(run.ctx.fragments); PhysicalRect { x: b.left, y: b.top, width: p.width, height: p.height } })).unwrap_or(r);
        let scroll = run.ctx.scroll_container_fragment(box_id);
        crate::fc::replaced_oof::record_sticky_constraint_in(run.ctx, table_frag, style, cb_rect, cb_frag, scroll);
    }
    table_frag
}
#[rustfmt::skip]
fn collect_structure(boxes: &BoxTree, table: BoxId) -> Structure {
    let mut st = Structure::default();
    let mut ordered = Vec::new();
    let mut col_cursor = 0usize;
    for child in boxes.children(table) {
        let Some(node) = boxes.get(child) else { continue };
        match node.kind {
            BoxKind::TableCaption => if boxes.style_by_id(node.style_id).caption_side == CaptionSide::Bottom { st.bottom_caps.push(child) } else { st.top_caps.push(child) },
            BoxKind::TableColumn => { st.col_specs.push((col_cursor, child)); col_cursor += 1; }
            BoxKind::TableColumnGroup => {
                let mut had_col = false;
                for col_child in boxes.children(child) {
                    if boxes.get(col_child).map(|n| n.kind) == Some(BoxKind::TableColumn) {
                        st.col_specs.push((col_cursor, child));
                        st.col_specs.push((col_cursor, col_child));
                        col_cursor += 1;
                        had_col = true;
                    }
                }
                if !had_col {
                    st.col_specs.push((col_cursor, child));
                    col_cursor += 1;
                }
            }
            BoxKind::TableHeaderGroup => ordered.push((0u8, child)),
            BoxKind::TableFooterGroup => ordered.push((2u8, child)),
            BoxKind::TableRowGroup | BoxKind::TableRow => ordered.push((1u8, child)),
            _ => {}
        }
    }
    ordered.sort_by_key(|&(k, _)| k);
    let mut row_limits: Vec<usize> = Vec::new();
    let mut idx = 0;
    while idx < ordered.len() {
        let (_, child) = ordered[idx];
        let Some(node) = boxes.get(child) else { idx += 1; continue };
        if node.kind == BoxKind::TableRow {
            let mut end_idx = idx + 1;
            while end_idx < ordered.len() && boxes.get(ordered[end_idx].1).map(|n| n.kind) == Some(BoxKind::TableRow) {
                end_idx += 1;
            }
            let start = st.rows.len();
            for &(_, rc) in &ordered[idx..end_idx] { st.rows.push((Some(rc), None)); }
            let end = st.rows.len();
            for _ in start..end { row_limits.push(end); }
            idx = end_idx;
            continue;
        }
        let start = st.rows.len();
        for rc in boxes.children(child) {
            if boxes.get(rc).map(|n| n.kind) != Some(BoxKind::TableRow) { continue; }
            st.rows.push((Some(rc), Some(child)));
        }
        let end = st.rows.len();
        for _ in start..end { row_limits.push(end); }
        idx += 1;
    }
    let mut occ = OccGrid::default();
    let rows: Vec<(usize, BoxId, usize)> = st.rows.iter().enumerate().filter_map(|(row, &(rid, _))| rid.map(|rid| (row, rid, row_limits[row]))).collect();
    for (row, rid, limit) in rows { add_row_cells(boxes, &mut st, &mut occ, row, rid, limit); }
    st
}
#[rustfmt::skip]
fn add_row_cells(boxes: &BoxTree, st: &mut Structure, occ: &mut OccGrid, row: usize, rid: BoxId, limit: usize) {
    for child in boxes.children(rid) {
        if boxes.get(child).map(|n| n.kind) == Some(BoxKind::TableCell) { place_cell(boxes, st, occ, row, child, limit); }
    }
}
#[rustfmt::skip]
fn place_cell(boxes: &BoxTree, st: &mut Structure, occ: &mut OccGrid, row: usize, id: BoxId, row_limit: usize) {
    let Some(node) = boxes.get(id) else { return };
    let meta = boxes.meta_of(node);
    let cs = usize::from(meta.col_span.max(1)).clamp(1, MAX_SPAN);
    let rs = usize::from(meta.row_span.max(1)).clamp(1, MAX_SPAN).min(row_limit.saturating_sub(row).max(1));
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
fn distribute_row_extra(rows: &mut [f32], extra: f32) {
    if rows.is_empty() || extra <= 1e-4 { return; }
    let sum: f32 = rows.iter().sum();
    if sum > 0.0 {
        for h in rows.iter_mut() { *h += extra * (*h / sum); }
    } else {
        let share = extra / rows.len() as f32;
        for h in rows.iter_mut() { *h += share; }
    }
}
#[rustfmt::skip]
#[allow(clippy::too_many_arguments)]
fn allocate_row_fragments(ctx: &mut Ctx<'_>, st: &Structure, grid_frag: FragmentId, left: f32, width: f32, rows: &[f32], row_y: &[f32], y_offset: f32) -> Vec<Option<FragmentId>> {
    let boxes = ctx.boxes;
    let mut row_frags = vec![None; st.rows.len()];
    let mut i = 0;
    while i < st.rows.len() {
        let gid = st.rows[i].1;
        let mut end = i + 1;
        while end < st.rows.len() && st.rows[end].1 == gid { end += 1; }
        let group_frag = gid.and_then(|id| {
            let node = boxes.get(id)?;
            let style = style_of(boxes, id)?;
            let y0 = *row_y.get(i)? + y_offset;
            let last = end - 1;
            let y1 = row_y.get(last).copied().unwrap_or(row_y[i]) + y_offset + rows.get(last).copied().unwrap_or(0.0);
            let rect = rect(left, y0, width, (y1 - y0).max(0.0));
            let frag = ctx.fragments.alloc_fragment(
                FragmentInit::new(id, node.node_id, rect)
                    .z_index(style.z_index)
                    .stacking_context(style.creates_stacking_context(false))
                    .positioned(style.position != PositionKind::Static),
            );
            ctx.fragments.set_transform(frag, style.transform(), style.transform_origin_pct());
            ctx.fragments.set_visibility_hidden(frag, style.visibility_hidden);
            ctx.fragments.set_pointer_events_none(frag, style.pointer_events_none);
            ctx.fragments.append_child(grid_frag, frag);
            Some((frag, y0))
        });
        for (row_idx, slot) in row_frags.iter_mut().enumerate().take(end).skip(i) {
            let Some(rid) = st.rows[row_idx].0 else { continue };
            let Some(node) = boxes.get(rid) else { continue };
            let row_style = style_of(boxes, rid);
            let (z, sc, transform, origin, positioned) = row_style.map_or((None, false, None, [0.5, 0.5], false), |s| {
                (s.z_index, s.creates_stacking_context(false), s.transform(), s.transform_origin_pct(), s.position != PositionKind::Static)
            });
            let row_y0 = row_y.get(row_idx).copied().unwrap_or(0.0) + y_offset;
            let h = rows.get(row_idx).copied().unwrap_or(0.0);
            let (parent, rel_y, rel_x) = match group_frag {
                Some((g, gy)) => (g, row_y0 - gy, 0.0),
                None => (grid_frag, row_y0, left),
            };
            let frag = ctx.fragments.alloc_fragment(
                FragmentInit::new(rid, node.node_id, rect(rel_x, rel_y, width, h))
                    .z_index(z)
                    .stacking_context(sc)
                    .positioned(positioned),
            );
            ctx.fragments.set_transform(frag, transform, origin);
            if let Some(s) = row_style {
                ctx.fragments.set_visibility_hidden(frag, s.visibility_hidden);
                ctx.fragments.set_pointer_events_none(frag, s.pointer_events_none);
            }
            ctx.fragments.append_child(parent, frag);
            *slot = Some(frag);
        }
        i = end;
    }
    row_frags
}
#[rustfmt::skip]
fn place_captions(ctx: &mut Ctx<'_>, parent: FragmentId, caps: &[CapPlan], left: f32, y_offset: f32) {
    for cap in caps {
        let Some(frag) = cap.frag else { continue };
        place_fragment(ctx, frag, rect(left + cap.margin[3], cap.y + y_offset, cap.width, cap.height), cap.padding, cap.border, cap.margin);
        ctx.fragments.append_child(parent, frag);
    }
}
#[rustfmt::skip]
fn place_fragment(ctx: &mut Ctx<'_>, frag_id: FragmentId, r: PhysicalRect, padding: E4, border: E4, margin: E4) {
    let Some(fragment) = ctx.fragments.get(frag_id) else { return };
    let old_ink = fragment.ink_overflow(ctx.fragments);
    let old_scroll = fragment.scroll_overflow(ctx.fragments);
    if let Some(f) = ctx.fragments.get_mut(frag_id) {
        f.border_rect = r;
    }
    ctx.fragments.set_padding(frag_id, pe(padding));
    ctx.fragments.set_border(frag_id, pe(border));
    ctx.fragments.set_margin(frag_id, pe(margin));
    ctx.fragments.set_ink_overflow(frag_id, union_rect(rect(0.0, 0.0, r.width, r.height), old_ink));
    ctx.fragments.set_scroll_overflow(frag_id, size(old_scroll.width.max(r.width), old_scroll.height.max(r.height)));
}
#[rustfmt::skip]
fn accumulate_overflow(ctx: &Ctx<'_>, frag: FragmentId, origin_x: f32, origin_y: f32, ink: &mut PhysicalRect, max_x: &mut f32, max_y: &mut f32) {
    let Some(fragment) = ctx.fragments.get(frag) else { return };
    let child_ink = fragment.ink_overflow(ctx.fragments);
    let translated = rect(origin_x + child_ink.x, origin_y + child_ink.y, child_ink.width, child_ink.height);
    *ink = union_rect(*ink, translated);
    let scroll = fragment.scroll_overflow(ctx.fragments);
    *max_x = max_x.max(origin_x + scroll.width);
    *max_y = max_y.max(origin_y + scroll.height);
}
#[rustfmt::skip]
fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    let (x0, y0) = (a.x.min(b.x), a.y.min(b.y));
    let (x1, y1) = ((a.x + a.width).max(b.x + b.width), (a.y + a.height).max(b.y + b.height));
    rect(x0, y0, (x1 - x0).max(0.0), (y1 - y0).max(0.0))
}
#[rustfmt::skip]
fn style_of(boxes: &BoxTree, id: BoxId) -> Option<&BoxStyle> { boxes.style(id) }
#[rustfmt::skip]
fn border_of(boxes: &BoxTree, id: Option<BoxId>) -> E4 { id.and_then(|id| style_of(boxes, id)).map_or([0.0; 4], |s| edges(s.border)) }
#[rustfmt::skip]
fn column_explicit_width(boxes: &BoxTree, st: &Structure, index: usize, basis: f32) -> Option<f32> {
    st.col_specs.iter().filter(|(col, _)| *col == index).find_map(|(_, id)| {
        let style = style_of(boxes, *id)?;
        style.width.resolve(Some(basis)).filter(|v| v.is_finite()).map(|v| v.max(0.0))
    })
}

fn relative_offset_table(
    style: &BoxStyle,
    cb_inline: Option<f32>,
    cb_block: Option<f32>,
) -> (f32, f32) {
    if style.position != PositionKind::Relative {
        return (0.0, 0.0);
    }
    let [top, right, bottom, left] = style.inset;
    let (left, right) = (left.resolve(cb_inline), right.resolve(cb_inline));
    let (top, bottom) = (top.resolve(cb_block), bottom.resolve(cb_block));
    let x = match style.direction {
        Direction::Ltr => left.or(right.map(|value| -value)),
        Direction::Rtl => right.map(|value| -value).or(left),
    }
    .unwrap_or(0.0);
    let y = top.or(bottom.map(|value| -value)).unwrap_or(0.0);
    (x, y)
}

#[rustfmt::skip]
fn baseline_aligned(va: VerticalAlign) -> bool {
    matches!(va, VerticalAlign::Baseline | VerticalAlign::Length(_) | VerticalAlign::Percent(_))
}

#[allow(clippy::too_many_arguments)]
fn apply_cell_vertical_align(
    ctx: &mut Ctx<'_>,
    frag: FragmentId,
    va: VerticalAlign,
    content_h: f32,
    natural: f32,
    pb_block: f32,
    row_baseline: f32,
    cell_baseline: f32,
) {
    let used = (natural - pb_block).max(0.0);
    let delta = match va {
        VerticalAlign::Baseline | VerticalAlign::Length(_) | VerticalAlign::Percent(_) => {
            row_baseline - cell_baseline
        }
        VerticalAlign::Middle => (content_h - used) / 2.0,
        VerticalAlign::Bottom => content_h - used,
        _ => 0.0,
    };
    if delta.abs() > 1e-4 {
        ctx.fragments.shift_lines_and_items(frag, delta);
    }
}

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
    fn find_id(frags: &FragmentTree, root: FragmentId, box_id: BoxId) -> FragmentId {
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            let frag = frags.get(id).expect("fragment");
            if frag.box_id == box_id { return id; }
            stack.extend(frags.children(id));
        }
        panic!("missing fragment");
    }
    fn abs_rect(frags: &FragmentTree, root: FragmentId, box_id: BoxId) -> PhysicalRect {
        let mut stack = vec![(root, 0.0f32, 0.0f32)];
        while let Some((id, ox, oy)) = stack.pop() {
            let frag = frags.get(id).expect("fragment");
            let (x, y) = (ox + frag.border_rect.x, oy + frag.border_rect.y);
            if frag.box_id == box_id {
                return rect(x, y, frag.border_rect.width, frag.border_rect.height);
            }
            for child in frags.children(id) { stack.push((child, x, y)); }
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
        close(abs_rect(&frags, root, table).height, 61.0);
        rect_is(abs_rect(&frags, root, c00), (5.0, 7.0, 40.0, 20.0));
        rect_is(abs_rect(&frags, root, c01), (50.0, 7.0, 40.0, 20.0));
        rect_is(abs_rect(&frags, root, c10), (5.0, 34.0, 40.0, 20.0));
        rect_is(abs_rect(&frags, root, c11), (50.0, 34.0, 40.0, 20.0));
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
        close(abs_rect(&frags, root, cells[0]).y, 0.0);
        close(abs_rect(&frags, root, cells[9]).y, 4500.0);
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
        rect_is(abs_rect(&frags, root, a), (0.0, 0.0, 600.0, 10.0));
        rect_is(abs_rect(&frags, root, b), (0.0, 10.0, 180.0, 80.0));
        rect_is(abs_rect(&frags, root, c), (180.0, 10.0, 420.0, 40.0));
        rect_is(abs_rect(&frags, root, d), (180.0, 50.0, 420.0, 40.0));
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
    fn cell_vertical_align_middle_and_bottom_shift_content() {
        for (align, expected_y) in [(VerticalAlign::Middle, 20.0), (VerticalAlign::Bottom, 40.0)] {
            let mut tree = BoxTree::new();
            let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(200.0), ..BoxStyle::default() });
            let r = row(&mut tree, table, BoxStyle::default());
            let tall = cell(&mut tree, r, px(50.0, 60.0), 1, 1);
            let short = cell(&mut tree, r, BoxStyle { vertical_align: align, ..BoxStyle::default() }, 1, 1);
            let child = add(&mut tree, Some(short), BoxKind::Block, px(50.0, 20.0));
            let _ = tall;
            let (frags, root) = layout(&tree, table);
            close(abs_rect(&frags, root, child).y, expected_y);
        }
    }

    #[test]
    fn explicit_table_height_distributes_extra_to_rows() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(100.0), height: LengthPctAuto::Px(200.0), ..BoxStyle::default() });
        let r0 = row(&mut tree, table, BoxStyle::default());
        let r1 = row(&mut tree, table, BoxStyle::default());
        let c0 = cell(&mut tree, r0, px(100.0, 20.0), 1, 1);
        let c1 = cell(&mut tree, r1, px(100.0, 20.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).height, 200.0);
        rect_is(abs_rect(&frags, root, c0), (0.0, 0.0, 100.0, 100.0));
        rect_is(abs_rect(&frags, root, c1), (0.0, 100.0, 100.0, 100.0));
    }

    #[test]
    fn col_width_sizes_auto_and_fixed_columns() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle::default());
        add(&mut tree, Some(table), BoxKind::TableColumn, BoxStyle { width: LengthPctAuto::Px(120.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        let c0 = cell(&mut tree, r, BoxStyle::default(), 1, 1);
        let c1 = cell(&mut tree, r, px(50.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(find(&frags, root, c0).border_rect.width, 120.0);
        close(find(&frags, root, c1).border_rect.width, 50.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(300.0), table_layout: TableLayoutMode::Fixed, ..BoxStyle::default() });
        add(&mut tree, Some(table), BoxKind::TableColumn, BoxStyle { width: LengthPctAuto::Px(120.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        let c0 = cell(&mut tree, r, BoxStyle::default(), 1, 1);
        let c1 = cell(&mut tree, r, BoxStyle::default(), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(find(&frags, root, c0).border_rect.width, 120.0);
        close(find(&frags, root, c1).border_rect.width, 180.0);
    }

    #[test]
    fn measure_table_honors_explicit_width() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(300.0), ..BoxStyle::default() });
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let space = space();
        let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
        let sizes = measure_table(&mut ctx, table, &space);
        close(sizes.min_content, 300.0);
        close(sizes.max_content, 300.0);
    }

    #[test]
    fn relative_offset_shifts_table_cell() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(200.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, BoxStyle { position: PositionKind::Relative, inset: [LengthPctAuto::Px(5.0), LengthPctAuto::Auto, LengthPctAuto::Auto, LengthPctAuto::Px(7.0)], ..BoxStyle::default() }, 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, c).x, 7.0);
        close(abs_rect(&frags, root, c).y, 5.0);
    }

    #[test]
    fn percent_heights_ignore_indefinite_block_basis() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(100.0), height: LengthPctAuto::Percent(0.5), ..BoxStyle::default()
        });
        let r = row(&mut tree, table, BoxStyle { height: LengthPctAuto::Percent(0.5), ..BoxStyle::default() });
        let c = cell(&mut tree, r, px(100.0, 20.0), 1, 1);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut s = space();
        s.pct_block = None;
        let root = {
            let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
            layout_table(&mut ctx, table, &s)
        };
        close(abs_rect(&fragments, root, table).height, 20.0);
        close(abs_rect(&fragments, root, c).height, 20.0);
    }

    #[test]
    fn captions_explicit_height_excludes_captions() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(200.0), height: LengthPctAuto::Px(200.0), ..BoxStyle::default()
        });
        let top = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle { height: LengthPctAuto::Px(15.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, px(200.0, 20.0), 1, 1);
        let bottom = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle {
            caption_side: CaptionSide::Bottom, height: LengthPctAuto::Px(25.0), ..BoxStyle::default()
        });
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).height, 240.0);
        rect_is(abs_rect(&frags, root, top), (0.0, 0.0, 200.0, 15.0));
        rect_is(abs_rect(&frags, root, c), (0.0, 15.0, 200.0, 200.0));
        rect_is(abs_rect(&frags, root, bottom), (0.0, 215.0, 200.0, 25.0));
    }

    #[test]
    fn captions_use_table_border_box_width_and_left() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(200.0),
            padding: [LengthPct::Px(10.0); 4],
            border: [5.0; 4],
            ..BoxStyle::default()
        });
        let top = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle { height: LengthPctAuto::Px(15.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, px(50.0, 20.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        rect_is(abs_rect(&frags, root, top), (0.0, 0.0, 230.0, 15.0));
        rect_is(abs_rect(&frags, root, c), (15.0, 30.0, 200.0, 20.0));
        close(abs_rect(&frags, root, table).height, 65.0);
    }

    #[test]
    fn row_group_height_distributes_across_rows() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(100.0), ..BoxStyle::default() });
        let body = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle { height: LengthPctAuto::Px(100.0), ..BoxStyle::default() });
        let r0 = row(&mut tree, body, BoxStyle::default());
        let r1 = row(&mut tree, body, BoxStyle::default());
        let c0 = cell(&mut tree, r0, px(100.0, 20.0), 1, 1);
        let c1 = cell(&mut tree, r1, px(100.0, 20.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).height, 100.0);
        rect_is(abs_rect(&frags, root, body), (0.0, 0.0, 100.0, 100.0));
        rect_is(abs_rect(&frags, root, c0), (0.0, 0.0, 100.0, 50.0));
        rect_is(abs_rect(&frags, root, c1), (0.0, 50.0, 100.0, 50.0));
    }

    #[test]
    fn fixed_layout_colspan_distributes_width() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(300.0), table_layout: TableLayoutMode::Fixed, ..BoxStyle::default()
        });
        let r = row(&mut tree, table, BoxStyle::default());
        let a = cell(&mut tree, r, BoxStyle { width: LengthPctAuto::Px(200.0), height: LengthPctAuto::Px(10.0), ..BoxStyle::default() }, 2, 1);
        let b = cell(&mut tree, r, BoxStyle { height: LengthPctAuto::Px(10.0), ..BoxStyle::default() }, 1, 1);
        let (frags, root) = layout(&tree, table);
        rect_is(abs_rect(&frags, root, a), (0.0, 0.0, 200.0, 10.0));
        rect_is(abs_rect(&frags, root, b), (200.0, 0.0, 100.0, 10.0));
    }

    #[test]
    fn min_max_width_and_height_clamp_table() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(200.0), max_width: LengthPctAuto::Px(100.0), ..BoxStyle::default()
        });
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(50.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).width, 100.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(50.0), min_width: LengthPctAuto::Px(150.0), ..BoxStyle::default()
        });
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(50.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).width, 150.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(100.0), min_height: LengthPctAuto::Px(100.0), ..BoxStyle::default()
        });
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, px(100.0, 20.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).height, 100.0);
        close(abs_rect(&frags, root, c).height, 100.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(100.0), max_height: LengthPctAuto::Px(50.0), ..BoxStyle::default()
        });
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(100.0, 80.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).height, 50.0);
    }

    #[test]
    fn measure_table_clamps_min_max_width() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { max_width: LengthPctAuto::Px(30.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(50.0, 10.0), 1, 1);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let s = space();
        let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
        let sizes = measure_table(&mut ctx, table, &s);
        close(sizes.min_content, 30.0);
        close(sizes.max_content, 30.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { min_width: LengthPctAuto::Px(80.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(50.0, 10.0), 1, 1);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
        let sizes = measure_table(&mut ctx, table, &s);
        close(sizes.min_content, 80.0);
        close(sizes.max_content, 80.0);
    }

    #[test]
    fn row_group_and_row_fragments_repeat_across_pages() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(200.0), ..BoxStyle::default() });
        let header = add(&mut tree, Some(table), BoxKind::TableHeaderGroup, BoxStyle::default());
        let hr = row(&mut tree, header, BoxStyle::default());
        let hc = cell(&mut tree, hr, px(200.0, 40.0), 1, 1);
        let body = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle::default());
        let br = row(&mut tree, body, BoxStyle::default());
        let bc = cell(&mut tree, br, px(200.0, 200.0), 1, 1);
        let (mut frags, root) = layout(&tree, table);
        rect_is(abs_rect(&frags, root, header), (0.0, 0.0, 200.0, 40.0));
        rect_is(abs_rect(&frags, root, hr), (0.0, 0.0, 200.0, 40.0));
        rect_is(abs_rect(&frags, root, hc), (0.0, 0.0, 200.0, 40.0));
        rect_is(abs_rect(&frags, root, body), (0.0, 40.0, 200.0, 200.0));
        rect_is(abs_rect(&frags, root, bc), (0.0, 40.0, 200.0, 200.0));
        let header_id = {
            let mut stack = vec![root];
            let mut found = None;
            while let Some(id) = stack.pop() {
                let f = frags.get(id).expect("fragment");
                if f.box_id == header { found = Some(id); break; }
                stack.extend(frags.children(id));
            }
            found.expect("header fragment")
        };
        frags.set_root(root);
        let plan = crate::fc::fragmentation::paginate_fragment_tree(&tree, &frags, 100.0);
        assert!(plan.pages.len() >= 2);
        assert!(plan.pages.last().is_some_and(|p| p.repeated_headers.contains(&header_id)));
    }

    #[test]
    fn block_auto_margins_center_table() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(200.0),
            margin: [LengthPctAuto::Px(0.0), LengthPctAuto::Auto, LengthPctAuto::Px(0.0), LengthPctAuto::Auto],
            ..BoxStyle::default()
        });
        let (frags, root) = layout(&tree, table);
        let margin = find(&frags, root, table).margin(&frags);
        close(margin.left, 300.0);
        close(margin.right, 300.0);
    }

    #[test]
    fn table_explicit_width_clamps_to_min_content() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(50.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(100.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(find(&frags, root, table).border_rect.width, 100.0);
    }

    #[test]
    fn table_auto_width_includes_caption_min_content() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle::default());
        let caption = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle::default());
        add(&mut tree, Some(caption), BoxKind::Block, px(150.0, 10.0));
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(20.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(find(&frags, root, table).border_rect.width, 150.0);
    }

    #[test]
    fn table_percent_height_uses_only_resolved_table_height() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(100.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle { height: LengthPctAuto::Percent(0.5), ..BoxStyle::default() });
        let c = cell(&mut tree, r, px(100.0, 20.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).height, 20.0);
        close(abs_rect(&frags, root, c).height, 20.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(100.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, BoxStyle { height: LengthPctAuto::Percent(0.5), ..BoxStyle::default() }, 1, 1);
        add(&mut tree, Some(c), BoxKind::Block, px(100.0, 20.0));
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).height, 20.0);
        close(abs_rect(&frags, root, c).height, 20.0);
    }

    #[test]
    fn table_row_span_is_clamped_to_table_end() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(100.0), border_spacing: (0.0, 5.0), ..BoxStyle::default()
        });
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, px(100.0, 10.0), 1, 5);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).height, 20.0);
        close(abs_rect(&frags, root, c).height, 10.0);
    }

    #[test]
    fn table_row_and_group_fragments_carry_style_effects() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(100.0), ..BoxStyle::default() });
        let rare = std::sync::Arc::new(crate::style_extract::RareBoxStyle {
            transform: Some([1.0, 0.0, 0.0, 1.0, 4.0, 0.0]),
            transform_origin_pct: [0.5, 0.5],
            content_text: None,
            content_pieces: Box::new([]),
            content_none: false,
        });
        let group = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle { opacity: 0.5, ..BoxStyle::default() });
        let row_style = BoxStyle { opacity: 0.5, rare: Some(rare), ..BoxStyle::default() };
        let r = row(&mut tree, group, row_style);
        cell(&mut tree, r, px(100.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        let group_id = find_id(&frags, root, group);
        let row_id = find_id(&frags, root, r);
        assert!(frags.get(group_id).expect("group").is_stacking_context());
        assert!(frags.get(row_id).expect("row").is_stacking_context());
        assert_eq!(frags.transform(row_id), Some([1.0, 0.0, 0.0, 1.0, 4.0, 0.0]));
    }

    #[test]
    fn table_cell_overflow_is_preserved_and_unioned_into_table() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(100.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, BoxStyle { height: LengthPctAuto::Px(20.0), ..BoxStyle::default() }, 1, 1);
        add(&mut tree, Some(c), BoxKind::Block, px(100.0, 80.0));
        let (frags, root) = layout(&tree, table);
        let cell_frag = find(&frags, root, c);
        let cell_ink = cell_frag.ink_overflow(&frags);
        close(cell_ink.x, 0.0);
        close(cell_ink.y, 0.0);
        close(cell_ink.height, 80.0);
        assert!(cell_frag.scroll_overflow(&frags).height >= 80.0);
        assert!(find(&frags, root, table).ink_overflow(&frags).height >= 80.0);
    }

    #[test]
    fn caption_border_box_starts_below_top_caption() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(100.0), border: [5.0; 4], padding: [LengthPct::Px(10.0); 4], ..BoxStyle::default()
        });
        let top = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle { height: LengthPctAuto::Px(15.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(50.0, 20.0), 1, 1);
        let bottom = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle {
            caption_side: CaptionSide::Bottom, height: LengthPctAuto::Px(25.0), ..BoxStyle::default()
        });
        let (frags, root) = layout(&tree, table);
        let border = frags.children(root).next().expect("border fragment");
        let border_rect = frags.get(border).expect("border fragment").border_rect;
        close(border_rect.y, 15.0);
        close(border_rect.height, 50.0);
        close(abs_rect(&frags, root, table).height, 90.0);
        close(abs_rect(&frags, root, top).y, 0.0);
        close(abs_rect(&frags, root, bottom).y, 65.0);
    }

    #[test]
    fn table_cell_baseline_and_length_vertical_align() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(200.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        let pad = [LengthPct::Px(30.0), LengthPct::Px(0.0), LengthPct::Px(0.0), LengthPct::Px(0.0)];
        let a = cell(&mut tree, r, BoxStyle { padding: pad, ..BoxStyle::default() }, 1, 1);
        let b = cell(&mut tree, r, BoxStyle::default(), 1, 1);
        let c = cell(&mut tree, r, BoxStyle { vertical_align: VerticalAlign::Length(10.0), ..BoxStyle::default() }, 1, 1);
        let d = cell(&mut tree, r, BoxStyle { vertical_align: VerticalAlign::Percent(0.5), ..BoxStyle::default() }, 1, 1);
        let text_style = BoxStyle { font_size: 16.0, line_height: Some(20.0), ..BoxStyle::default() };
        text(&mut tree, a, "x", text_style.clone());
        text(&mut tree, b, "x", text_style.clone());
        text(&mut tree, c, "x", text_style.clone());
        text(&mut tree, d, "x", text_style);
        let (frags, root) = layout(&tree, table);
        let line_y = |box_id: BoxId| {
            let frag = find(&frags, root, box_id);
            frags.lines_for(frag).first().expect("line").rect.y
        };
        let (ya, yb, yc, yd) = (line_y(a), line_y(b), line_y(c), line_y(d));
        close(ya, yb);
        assert!(ya > 10.0, "baseline cell line y={ya}");
        close(yc, ya);
        close(yd, ya);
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
        rect_is(abs_rect(&frags, root, top), (0.0, 0.0, 200.0, 15.0));
        rect_is(abs_rect(&frags, root, hc), (0.0, 15.0, 200.0, 20.0));
        rect_is(abs_rect(&frags, root, bc), (7.0, 40.0, 200.0, 30.0));
        rect_is(abs_rect(&frags, root, fc), (0.0, 65.0, 200.0, 10.0));
        rect_is(abs_rect(&frags, root, bottom), (0.0, 75.0, 200.0, 25.0));
        let grid_frag = frags.children(root).next().expect("table grid fragment");
        let order: Vec<BoxId> = frags.children(grid_frag).filter_map(|id| frags.get(id).map(|f| f.box_id)).collect();
        assert_eq!(order, vec![header, body, footer]);
        let grid = frags.get(grid_frag).expect("grid fragment");
        assert_eq!(grid.node_id, None);
        assert_eq!(grid.box_id, table);
        close(grid.border_rect.y, 15.0);
        close(grid.border_rect.height, 60.0);
        let captions: Vec<BoxId> = frags.children(root).filter_map(|id| frags.get(id).map(|f| f.box_id)).filter(|id| *id == top || *id == bottom).collect();
        assert_eq!(captions, vec![top, bottom]);
        close(abs_rect(&frags, root, table).height, 100.0);
    }

    fn layout_with_space(boxes: &BoxTree, table: BoxId, space: &ConstraintSpace) -> (FragmentTree, FragmentId) {
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let root = {
            let mut ctx = LayoutCtx::new(None, boxes, &mut text, &mut fragments, &mut cache);
            layout_table(&mut ctx, table, space)
        };
        (fragments, root)
    }
    fn node(index: u32) -> wave_dom::NodeId {
        wave_dom::NodeId::from_index(index).expect("node")
    }
    fn add_node(tree: &mut BoxTree, parent: Option<BoxId>, kind: BoxKind, style: BoxStyle, node_id: Option<wave_dom::NodeId>) -> BoxId {
        let id = tree.alloc_box_with_style(kind, node_id, style);
        if let Some(parent) = parent { tree.append_child(parent, id); }
        id
    }

    #[test]
    fn table_cells_ignore_inherited_used_inline_and_used_block() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(200.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        let c0 = cell(&mut tree, r, px(100.0, 10.0), 1, 1);
        let child = add(&mut tree, Some(c0), BoxKind::Block, BoxStyle { height: LengthPctAuto::Px(20.0), ..BoxStyle::default() });
        let mut s = space();
        s.used_inline = Some(400.0);
        s.used_block = Some(400.0);
        let (frags, root) = layout_with_space(&tree, table, &s);
        let rect = find(&frags, root, child).border_rect;
        close(rect.width, 100.0);
        close(rect.height, 20.0);
    }

    #[test]
    fn table_without_captions_is_the_grid_box_directly() {
        let mut tree = BoxTree::new();
        let style = BoxStyle {
            width: LengthPctAuto::Px(100.0), overflow_x: OverflowMode::Hidden, overflow_y: OverflowMode::Hidden,
            border: [5.0; 4], padding: [LengthPct::Px(10.0); 4], ..BoxStyle::default()
        };
        let table = add_node(&mut tree, None, BoxKind::Table, style, Some(node(10)));
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, px(40.0, 20.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        let frag = frags.get(root).expect("fragment");
        assert_eq!(frag.node_id, Some(node(10)));
        assert_eq!(frag.box_id, table);
        assert!(frag.clips_overflow());
        rect_is(frag.border_rect, (0.0, 0.0, 130.0, 50.0));
        let row_frag = frags.children(root).next().expect("row");
        assert_eq!(frags.get(row_frag).expect("row").box_id, r);
        assert!(frags.children(root).all(|id| frags.get(id).map(|f| f.box_id) != Some(table)));
        rect_is(abs_rect(&frags, root, c), (15.0, 15.0, 100.0, 20.0));
    }

    #[test]
    fn captioned_table_splits_grid_child_and_keeps_captions_unclipped() {
        let mut tree = BoxTree::new();
        let style = BoxStyle {
            width: LengthPctAuto::Px(100.0), overflow_x: OverflowMode::Hidden, overflow_y: OverflowMode::Hidden,
            border: [5.0; 4], padding: [LengthPct::Px(10.0); 4], ..BoxStyle::default()
        };
        let table = add_node(&mut tree, None, BoxKind::Table, style, Some(node(11)));
        let top = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle { height: LengthPctAuto::Px(15.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, px(40.0, 20.0), 1, 1);
        let bottom = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle { caption_side: CaptionSide::Bottom, height: LengthPctAuto::Px(25.0), ..BoxStyle::default() });
        let (frags, root) = layout(&tree, table);
        let table_frag = frags.get(root).expect("table");
        assert_eq!(table_frag.node_id, Some(node(11)));
        assert!(!table_frag.clips_overflow());
        rect_is(table_frag.border_rect, (0.0, 0.0, 130.0, 90.0));
        let grid_id = frags.children(root).next().expect("grid");
        let grid = frags.get(grid_id).expect("grid");
        assert_eq!(grid.box_id, table);
        assert_eq!(grid.node_id, None);
        assert!(grid.clips_overflow());
        rect_is(grid.border_rect, (0.0, 15.0, 130.0, 50.0));
        let row_id = frags.children(grid_id).next().expect("row");
        assert_eq!(frags.get(row_id).expect("row").box_id, r);
        rect_is(abs_rect(&frags, root, top), (0.0, 0.0, 130.0, 15.0));
        rect_is(abs_rect(&frags, root, bottom), (0.0, 65.0, 130.0, 25.0));
        rect_is(abs_rect(&frags, root, c), (15.0, 30.0, 100.0, 20.0));
        let direct: Vec<BoxId> = frags.children(root).filter_map(|id| frags.get(id).map(|f| f.box_id)).collect();
        assert_eq!(direct, vec![table, top, bottom]);
    }

    #[test]
    fn table_paint_contain_sets_clips_overflow() {
        let mut tree = BoxTree::new();
        let style = BoxStyle { width: LengthPctAuto::Px(100.0), flags: crate::style_extract::FLAG_CLIPS_PAINT_CONTAIN, ..BoxStyle::default() };
        let table = add(&mut tree, None, BoxKind::Table, style);
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(40.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        assert!(frags.get(root).expect("table").clips_overflow());

        let mut tree = BoxTree::new();
        let style = BoxStyle { width: LengthPctAuto::Px(100.0), flags: crate::style_extract::FLAG_CLIPS_PAINT_CONTAIN, ..BoxStyle::default() };
        let table = add(&mut tree, None, BoxKind::Table, style);
        add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle { height: LengthPctAuto::Px(10.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(40.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        assert!(!frags.get(root).expect("table").clips_overflow());
        let grid = frags.children(root).next().expect("grid");
        assert!(frags.get(grid).expect("grid").clips_overflow());
    }

    #[test]
    fn row_and_group_fragments_carry_positioned_and_visibility_flags() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(100.0), ..BoxStyle::default() });
        let group = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle {
            position: PositionKind::Relative, visibility_hidden: true, pointer_events_none: true, ..BoxStyle::default()
        });
        let r = row(&mut tree, group, BoxStyle {
            position: PositionKind::Relative, visibility_hidden: true, pointer_events_none: true, ..BoxStyle::default()
        });
        cell(&mut tree, r, px(40.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        let group_frag = find(&frags, root, group);
        assert!(group_frag.is_positioned());
        assert!(group_frag.visibility_hidden());
        assert!(group_frag.pointer_events_none());
        let row_frag = find(&frags, root, r);
        assert!(row_frag.is_positioned());
        assert!(row_frag.visibility_hidden());
        assert!(row_frag.pointer_events_none());
    }

    #[test]
    fn direct_row_rowspan_cannot_cross_into_row_group() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(100.0), ..BoxStyle::default() });
        let direct = row(&mut tree, table, BoxStyle::default());
        let spanning = cell(&mut tree, direct, px(40.0, 10.0), 1, 2);
        let body = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle::default());
        let grouped = row(&mut tree, body, BoxStyle::default());
        let body_cell = cell(&mut tree, grouped, px(40.0, 20.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, spanning).height, 10.0);
        close(abs_rect(&frags, root, body_cell).height, 20.0);
        close(abs_rect(&frags, root, table).height, 30.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(100.0), ..BoxStyle::default() });
        let r0 = row(&mut tree, table, BoxStyle::default());
        let spanning = cell(&mut tree, r0, px(40.0, 30.0), 1, 2);
        let r1 = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r1, px(40.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, spanning).height, 30.0);
        close(abs_rect(&frags, root, table).height, 30.0);
    }
}
