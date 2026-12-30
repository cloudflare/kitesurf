// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The table grid model: rows, cells, columns, and the collapsed border grid.

use super::stylo::box_layout_edges;
use super::E4;
use crate::box_tree::BoxTree;
use crate::geometry::Direction;
use crate::BoxId;
use wave_dom::Document;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Cell {
    pub(crate) box_id: BoxId,
    pub(crate) row: usize,
    pub(crate) col: usize,
    pub(crate) row_span: usize,
    pub(crate) col_span: usize,
}
#[derive(Default)]
pub(crate) struct Structure {
    pub(crate) rows: Vec<(Option<BoxId>, Option<BoxId>)>,
    pub(crate) cells: Vec<Cell>,
    pub(crate) top_caps: Vec<BoxId>,
    pub(crate) bottom_caps: Vec<BoxId>,
    pub(crate) cols: usize,
    pub(crate) col_specs: Vec<(usize, BoxId)>,
    pub(crate) col_ids: Vec<Option<BoxId>>,
    pub(crate) col_groups: Vec<(usize, usize, BoxId)>,
    pub(crate) collapsed_rows: Vec<bool>,
    pub(crate) collapsed_cols: Vec<bool>,
    pub(crate) empty_groups: Vec<(usize, BoxId)>,
}
#[derive(Default)]
pub(super) struct OccGrid {
    pub(super) cells: Vec<bool>,
    cols: usize,
    rows: usize,
}
impl OccGrid {
    pub(super) fn ensure_rows(&mut self, rows: usize, cols: usize) -> bool {
        let new_cols = self.cols.max(cols);
        let new_rows = self.rows.max(rows);
        if new_rows.checked_mul(new_cols).is_none() {
            return false;
        }
        if new_cols == self.cols {
            if new_rows != self.rows {
                self.cells.resize(new_rows * new_cols, false);
                self.rows = new_rows;
            }
            return true;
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
        true
    }
    pub(super) fn is_occupied(&self, row: usize, col: usize) -> bool {
        if row >= self.rows || col >= self.cols {
            return false;
        }
        self.cells
            .get(row * self.cols + col)
            .copied()
            .unwrap_or(false)
    }
    pub(super) fn mark(&mut self, row: usize, col_start: usize, col_end: usize) {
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
pub(crate) struct Collapsed {
    pub(crate) h: Vec<f32>,
    pub(crate) v: Vec<f32>,
    pub(crate) rows: usize,
    pub(crate) cols: usize,
    pub(crate) row_map: Vec<usize>,
    pub(crate) col_map: Vec<usize>,
}
#[derive(Clone, Copy)]
pub(super) struct LayoutEdge {
    pub(super) width: f32,
    pub(super) style_rank: u8,
    pub(super) hidden: bool,
}
impl LayoutEdge {
    pub(super) const EMPTY: Self = Self {
        width: 0.0,
        style_rank: 0,
        hidden: false,
    };
}
#[derive(Clone, Copy)]
struct LayoutCandidate {
    edge: LayoutEdge,
    elem: u8,
    order: u32,
}
const EMPTY_CANDIDATE: LayoutCandidate = LayoutCandidate {
    edge: LayoutEdge::EMPTY,
    elem: 0,
    order: u32::MAX,
};
#[rustfmt::skip]
fn candidate_wins(a: &LayoutCandidate, b: &LayoutCandidate) -> bool {
    if a.edge.hidden != b.edge.hidden { return a.edge.hidden; }
    if (a.edge.width - b.edge.width).abs() > 1e-4 { return a.edge.width > b.edge.width; }
    if a.edge.style_rank != b.edge.style_rank { return a.edge.style_rank > b.edge.style_rank; }
    if a.elem != b.elem { return a.elem > b.elem; }
    a.order < b.order
}
#[rustfmt::skip]
#[inline]
fn offer_candidate(slots: &mut [LayoutCandidate], index: usize, candidate: LayoutCandidate) {
    let Some(slot) = slots.get_mut(index) else { return; };
    if candidate_wins(&candidate, slot) { *slot = candidate; }
}
#[rustfmt::skip]
fn horizontal_order(side: usize) -> u32 { if side == 2 { 0 } else { 1 } }
#[rustfmt::skip]
fn vertical_order(dir: Direction, side: usize) -> u32 {
    match (dir, side) {
        (Direction::Ltr, 1) | (Direction::Rtl, 3) => 0,
        _ => 1,
    }
}
#[rustfmt::skip]
fn offer_horizontal(
    h: &mut [LayoutCandidate], cols: usize, line: usize, col_start: usize, col_end: usize,
    elem: u8, side: usize, edge: LayoutEdge,
) {
    let order = horizontal_order(side);
    for c in col_start..col_end {
        offer_candidate(h, line * cols + c, LayoutCandidate { edge, elem, order });
    }
}
#[rustfmt::skip]
fn offer_vertical(
    v: &mut [LayoutCandidate], cols: usize, row_start: usize, row_end: usize,
    line: usize, elem: u8, side: usize, edge: LayoutEdge, dir: Direction,
) {
    let order = vertical_order(dir, side);
    for r in row_start..row_end {
        offer_candidate(v, r * (cols + 1) + line, LayoutCandidate { edge, elem, order });
    }
}
#[rustfmt::skip]
fn compact_span(map: &[usize], start: usize, span: usize) -> Option<(usize, usize)> {
    let end = start.saturating_add(span).min(map.len());
    let mut first = None;
    let mut last = 0usize;
    for index in start..end {
        let mapped = map.get(index).copied().unwrap_or(usize::MAX);
        if mapped == usize::MAX { continue; }
        if first.is_none() { first = Some(mapped); }
        last = mapped;
    }
    first.map(|start| (start, last + 1))
}
#[rustfmt::skip]
pub(super) fn cell_column_visible(st: &Structure, cell: &Cell) -> bool {
    let col_end = (cell.col + cell.col_span).min(st.cols);
    (cell.col..col_end).any(|c| !st.collapsed_cols.get(c).copied().unwrap_or(false))
}
#[rustfmt::skip]
#[inline]
pub(super) fn cell_visible(st: &Structure, cell: &Cell) -> bool {
    if st.collapsed_rows.get(cell.row).copied().unwrap_or(false) { return false; }
    if st.collapsed_cols.get(cell.col).copied().unwrap_or(false) { return false; }
    let row_end = (cell.row + cell.row_span).min(st.rows.len());
    let col_end = (cell.col + cell.col_span).min(st.cols);
    let row_ok = (cell.row..row_end).any(|r| !st.collapsed_rows.get(r).copied().unwrap_or(false));
    let col_ok = (cell.col..col_end).any(|c| !st.collapsed_cols.get(c).copied().unwrap_or(false));
    row_ok && col_ok
}
#[rustfmt::skip]
impl Collapsed {
    pub(crate) fn build(boxes: &BoxTree, doc: Option<&Document>, table: BoxId, st: &Structure) -> Self {
        let (orig_rows, orig_cols) = (st.rows.len(), st.cols);
        let mut row_map = vec![usize::MAX; orig_rows];
        let mut col_map = vec![usize::MAX; orig_cols];
        let mut rows = 0usize;
        for r in 0..orig_rows {
            if st.collapsed_rows.get(r).copied().unwrap_or(false) { continue; }
            row_map[r] = rows;
            rows += 1;
        }
        let mut cols = 0usize;
        for c in 0..orig_cols {
            if st.collapsed_cols.get(c).copied().unwrap_or(false) { continue; }
            col_map[c] = cols;
            cols += 1;
        }
        // Colspans and rowspans can make the grid far larger than its number of cells.
        let segments = (rows + 1)
            .checked_mul(cols)
            .and_then(|n| n.checked_add(rows.checked_mul(cols + 1)?));
        if rows == 0 || cols == 0 || segments.is_none() {
            return Self { h: Vec::new(), v: Vec::new(), rows: 0, cols: 0, row_map, col_map };
        }
        let mut h = vec![EMPTY_CANDIDATE; (rows + 1) * cols];
        let mut v = vec![EMPTY_CANDIDATE; rows * (cols + 1)];
        let dir = boxes.style(table).map_or(Direction::Ltr, |s| s.direction);
        let tb = box_layout_edges(boxes, doc, table);
        offer_horizontal(&mut h, cols, 0, 0, cols, 0, 0, tb[0]);
        offer_horizontal(&mut h, cols, rows, 0, cols, 0, 2, tb[2]);
        offer_vertical(&mut v, cols, 0, rows, 0, 0, 3, tb[3], dir);
        offer_vertical(&mut v, cols, 0, rows, cols, 0, 1, tb[1], dir);
        let mut prev_group: Option<BoxId> = None;
        for r in 0..orig_rows {
            let rr = row_map[r];
            if rr == usize::MAX { continue; }
            let (rid, gid) = st.rows[r];
            if let Some(id) = rid {
                let e = box_layout_edges(boxes, doc, id);
                offer_horizontal(&mut h, cols, rr, 0, cols, 4, 0, e[0]);
                offer_horizontal(&mut h, cols, rr + 1, 0, cols, 4, 2, e[2]);
                offer_vertical(&mut v, cols, rr, rr + 1, 0, 4, 3, e[3], dir);
                offer_vertical(&mut v, cols, rr, rr + 1, cols, 4, 1, e[1], dir);
            }
            if let Some(g) = gid {
                let e = box_layout_edges(boxes, doc, g);
                let group_start = prev_group != Some(g);
                let next_group = (r + 1..orig_rows)
                    .find(|&next_r| row_map[next_r] != usize::MAX)
                    .map(|next_r| st.rows[next_r].1);
                let group_end = next_group.map_or(true, |next| next != gid);
                if group_start { offer_horizontal(&mut h, cols, rr, 0, cols, 3, 0, e[0]); }
                if group_end { offer_horizontal(&mut h, cols, rr + 1, 0, cols, 3, 2, e[2]); }
                offer_vertical(&mut v, cols, rr, rr + 1, 0, 3, 3, e[3], dir);
                offer_vertical(&mut v, cols, rr, rr + 1, cols, 3, 1, e[1], dir);
            }
            prev_group = gid;
        }
        for c in 0..orig_cols {
            let cc = col_map[c];
            if cc == usize::MAX { continue; }
            let Some(id) = st.col_ids.get(c).copied().flatten() else { continue; };
            let e = box_layout_edges(boxes, doc, id);
            offer_horizontal(&mut h, cols, 0, cc, cc + 1, 2, 0, e[0]);
            offer_horizontal(&mut h, cols, rows, cc, cc + 1, 2, 2, e[2]);
            offer_vertical(&mut v, cols, 0, rows, cc, 2, 3, e[3], dir);
            offer_vertical(&mut v, cols, 0, rows, cc + 1, 2, 1, e[1], dir);
        }
        for &(start, end, gid) in &st.col_groups {
            let e = box_layout_edges(boxes, doc, gid);
            let mut first = None;
            let mut last = None;
            for c in start.min(orig_cols)..end.min(orig_cols) {
                let cc = col_map[c];
                if cc == usize::MAX { continue; }
                if first.is_none() { first = Some(cc); }
                last = Some(cc);
                offer_horizontal(&mut h, cols, 0, cc, cc + 1, 1, 0, e[0]);
                offer_horizontal(&mut h, cols, rows, cc, cc + 1, 1, 2, e[2]);
            }
            if let (Some(first), Some(last)) = (first, last) {
                offer_vertical(&mut v, cols, 0, rows, first, 1, 3, e[3], dir);
                offer_vertical(&mut v, cols, 0, rows, last + 1, 1, 1, e[1], dir);
            }
        }
        for cell in &st.cells {
            if !cell_visible(st, cell) { continue; }
            let Some((r0, r1)) = compact_span(&row_map, cell.row, cell.row_span) else { continue; };
            let Some((c0, c1)) = compact_span(&col_map, cell.col, cell.col_span) else { continue; };
            let e = box_layout_edges(boxes, doc, cell.box_id);
            offer_horizontal(&mut h, cols, r0, c0, c1, 5, 0, e[0]);
            offer_horizontal(&mut h, cols, r1, c0, c1, 5, 2, e[2]);
            offer_vertical(&mut v, cols, r0, r1, c0, 5, 3, e[3], dir);
            offer_vertical(&mut v, cols, r0, r1, c1, 5, 1, e[1], dir);
        }
        let widths = |slots: &[LayoutCandidate]| {
            slots.iter().map(|c| if c.edge.hidden { 0.0 } else { c.edge.width }).collect::<Vec<f32>>()
        };
        Self { h: widths(&h), v: widths(&v), rows, cols, row_map, col_map }
    }
    pub(crate) fn outer(&self) -> E4 {
        if self.rows == 0 || self.cols == 0 { return [0.0; 4]; }
        let (cols, rows) = (self.cols, self.rows);
        let h = |l: usize| (0..cols).map(|c| self.h[l * cols + c]).fold(0.0, f32::max);
        let v = |l: usize| (0..rows).map(|r| self.v[r * (cols + 1) + l]).fold(0.0, f32::max);
        [h(0), v(cols), h(rows), v(0)]
    }
    pub(crate) fn cell_edges(&self, cell: &Cell) -> E4 {
        if self.rows == 0 || self.cols == 0 { return [0.0; 4]; }
        let Some((r0, r1)) = compact_span(&self.row_map, cell.row, cell.row_span) else { return [0.0; 4]; };
        let Some((c0, c1)) = compact_span(&self.col_map, cell.col, cell.col_span) else { return [0.0; 4]; };
        let cols = self.cols;
        let h = |l: usize| (c0..c1).map(|c| self.h.get(l * cols + c).copied().unwrap_or(0.0)).fold(0.0, f32::max);
        let v = |l: usize| (r0..r1).map(|r| self.v.get(r * (cols + 1) + l).copied().unwrap_or(0.0)).fold(0.0, f32::max);
        [h(r0) * 0.5, v(c1) * 0.5, h(r1) * 0.5, v(c0) * 0.5]
    }
}
