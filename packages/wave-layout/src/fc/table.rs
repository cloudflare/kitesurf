// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Tables Level 3 sizing, border models, and grid layout.

use crate::box_builder::parse_table_span;
use crate::box_tree::{BoxKind, BoxNode, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace, KeyHasher, OuterHeights};
use crate::fc::block::{cell_block_sizing, ratio_border_box, solve_auto_margins};
use crate::fc::probe::Trial;
use crate::fc::replaced_oof::{attach_in_tree_order, place_oof_candidates, PlacedOof};
use crate::fc::{
    border_box_size, box_border_size, content_box_size, rect, relative_offset, union_rect,
    LayoutCtx,
};
use crate::fragment::{FragmentInit, LayoutCache};
use crate::geometry::{
    Direction, IntrinsicSizes, LogicalRect, LogicalSize, PhysicalEdges, PhysicalRect, PhysicalSize,
    WritingMode,
};
use crate::sort::sort_keyed;
use crate::style_extract::{
    AlignValue, BorderCollapse, BoxSizing, BoxStyle, CaptionSide, DisplayMode, FloatSide,
    LengthPctAuto, OverflowMode, PositionKind, TableLayoutMode, VerticalAlign,
};
use crate::{BoxId, FragmentId};
use rustc_hash::FxHashMap;
use std::hash::{Hash, Hasher};
use style::values::computed::{BorderSideWidth, BorderStyle as StyloBorderStyle, Visibility};
use wave_dom::{Document, NodeId};

mod columns;
#[cfg(test)]
mod kept_trials;
#[cfg(test)]
mod large_collapsed;
pub(crate) use columns::Columns;
type Ctx<'a> = LayoutCtx<'a>;
type E4 = [f32; 4];
const MAX_SPAN: usize = 1000;
#[cfg(test)]
thread_local! {
    /// Give up every trial, so each cell is laid out again. A page has to look the same.
    pub(crate) static GIVE_UP_TRIALS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Trials that became the layout of their cell.
    pub(crate) static KEPT_TRIALS: std::cell::Cell<u32> = const { std::cell::Cell::new(0) };
}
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
struct OccGrid {
    cells: Vec<bool>,
    cols: usize,
    rows: usize,
}
impl OccGrid {
    fn ensure_rows(&mut self, rows: usize, cols: usize) -> bool {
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
pub(crate) struct Collapsed {
    pub(crate) h: Vec<f32>,
    pub(crate) v: Vec<f32>,
    pub(crate) rows: usize,
    pub(crate) cols: usize,
    pub(crate) row_map: Vec<usize>,
    pub(crate) col_map: Vec<usize>,
}
#[derive(Clone, Copy)]
struct LayoutEdge {
    width: f32,
    style_rank: u8,
    hidden: bool,
}
impl LayoutEdge {
    const EMPTY: Self = Self {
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
fn layout_edge_from_computed(width: &BorderSideWidth, style: StyloBorderStyle) -> LayoutEdge {
    if matches!(style, StyloBorderStyle::Hidden) {
        return LayoutEdge { width: 0.0, style_rank: 9, hidden: true };
    }
    let style_rank = match style {
        StyloBorderStyle::Double => 8,
        StyloBorderStyle::Solid => 7,
        StyloBorderStyle::Dashed => 6,
        StyloBorderStyle::Dotted => 5,
        StyloBorderStyle::Ridge => 4,
        StyloBorderStyle::Outset => 3,
        StyloBorderStyle::Groove => 2,
        StyloBorderStyle::Inset => 1,
        _ => 0,
    };
    let width = if style_rank == 0 { 0.0 } else { width.0.to_f32_px().max(0.0) };
    LayoutEdge { width, style_rank, hidden: false }
}
#[rustfmt::skip]
fn layout_edges_from_doc(doc: &Document, node: NodeId) -> Option<[LayoutEdge; 4]> {
    doc.with_computed_style(node, |cv| {
        let b = cv.get_border();
        [
            layout_edge_from_computed(&b.border_top_width, b.border_top_style),
            layout_edge_from_computed(&b.border_right_width, b.border_right_style),
            layout_edge_from_computed(&b.border_bottom_width, b.border_bottom_style),
            layout_edge_from_computed(&b.border_left_width, b.border_left_style),
        ]
    })
}
#[rustfmt::skip]
fn box_layout_edges(boxes: &BoxTree, doc: Option<&Document>, id: BoxId) -> [LayoutEdge; 4] {
    if let (Some(doc), Some(node)) = (doc, boxes.get(id).and_then(|n| n.node_id)) {
        if let Some(edges) = layout_edges_from_doc(doc, node) { return edges; }
    }
    boxes.style(id).map_or([LayoutEdge::EMPTY; 4], |style| {
        edges(style.border).map(|width| LayoutEdge {
            width,
            style_rank: if width > 0.0 { 7 } else { 0 },
            hidden: false,
        })
    })
}
#[rustfmt::skip]
fn box_visibility_collapse(boxes: &BoxTree, doc: Option<&Document>, id: Option<BoxId>) -> bool {
    let (Some(doc), Some(id)) = (doc, id) else { return false; };
    let Some(node) = boxes.get(id).and_then(|n| n.node_id) else { return false; };
    doc.with_computed_style(node, |cv| {
        matches!(cv.get_inherited_box().visibility, Visibility::Collapse)
    }).unwrap_or(false)
}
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
fn ensure_col_id(col_ids: &mut Vec<Option<BoxId>>, index: usize, id: Option<BoxId>) {
    while col_ids.len() <= index { col_ids.push(None); }
    col_ids[index] = id;
}
#[rustfmt::skip]
fn row_table_baseline(
    row_cells: &[usize], laid: &[CellPlan<'_>], cell_rects: &[PhysicalRect], st: &Structure,
    row_y: f32, row_height: f32, row_baseline: Option<f32>,
    phys_table_size: PhysicalSize, mode: WritingMode, dir: Direction,
) -> Option<f32> {
    if let Some(baseline) = row_baseline {
        let first_block = row_cells.iter()
            .filter(|&&idx| cell_visible(st, &laid[idx].cell))
            .map(|&idx| cell_rects[idx].to_logical(phys_table_size, mode, dir).origin.block)
            .fold(None, |acc: Option<f32>, block| Some(acc.map_or(block, |old| old.min(block))))?;
        return Some(first_block + baseline);
    }
    // Without a cell aligned by its baseline, it is the end of the lowest content box.
    let mut content_end: Option<f32> = None;
    for &idx in row_cells.iter().filter(|&&idx| cell_visible(st, &laid[idx].cell)) {
        let rect = cell_rects[idx].to_logical(phys_table_size, mode, dir);
        let p = pe(laid[idx].padding).to_logical(mode, dir);
        let b = pe(laid[idx].border).to_logical(mode, dir);
        let end = rect.origin.block + rect.size.block - p.block_end - b.block_end;
        content_end = Some(content_end.map_or(end, |old: f32| old.max(end)));
    }
    content_end.or(Some(row_y + row_height))
}
#[rustfmt::skip]
fn cell_column_visible(st: &Structure, cell: &Cell) -> bool {
    let col_end = (cell.col + cell.col_span).min(st.cols);
    (cell.col..col_end).any(|c| !st.collapsed_cols.get(c).copied().unwrap_or(false))
}
#[rustfmt::skip]
#[inline]
fn cell_visible(st: &Structure, cell: &Cell) -> bool {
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
pub(crate) struct CellPlan<'a> {
    pub(crate) cell: &'a Cell,
    pub(crate) natural: f32,
    /// The natural height without the height that the cell has itself.
    pub(crate) content: f32,
    pub(crate) line: Option<f32>,
    pub(crate) padding: E4,
    pub(crate) border: E4,
    pub(crate) width: f32,
    pub(crate) frag: Option<FragmentId>,
    /// A trial layout at the probed width, which can be the cell's layout once its height is set.
    trial: Option<Trial>,
    /// The absolute block position that the trial was laid out at.
    trial_y: f32,
}
impl CellPlan<'_> {
    /// The first baseline, or the end of the content without one. An empty cell has none.
    fn baseline(&self) -> Option<f32> {
        let end = self.padding[2] + self.border[2];
        let edges = self.padding[0] + self.border[0] + end;
        self.line
            .or_else(|| (self.content > edges + 1e-4).then_some(self.content - end))
    }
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
    offset: (f32, f32),
    frag: Option<FragmentId>,
}
pub(crate) struct Run<'a, 'b, 'c> {
    pub(crate) ctx: &'a mut Ctx<'b>,
    pub(crate) boxes: &'b BoxTree,
    pub(crate) space: &'c ConstraintSpace,
    pub(crate) table_mode: WritingMode,
    pub(crate) table_dir: Direction,
    /// What percentage paddings of the captions, and then of the cells, refer to.
    pub(crate) percent_basis: f32,
    pub(crate) exclusions: ExclusionSpace,
}

/// Row-sized buffers of one table layout, kept across tables and passes.
#[derive(Default)]
pub(crate) struct TableScratch {
    probe_heights: Vec<f32>,
    definite: Vec<bool>,
    rows: Vec<f32>,
    row_definite: Vec<bool>,
    row_percent: Vec<f32>,
}

impl TableScratch {
    pub(super) fn clear(&mut self) {
        self.probe_heights.clear();
        self.definite.clear();
        self.rows.clear();
        self.row_definite.clear();
        self.row_percent.clear();
    }
}

/// Buffers of a normalized anonymous cell copy, kept across cells.
#[derive(Default)]
pub(crate) struct CellScratch {
    map: Vec<(BoxId, BoxId)>,
    sources: FxHashMap<BoxId, BoxId>,
    stack: Vec<FragmentId>,
    children: Vec<FragmentId>,
}

impl CellScratch {
    pub(super) fn clear(&mut self) {
        self.map.clear();
        self.sources.clear();
        self.stack.clear();
        self.children.clear();
    }
}

fn logical_slot_indices(mode: WritingMode, dir: Direction) -> (usize, usize, usize, usize) {
    crate::fc::align::side_indices(mode, dir)
}

fn vertical_table_style(style: &BoxStyle, mode: WritingMode, dir: Direction) -> BoxStyle {
    let mut out = style.clone();
    out.width = style.height;
    out.height = style.width;
    let (is, ie, bs, be) = logical_slot_indices(mode, dir);
    let map = |values: &[f32; 4]| [values[bs], values[ie], values[be], values[is]];
    let map_lp = |values: &[crate::style_extract::LengthPct; 4]| {
        [values[bs], values[ie], values[be], values[is]]
    };
    let map_auto = |values: &[crate::style_extract::LengthPctAuto; 4]| {
        [values[bs], values[ie], values[be], values[is]]
    };
    out.set_rare(|rare| {
        rare.min_width = style.min_height();
        rare.min_height = style.min_width();
        rare.max_width = style.max_height();
        rare.max_height = style.max_width();
        rare.border_spacing = (style.border_spacing().1, style.border_spacing().0);
        rare.padding = map_lp(&style.padding());
        rare.inset = map_auto(&style.inset());
    });
    out.border = map(&style.border);
    out.margin = map_auto(&style.margin);
    out
}

fn table_layout_space(
    space: &ConstraintSpace,
    mode: WritingMode,
    dir: Direction,
) -> ConstraintSpace {
    let src_vertical = space.writing_mode.is_vertical();
    let (aw, ah) = if src_vertical {
        (space.available.block, space.available.inline)
    } else {
        (space.available.inline, space.available.block)
    };
    let (pw, ph) = if src_vertical {
        (space.pct_block, space.pct_inline)
    } else {
        (space.pct_inline, space.pct_block)
    };
    let (fw, fh) = if src_vertical {
        (space.fixed_block, space.fixed_inline)
    } else {
        (space.fixed_inline, space.fixed_block)
    };
    let (uw, uh) = if src_vertical {
        (space.used_block, space.used_inline)
    } else {
        (space.used_inline, space.used_block)
    };
    let vertical = mode.is_vertical();
    let (ai, ab) = if vertical { (ah, aw) } else { (aw, ah) };
    let (pi, pb) = if vertical { (ph, pw) } else { (pw, ph) };
    let (fi, fb) = if vertical { (fh, fw) } else { (fw, fh) };
    let (ui, ub) = if vertical { (uh, uw) } else { (uw, uh) };
    let mut out = space.clone();
    out.writing_mode = mode;
    out.direction = dir;
    out.orthogonal = false;
    out.ignore_preferred_inline = false;
    out.set_annotation_space(0.0);
    out.set_trim_start(false);
    out.set_trim_end(false);
    out.available = LogicalSize {
        inline: ai,
        block: ab,
    };
    out.pct_inline = pi;
    out.pct_block = pb;
    out.fixed_inline = fi;
    out.fixed_block = fb;
    out.used_inline = ui;
    out.used_block = ub;
    out
}
#[rustfmt::skip]
impl<'a, 'b, 'c> Run<'a, 'b, 'c> {
    fn basis(&self) -> f32 { self.space.pct_inline.unwrap_or(self.space.available.inline).max(0.0) }
    pub(crate) fn columns(&mut self, st: &Structure, col: Option<&Collapsed>, gap: f32, table_id: BoxId, fixed_layout: bool) -> Columns {
        let heights = if self.ctx.reads_free_height(self.space) { OuterHeights::All } else { OuterHeights::Percentages };
        let mut hasher = KeyHasher::new();
        table_id.hash(&mut hasher);
        fixed_layout.hash(&mut hasher);
        col.is_some().hash(&mut hasher);
        gap.to_bits().hash(&mut hasher);
        (self.table_mode as u8).hash(&mut hasher);
        (self.table_dir as u8).hash(&mut hasher);
        self.space.layout_cache_hash(heights).hash(&mut hasher);
        let key = (table_id, hasher.finish());
        if let Some(cached) = self.ctx.table_columns.get(&key) { return cached.clone(); }
        let boxes = self.boxes;
        let vertical = self.table_mode.is_vertical();
        let mut out = Columns::new(st.cols);
        for col_index in 0..st.cols {
            if st.collapsed_cols.get(col_index).copied().unwrap_or(false) { continue; }
            match column_width(boxes, st, col_index, vertical) {
                LengthPctAuto::Px(width) => {
                    out.min[col_index] = width.max(0.0);
                    out.max[col_index] = width.max(0.0);
                    out.fixed[col_index] = true;
                }
                LengthPctAuto::Percent(percent) => out.ask_percent(col_index, percent),
                _ => {}
            }
        }
        // The content of the other cells does not widen a column that has a width.
        for cell in st.cells.iter().filter(|cell| cell.col_span == 1 && cell_column_visible(st, cell)) {
            let width = style_of(boxes, cell.box_id)
                .map(|style| if vertical { style.height } else { style.width });
            if matches!(width, Some(LengthPctAuto::Px(_))) { out.fixed[cell.col] = true; }
        }
        // A cell shares its width between columns by what the cells over fewer of them ask for.
        let mut spanning: Vec<usize> = (0..st.cells.len()).filter(|&idx| st.cells[idx].col_span > 1).collect();
        sort_keyed(&mut spanning, &mut |&idx| (st.cells[idx].col_span, 0));
        let single = (0..st.cells.len()).filter(|&idx| st.cells[idx].col_span == 1);
        {
            for idx in single.chain(spanning) {
                let cell = st.cells[idx];
                if !cell_column_visible(st, &cell) { continue; }
                let Some(style) = style_of(boxes, cell.box_id) else { continue };
                // A percentage has no size to refer to yet.
                let p = padding_edges(style, 0.0);
                let b = cell_border(style, col, &cell);
                let inset = if vertical { p[0] + p[2] + b[0] + b[2] } else { p[1] + p[3] + b[1] + b[3] };
                let content = match specified_px(style.height).filter(|_| !vertical && !style.writing_mode.is_vertical()) {
                    // A child with a ratio gets its width from the height of the cell.
                    Some(height) => {
                        let inset = p[0] + p[2] + b[0] + b[2];
                        let height = match cell_block_sizing(BoxKind::TableCell, style, self.space) {
                            BoxSizing::BorderBox => height - inset,
                            BoxSizing::ContentBox => height,
                        };
                        let mut space = self.space.clone();
                        space.pct_block = Some(height.max(0.0));
                        space.fixed_block = None;
                        space.definite_block = false;
                        self.ctx.measure_cell(cell.box_id, &space)
                    }
                    None => self.ctx.measure_cell(cell.box_id, self.space),
                };
                let (min_inline, max_inline, inline_style) = if vertical {
                    (style.min_height(), style.max_height(), style.height)
                } else {
                    (style.min_width(), style.max_width(), style.width)
                };
                // A limit in percent has no size to refer to yet and does not count.
                let min_bound = min_inline.resolve(None).map(|v| box_border_size(style, v.max(0.0), inset)).unwrap_or(inset).max(inset);
                let max_bound = max_inline.resolve(None).map(|v| box_border_size(style, v.max(0.0), inset)).unwrap_or(f32::INFINITY).max(min_bound);
                let min = (content.min_content.max(0.0) + inset).max(min_bound).min(max_bound);
                let mut max = (content.max_content.max(content.min_content).max(0.0) + inset).max(min_bound).min(max_bound).max(min);
                let percent = match inline_style { LengthPctAuto::Percent(percent) => Some(percent), _ => None };
                let width = matches!(inline_style, LengthPctAuto::Px(_)).then(|| inline_style.resolve(None)).flatten()
                    .map(|w| box_border_size(style, w.max(0.0), inset).max(min_bound).min(max_bound));
                if let Some(w) = width {
                    max = w;
                }
                max = max.max(min);
                if cell.col_span == 1 {
                    out.min[cell.col] = out.min[cell.col].max(min);
                    if width.is_some() || !out.fixed[cell.col] {
                        out.max[cell.col] = out.max[cell.col].max(max);
                    }
                    if let Some(percent) = percent { out.ask_percent(cell.col, percent); }
                    continue;
                }
                let end = (cell.col + cell.col_span).min(st.cols);
                let span_gap = gap * end.saturating_sub(cell.col).saturating_sub(1) as f32;
                if cell.col < end {
                    if let Some(percent) = percent { out.ask_percent_across(cell.col..end, percent); }
                    out.ask_across(cell.col..end, (min - span_gap).max(0.0), (max - span_gap).max(0.0), width.is_some());
                }
            }
        }
        for i in 0..st.cols {
            if st.collapsed_cols.get(i).copied().unwrap_or(false) {
                out.min[i] = 0.0;
                out.max[i] = 0.0;
                out.fixed[i] = true;
                out.percent[i] = None;
            }
        }
        out.finish();
        self.ctx.table_columns.insert(key, out.clone());
        out
    }
    fn fixed(&self, st: &Structure, col: Option<&Collapsed>, grid_avail: f32, content_width: f32, basis: f32, sx: f32) -> Vec<f32> {
        let boxes = self.boxes;
        let mut slots: Vec<Option<FixedColumn>> = vec![None; st.cols];
        collect_fixed_cols(boxes, st, &mut slots, self.table_mode.is_vertical());
        collect_fixed_cells(boxes, st, col, &mut slots, content_width, basis, sx);
        let mut widths = resolve_fixed_columns(&slots, grid_avail);
        for (i, width) in widths.iter_mut().enumerate() {
            if st.collapsed_cols.get(i).copied().unwrap_or(false) { *width = 0.0; }
        }
        widths
    }
    pub(crate) fn leaf_space(&self, id: BoxId, width: f32, p: E4, b: E4) -> ConstraintSpace {
        let inset = inline_edges(p, b, self.table_mode.is_vertical());
        let content = (width - inset).max(0.0);
        let mut child = self.space.clone();
        child.available.inline = content;
        child.pct_inline = Some(content);
        child.fixed_inline = Some(content);
        child.pct_block = None;
        child.fixed_block = None;
        child.definite_block = false;
        child.used_inline = Some(content);
        child.used_block = None;
        child.set_border_override(Some(b));
        child.is_new_bfc = true;
        child.orthogonal = false;
        child.ignore_preferred_inline = false;
        child.empties_scrollers = false;
        child.set_annotation_space(0.0);
        child.set_trim_start(false);
        child.set_trim_end(false);
        let node = self.boxes.get(id);
        let style = style_of(self.boxes, id);
        self.refer_padding(style, &mut child, content);
        let child_mode = match (node, style) {
            (Some(n), Some(s)) if n.node_id.is_some() => s.writing_mode,
            _ => self.table_mode,
        };
        let child_dir = style.map_or(self.table_dir, |s| s.direction);
        if child_mode != self.table_mode || child_dir != self.table_dir {
            crate::fc::block::reproject_space(&child, child_mode, child_dir)
        } else {
            child
        }
    }
    /// The height of a cell, the height of its content with its edges, and its first baseline.
    pub(crate) fn probe_leaf(&mut self, id: BoxId, width: f32, p: E4, b: E4, abs_y: f32, has_table_height: bool) -> (f32, f32, Option<f32>, Option<Trial>) {
        let mut child = self.leaf_space(id, width, p, b);
        child.abs_block_y = abs_y;
        child.empties_scrollers = has_table_height;
        let style = style_of(self.boxes, id).filter(|s| !s.writing_mode.is_vertical());
        let Some((style, own)) = style.and_then(|s| Some((s, specified_px(s.height)?.max(0.0)))) else {
            let (probed, trial) = self.ctx.try_out(id, &child);
            return (probed.size.height, probed.size.height, probed.first_baseline, trial);
        };
        // Percentages in the cell wait for its used height. Only images refer to its own one.
        let inset = p[0] + p[2] + b[0] + b[2];
        let own = border_box_size(own, inset, cell_block_sizing(BoxKind::TableCell, style, self.space));
        child.set_content_sized(Some(id));
        child.set_replaced_block(Some(own - inset));
        child.empties_scrollers = true;
        let probed = self.ctx.probe(id, &child);
        (probed.size.height.max(own), probed.size.height, probed.first_baseline, None)
    }
    /// Make each row high enough for its cells once their baselines are at the same height. A cell
    /// over several rows moves the others down, but what it has below its baseline is not all here.
    fn fit_baselines(&mut self, st: &Structure, laid: &mut [CellPlan<'_>], row_cells: &[Vec<usize>], rows: &mut [f32]) {
        let boxes = self.boxes;
        if self.table_mode.is_vertical() { return; }
        for (cells, height) in row_cells.iter().zip(rows) {
            if cells.len() < 2 { continue; }
            let is_aligned = |plan: &CellPlan| cell_visible(st, &plan.cell)
                && style_of(boxes, plan.cell.box_id).is_some_and(|s| baseline_aligned(s.vertical_align) && !s.writing_mode.is_vertical());
            let mut top = 0.0f32;
            for &idx in cells {
                if !is_aligned(&laid[idx]) { continue; }
                top = top.max(laid[idx].baseline().unwrap_or(0.0));
            }
            for &idx in cells {
                if laid[idx].cell.row_span != 1 || !is_aligned(&laid[idx]) { continue; }
                let Some(baseline) = laid[idx].baseline() else { continue };
                if top + laid[idx].content - baseline <= *height + 1e-3 { continue; }
                *height = height.max(top + laid[idx].content - baseline);
            }
        }
    }
    /// Whether an anonymous cell is laid out from a copy with the table's writing mode.
    fn needs_normalize(&self, cell_id: BoxId) -> bool {
        let orig_mode = style_of(self.boxes, cell_id).map_or(self.table_mode, |s| s.writing_mode);
        self.boxes.get(cell_id).is_some_and(|n| n.node_id.is_none())
            && (orig_mode != self.table_mode || cell_needs_inline_grouping(self.boxes, cell_id))
    }
    fn probe_cell_width(&mut self, cell_id: BoxId, child: &ConstraintSpace) -> f32 {
        if !self.needs_normalize(cell_id) {
            return self.ctx.probe(cell_id, child).size.width;
        }
        let mark = self.ctx.fragments.mark();
        let oof_mark = self.ctx.oof_candidates.len();
        let prev_suppress = self.ctx.suppress_cache;
        self.ctx.suppress_cache = true;
        let frag = self.layout_cell(cell_id, child);
        let width = self.ctx.fragments.get(frag).map_or(0.0, |f| f.border_rect.width);
        self.ctx.fragments.rollback(mark);
        self.ctx.fragments.release();
        self.ctx.oof_candidates.truncate(oof_mark);
        self.ctx.suppress_cache = prev_suppress;
        width
    }
    fn layout_cell(&mut self, cell_id: BoxId, child: &ConstraintSpace) -> FragmentId {
        if !self.needs_normalize(cell_id) {
            return self.ctx.layout_child(cell_id, child, &mut self.exclusions);
        }
        // The copies of the boxes are gone after this layout, so it is the only one that can give
        // the text its lines, wherever the cell is.
        let mut child = child.clone();
        child.keep_inline_band = (f32::NEG_INFINITY, f32::INFINITY);
        let orig_mode = style_of(self.boxes, cell_id).map_or(self.table_mode, |s| s.writing_mode);
        let CellScratch {
            mut map,
            mut sources,
            mut stack,
            mut children,
        } = self.ctx.take_cell_scratch();
        let mut temp_boxes = BoxTree::new();
        let Some(temp_cell) = copy_cell_subtree(
            self.boxes, cell_id, &mut temp_boxes, self.table_mode, orig_mode, &mut map, true, 0,
        ) else {
            self.ctx.return_cell_scratch(CellScratch { map, sources, stack, children });
            return self.ctx.layout_child(cell_id, &child, &mut self.exclusions);
        };
        let mut cache = LayoutCache::new();
        let mut exclusions = ExclusionSpace::new();
        let mut temp_ctx = LayoutCtx::new(self.ctx.doc, &temp_boxes, &mut *self.ctx.text, &mut *self.ctx.fragments, &mut cache);
        temp_ctx.suppress_cache = true;
        temp_ctx.cache_enabled = false;
        temp_ctx.has_cell_rows = self.ctx.has_cell_rows;
        let frag = temp_ctx.layout_child(temp_cell, &child, &mut exclusions);
        let temp_oofs = std::mem::take(&mut temp_ctx.oof_candidates);
        drop(temp_ctx);
        sources.extend(map.drain(..).map(|(src, temp)| (temp, src)));
        stack.push(frag);
        while let Some(id) = stack.pop() {
            children.clear();
            children.extend(self.ctx.fragments.children(id));
            if let Some(fragment) = self.ctx.fragments.get_mut(id) {
                if let Some(src) = sources.get(&fragment.box_id) {
                    fragment.box_id = *src;
                }
            }
            stack.extend(children.iter().copied());
        }
        for mut candidate in temp_oofs {
            if let Some(src) = sources.get(&candidate.box_id) {
                candidate.box_id = *src;
            }
            self.ctx.oof_candidates.push(candidate);
        }
        self.ctx.return_cell_scratch(CellScratch {
            map,
            sources,
            stack,
            children,
        });
        frag
    }

    fn cell_space(&self, id: BoxId, content_w: f32, content_h: f32, use_inline: bool, use_block: bool) -> ConstraintSpace {
        let node = self.boxes.get(id);
        let style = style_of(self.boxes, id);
        let child_mode = match (node, style) {
            (Some(n), Some(s)) if n.node_id.is_some() => s.writing_mode,
            _ => self.table_mode,
        };
        let child_dir = style.map_or(self.table_dir, |s| s.direction);
        let (inline, block) = if child_mode.is_vertical() { (content_h.max(0.0), content_w.max(0.0)) } else { (content_w.max(0.0), content_h.max(0.0)) };
        let mut child = self.space.clone();
        child.writing_mode = child_mode;
        child.direction = child_dir;
        child.orthogonal = false;
        child.ignore_preferred_inline = false;
        child.available = LogicalSize { inline, block };
        child.pct_inline = Some(inline);
        child.fixed_inline = Some(inline);
        child.pct_block = use_block.then_some(block);
        child.fixed_block = use_block.then_some(block);
        child.definite_block = use_block;
        child.pct_block_from_cell = use_block;
        child.used_inline = use_inline.then_some(inline);
        child.used_block = use_block.then_some(block);
        child.is_new_bfc = true;
        child.set_annotation_space(0.0);
        child.set_trim_start(false);
        child.set_trim_end(false);
        self.refer_padding(style, &mut child, inline);
        child
    }
    /// Let a box with percentage padding resolve it against the table instead of its own width.
    fn refer_padding(&self, style: Option<&BoxStyle>, child: &mut ConstraintSpace, content: f32) {
        if style.is_some_and(|style| padding_edges(style, 0.0) != padding_edges(style, 100.0)) {
            child.pct_inline = Some(self.percent_basis);
            child.used_inline = Some(content);
        }
    }
    fn layout_leaf_at(&mut self, id: BoxId, width: f32, p: E4, b: E4, abs_y: f32) -> FragmentId {
        let mut child = self.leaf_space(id, width, p, b);
        child.abs_block_y = abs_y;
        self.ctx.layout_child(id, &child, &mut self.exclusions)
    }
    /// Relative offsets count from the content box of the table, the rest from its border box.
    fn plan_captions(&mut self, caps: &[BoxId], content: f32, table: (f32, Option<f32>)) -> Vec<CapPlan> {
        let boxes = self.boxes;
        let vertical = self.table_mode.is_vertical();
        let mut laid = Vec::with_capacity(caps.len());
        for (id, style) in caps.iter().filter_map(|id| style_of(boxes, *id).map(|s| (*id, s))) {
            let (p, b, m) = (padding_edges(style, content), edges(style.border), margin_edges(style.margin, content));
            let inset = inline_edges(p, b, vertical);
            let auto_w = (content - if vertical { m[0] + m[2] } else { m[1] + m[3] }).max(0.0);
            let inline_style = if vertical { style.height } else { style.width };
            let width = match inline_style.resolve(Some(content)) {
                Some(v) => box_border_size(style, v.max(0.0), inset),
                None => auto_w.max(inset),
            };
            let (cb_width, cb_height) = if vertical { (table.1, Some(table.0)) } else { (Some(table.0), table.1) };
            let offset = relative_offset(style, cb_width, cb_height, style.direction);
            laid.push(CapPlan { id, margin: m, padding: p, border: b, width, height: 0.0, y: 0.0, offset, frag: None });
        }
        laid
    }
    fn layout_captions(&mut self, caps: &mut [CapPlan], start_y: f32) {
        let vertical = self.table_mode.is_vertical();
        let (_, _, start, end) = logical_slot_indices(self.table_mode, self.table_dir);
        let mut cursor = start_y;
        for cap in caps.iter_mut() {
            cursor += cap.margin[start];
            cap.y = cursor;
            let abs_y = self.space.abs_block_y + if vertical { 0.0 } else { cap.y };
            let frag = self.layout_leaf_at(cap.id, cap.width, cap.padding, cap.border, abs_y);
            cap.frag = Some(frag);
            cap.height = self.ctx.fragments.get(frag).map_or(0.0, |f| if vertical { f.border_rect.width } else { f.border_rect.height });
            cursor += cap.height + cap.margin[end];
        }
    }
    pub(crate) fn plan_cells<'s>(&mut self, st: &'s Structure, col: Option<&Collapsed>, widths: &[f32], sx: f32) -> Vec<CellPlan<'s>> {
        let boxes = self.boxes;
        let mut laid = Vec::with_capacity(st.cells.len());
        for (cell, style) in st.cells.iter().filter_map(|c| style_of(boxes, c.box_id).map(|s| (c, s))) {
            let width = spanned_size(widths, &st.collapsed_cols, cell.col, cell.col_span, sx);
            let b = cell_border(style, col, cell);
            let p = padding_edges(style, self.percent_basis);
            laid.push(CellPlan { cell, natural: 0.0, content: 0.0, line: None, padding: p, border: b, width, frag: None, trial: None, trial_y: 0.0 });
        }
        laid
    }
    // A percentage counts only against the height specified on the direct parent: the row for a
    // cell, the group for a row, the table for a group.
    pub(crate) fn row_offsets(&self, st: &Structure, table: &BoxStyle, table_block: Option<f32>) -> Vec<(f32, f32)> {
        let boxes = self.boxes;
        let (tw, dir) = (specified_px(table.width), table.direction);
        st.rows.iter().map(|&(rid, gid)| {
            let group = gid.and_then(|id| style_of(boxes, id));
            let (gx, gy) = group.map_or((0.0, 0.0), |s| relative_offset(s, tw, table_block, dir));
            let group_block = group.and_then(|s| specified_px(s.height));
            let row = rid.and_then(|id| style_of(boxes, id));
            let (rx, ry) = row.map_or((0.0, 0.0), |s| relative_offset(s, tw, group_block, dir));
            (gx + rx, gy + ry)
        }).collect()
    }
    fn apply_group_heights(&self, st: &Structure, heights: &mut [f32], definite: &mut [bool], sy: f32, block: Option<f32>) {
        let boxes = self.boxes;
        let mut i = 0;
        while i < st.rows.len() {
            let gid = st.rows[i].1;
            let mut end = i + 1;
            while end < st.rows.len() && st.rows[end].1 == gid { end += 1; }
            if let Some(gid) = gid {
                let h = style_of(boxes, gid).and_then(|s| s.height.resolve(block)).filter(|v| v.is_finite());
                if let Some(h) = h {
                    let visible = visible_tracks(&st.collapsed_rows[i..end], end - i);
                    let spanned = heights[i..end].iter().sum::<f32>() + sy * visible.saturating_sub(1) as f32;
                    if h > spanned + 1e-4 { distribute_row_extra(&mut heights[i..end], &definite[i..end], h - spanned); }
                    for slot in &mut definite[i..end] { *slot = true; }
                }
            }
            i = end;
        }
    }
}
#[derive(Clone, Copy)]
pub(crate) enum FixedColumn {
    Length(f32),
    Percent { pct: f32, extra: f32 },
}
#[rustfmt::skip]
pub(crate) fn specified_px(value: LengthPctAuto) -> Option<f32> {
    match value { LengthPctAuto::Px(px) => Some(px), _ => None }
}
#[rustfmt::skip]
pub(crate) fn width_is_definite(value: LengthPctAuto) -> bool {
    matches!(value, LengthPctAuto::Px(_) | LengthPctAuto::Percent(_) | LengthPctAuto::Calc { .. })
}
#[rustfmt::skip]
pub(super) fn measure_cell_content(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
    let boxes = ctx.boxes;
    let Some(node) = boxes.get(box_id) else { return IntrinsicSizes::default() };
    if node.is_inline_dom_direct() {
        let style = boxes.style_by_id(node.style_id);
        if style.width.is_auto() && style.min_width().is_auto() && style.max_width().is_auto() {
            return crate::fc::inline::measure_inline(ctx, box_id, space);
        }
        return measure_inline_unclamped(ctx, box_id, style, space);
    }
    let basis = space.pct_inline.unwrap_or(space.available.inline).max(0.0);
    let inline_only = ctx.has_only_inline_children(box_id);
    let non_percent_inline_bounds = {
        let style = boxes.style_by_id(node.style_id);
        let percent = |v: LengthPctAuto| matches!(v, LengthPctAuto::Percent(_) | LengthPctAuto::Calc { .. });
        !percent(style.width) && !percent(style.min_width()) && !percent(style.max_width())
    };
    if inline_only && non_percent_inline_bounds {
        let style = boxes.style_by_id(node.style_id);
        let width = if style.writing_mode.is_vertical() { style.height } else { style.width };
        // A column is never narrower than its content, so a set width does not replace that size.
        let mut content_space = space.clone();
        content_space.ignore_preferred_inline |= matches!(width, LengthPctAuto::Px(_));
        return crate::fc::inline::measure_inline(ctx, box_id, &content_space);
    }
    let (mut min, mut max, mut run_max, mut float_run) = (0.0f32, 0.0f32, 0.0f32, 0.0f32);
    for child in boxes.children(box_id) {
        let Some(cn) = boxes.get(child) else { continue };
        let cs = boxes.style_by_id(cn.style_id);
        if matches!(cs.position, PositionKind::Absolute | PositionKind::Fixed) { continue; }
        let (cmin, cmax) = cell_child_contribution(ctx, child, cs, space, basis);
        min = min.max(cmin);
        let inline_child = inline_only || crate::box_tree::is_inline_level_box(cn.kind, cs.display);
        if cn.kind == BoxKind::AnonymousBlock {
            // Lines follow the floats before them.
            max = max.max(float_run + cmax);
            float_run = 0.0;
        } else if inline_child {
            run_max += cmax;
            max = max.max(run_max);
        } else if matches!(cs.float, FloatSide::Left | FloatSide::Right) {
            float_run += cmax;
            max = max.max(float_run);
        } else {
            run_max = 0.0;
            max = max.max(cmax);
        }
    }
    IntrinsicSizes { min_content: min, max_content: max.max(min) }
}
/// Min-content and max-content margin-box size of a cell's child along the cell's inline axis. A
/// child on the other axis adds its block size.
#[inline(never)]
fn cell_child_contribution(
    ctx: &mut Ctx<'_>,
    child: BoxId,
    style: &BoxStyle,
    space: &ConstraintSpace,
    basis: f32,
) -> (f32, f32) {
    let margin = margin_edges(style.margin, basis);
    if style.writing_mode.is_vertical() != space.writing_mode.is_vertical() {
        ctx.reads_room = true;
        let child_space =
            crate::fc::block::reproject_space(space, style.writing_mode, style.direction);
        let block = crate::fc::block::measure_orthogonal_block(ctx, child, style, &child_space);
        let margins = if space.writing_mode.is_vertical() {
            margin[0] + margin[2]
        } else {
            margin[1] + margin[3]
        };
        return (block + margins, block + margins);
    }
    let m = ctx.measure_intrinsic(child, space);
    let p = padding_edges(style, basis);
    let b = edges(style.border);
    let extra = p[1] + p[3] + b[1] + b[3] + margin[1] + margin[3];
    let min = m.min_content.max(0.0);
    (min + extra, m.max_content.max(min) + extra)
}
#[rustfmt::skip]
fn measure_inline_unclamped(ctx: &mut Ctx<'_>, box_id: BoxId, style: &BoxStyle, space: &ConstraintSpace) -> IntrinsicSizes {
    let Some(node_id) = ctx.boxes.get(box_id).and_then(|n| n.node_id) else { return IntrinsicSizes::default() };
    let mut temp = BoxTree::new();
    let auto_style = BoxStyle {
                width: LengthPctAuto::Auto,
                ..style.clone()
            }.with_rare_field(|rare| {
                rare.min_width = LengthPctAuto::Auto;
                rare.max_width = LengthPctAuto::Auto;
            });
    let sid = temp.push_style(auto_style);
    let mut box_node = crate::box_tree::BoxNode::new(BoxKind::TableCell, Some(node_id), sid);
    box_node.flags = crate::box_tree::BOX_FLAG_INLINE_DOM_DIRECT;
    let id = temp.alloc_box(box_node);
    let mut cache = LayoutCache::new();
    let (sizes, read) = {
        let mut temp_ctx = LayoutCtx::new(ctx.doc, &temp, &mut *ctx.text, ctx.fragments, &mut cache);
        let sizes = crate::fc::inline::measure_inline(&mut temp_ctx, id, space);
        (sizes, temp_ctx.reads_room)
    };
    ctx.reads_room |= read;
    sizes
}
#[rustfmt::skip]
fn collect_fixed_cols(boxes: &BoxTree, st: &Structure, slots: &mut [Option<FixedColumn>], vertical: bool) {
    for (col_index, slot) in slots.iter_mut().enumerate() {
        if st.collapsed_cols.get(col_index).copied().unwrap_or(false) {
            *slot = Some(FixedColumn::Length(0.0));
            continue;
        }
        let spec = specs_of(st, col_index).iter().find_map(|(_, id)| {
            let style = style_of(boxes, *id)?;
            match if vertical { style.height } else { style.width } {
                LengthPctAuto::Px(v) => Some(FixedColumn::Length(v.max(0.0))),
                LengthPctAuto::Percent(pct) => Some(FixedColumn::Percent { pct: pct.max(0.0), extra: 0.0 }),
                LengthPctAuto::Calc { px, pct } => Some(FixedColumn::Percent { pct: pct.max(0.0), extra: px.max(0.0) }),
                _ => None,
            }
        });
        if spec.is_some() { *slot = spec; }
    }
}
#[rustfmt::skip]
pub(crate) fn fixed_cell_target(style: &BoxStyle, basis: f32, inset: f32) -> Option<f32> {
    let raw = match style.width {
        LengthPctAuto::Px(v) => Some(v),
        LengthPctAuto::Percent(p) => Some(p * basis),
        LengthPctAuto::Calc { px, pct } => Some(px + pct * basis),
        _ => None,
    }?;
    Some(box_border_size(style, raw.max(0.0), inset).max(inset))
}
#[rustfmt::skip]
pub(crate) fn apply_fixed_single_cell(style: &BoxStyle, slot: &mut Option<FixedColumn>, target: f32, inset: f32) {
    match style.width {
        LengthPctAuto::Px(_) => match slot.take() {
            Some(FixedColumn::Length(old)) => *slot = Some(FixedColumn::Length(old.max(target))),
            Some(other) => *slot = Some(other),
            None => *slot = Some(FixedColumn::Length(target)),
        },
        LengthPctAuto::Percent(pct) | LengthPctAuto::Calc { pct, .. } => {
            let extra = match style.box_sizing { BoxSizing::ContentBox => inset, BoxSizing::BorderBox => 0.0 };
            let pct = pct.max(0.0);
            let replace = match slot { None => true, Some(FixedColumn::Percent { pct: old, .. }) => pct > *old, _ => false };
            if replace { *slot = Some(FixedColumn::Percent { pct, extra }); }
        }
        _ => {}
    }
}
#[rustfmt::skip]
pub(crate) fn distribute_fixed_span(slots: &mut [Option<FixedColumn>], available: f32, span: usize) {
    let fixed_sum: f32 = slots.iter().filter_map(|s| match s { Some(FixedColumn::Length(v)) => Some(*v), _ => None }).sum();
    let auto = slots.iter().filter(|s| s.is_none()).count();
    if auto > 0 {
        let share = (available - fixed_sum).max(0.0) / auto as f32;
        for slot in slots { if slot.is_none() { *slot = Some(FixedColumn::Length(share)); } }
        return;
    }
    let share = available / span.max(1) as f32;
    for slot in slots {
        if let Some(FixedColumn::Length(old)) = slot { *old = old.max(share); }
    }
}
#[rustfmt::skip]
fn collect_fixed_cells(boxes: &BoxTree, st: &Structure, col: Option<&Collapsed>, slots: &mut [Option<FixedColumn>], content_width: f32, basis: f32, sx: f32) {
    for cell in &st.cells {
        if cell.row != 0 { continue; }
        if !cell_visible(st, cell) { continue; }
        let Some(style) = style_of(boxes, cell.box_id) else { continue };
        let p = padding_edges(style, basis);
        let b = cell_border(style, col, cell);
        let inset = p[1] + p[3] + b[1] + b[3];
        let end = (cell.col + cell.col_span).min(st.cols);
        if cell.col >= end { continue; }
        let Some(target) = fixed_cell_target(style, content_width, inset) else { continue };
        if cell.col_span == 1 {
            // CSS 2.1 §17.5.2.1: a column element width wins over a first-row cell width.
            if slots[cell.col].is_none() {
                apply_fixed_single_cell(style, &mut slots[cell.col], target, inset);
            }
            continue;
        }
        let span = end - cell.col;
        let available = (target - sx * (span.saturating_sub(1) as f32)).max(0.0);
        distribute_fixed_span(&mut slots[cell.col..end], available, span);
    }
}
#[rustfmt::skip]
pub(crate) fn resolve_fixed_columns(slots: &[Option<FixedColumn>], grid_avail: f32) -> Vec<f32> {
    let count = slots.len();
    let pct_basis = grid_avail.max(0.0);
    let length_sum: f32 = slots.iter().filter_map(|s| match s { Some(FixedColumn::Length(v)) => Some(*v), _ => None }).sum();
    let room = (grid_avail - length_sum).max(0.0);
    let own = |pct: f32, extra: f32| (pct * pct_basis + extra).max(0.0);
    let asked: f32 = slots.iter().filter_map(|s| match s { Some(FixedColumn::Percent { pct, extra }) => Some(own(*pct, *extra)), _ => None }).sum();
    let scale = if asked > room && asked > 0.0 { room / asked } else { 1.0 };
    let mut widths = vec![0.0f32; count];
    let mut used = length_sum;
    let mut auto_count = 0usize;
    for (i, slot) in slots.iter().enumerate() {
        match slot {
            Some(FixedColumn::Length(v)) => widths[i] = *v,
            Some(FixedColumn::Percent { pct, extra }) => { let w = own(*pct, *extra) * scale; widths[i] = w; used += w; }
            None => auto_count += 1,
        }
    }
    let leftover = (grid_avail - used).max(0.0);
    if auto_count > 0 {
        let share = leftover / auto_count as f32;
        for (i, slot) in slots.iter().enumerate() { if slot.is_none() { widths[i] = share; } }
        return widths;
    }
    let has_percent = slots.iter().any(|s| matches!(s, Some(FixedColumn::Percent { .. })));
    if leftover > 1e-4 && !has_percent {
        let total: f32 = widths.iter().sum();
        if total > 0.0 { for w in &mut widths { *w += leftover * (*w / total); } }
        else { let share = leftover / count.max(1) as f32; for w in &mut widths { *w += share; } }
    }
    widths
}
/// Measure the table's content-box min-content and max-content inline sizes.
pub fn measure_table(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace) -> IntrinsicSizes {
    let widen = percentages_widen(ctx.boxes, box_id);
    measure_table_columns(ctx, box_id, space, widen)
}
/// The content width that a flex or grid item with an automatic width takes if it has the room.
/// Percentages of columns count in it, but not in what the item asks of its container.
pub(super) fn widest_item(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace) -> f32 {
    measure_table_columns(ctx, box_id, space, true).max_content
}
#[rustfmt::skip]
fn measure_table_columns(ctx: &mut Ctx<'_>, box_id: BoxId, space: &ConstraintSpace, widen: bool) -> IntrinsicSizes {
    ctx.reads_room = true;
    let boxes = ctx.boxes;
    let doc = ctx.doc;
    let table_id = effective_table(boxes, box_id);
    let Some(table) = boxes.get(table_id) else { return IntrinsicSizes::default() };
    let table_style = boxes.style_by_id(table.style_id);
    let collapse = table_style.border_collapse() == BorderCollapse::Collapse;
    let table_mode = table_style.writing_mode;
    let table_dir = table_style.direction;
    let owned_style;
    let table_style = if table_mode.is_vertical() {
        owned_style = vertical_table_style(table_style, table_mode, table_dir);
        &owned_style
    } else {
        table_style
    };
    let ignore_preferred_inline = space.ignore_preferred_inline;
    let mut owned_space = table_layout_space(space, table_mode, table_dir);
    owned_space.ignore_preferred_inline = false;
    let space = &owned_space;
    let definite = width_is_definite(table_style.width) && !(table_style.width.has_percentage() && space.pct_inline.is_none());
    let fixed_layout = table_style.table_layout() == TableLayoutMode::Fixed && definite;
    let st = collect_structure(boxes, doc, table_id, fixed_layout);
    let collapsed = collapse.then(|| Collapsed::build(boxes, doc, table_id, &st));
    let mut run = Run { ctx, boxes, space, table_mode, table_dir, percent_basis: 0.0, exclusions: ExclusionSpace::new() };
    let basis = run.basis();
    let (border, padding, _, _) = table_edges(table_style, collapsed.as_ref(), basis);
    let bp = border[1] + border[3] + padding[1] + padding[3];
    let to_content = |v: f32| content_box_size(v, bp, table_style.box_sizing);
    let explicit = if ignore_preferred_inline || table_style.width.has_percentage() { None } else { table_style.width.resolve(Some(basis)).filter(|v| v.is_finite()) };
    let sx = if collapse { 0.0 } else { table_style.border_spacing().0 };
    let spacing = track_spacing(sx, visible_tracks(&st.collapsed_cols, st.cols));
    let (mut min, mut max) = if fixed_layout {
        let content = explicit.map(to_content).unwrap_or(basis);
        let grid_avail = (content - spacing).max(0.0);
        let widths = run.fixed(&st, collapsed.as_ref(), grid_avail, content, basis, sx);
        let sum = widths.iter().sum::<f32>() + spacing;
        (sum, sum)
    } else {
        let cols = run.columns(&st, collapsed.as_ref(), sx, table_id, fixed_layout);
        let widest = if widen { cols.max_sum() } else { cols.content_sum() };
        (cols.min_sum() + spacing, widest + spacing)
    };
    let mut caption_min = 0.0f32;
    let mut caption_max = 0.0f32;
    for caption in st.top_caps.iter().chain(&st.bottom_caps) {
        let m = run.ctx.measure_intrinsic(*caption, space);
        let Some(style) = style_of(boxes, *caption) else { continue };
        let extra = caption_extra(style, basis, table_mode.is_vertical());
        caption_min = caption_min.max(m.min_content.max(0.0) + extra);
        caption_max = caption_max.max(m.max_content.max(0.0) + extra);
    }
    let caption_cap = if st.cells.is_empty() { caption_max } else { caption_min };
    let floor = if fixed_layout { caption_min } else { min.max(caption_min) };
    min = min.max(caption_min);
    max = max.max(caption_cap);
    if let Some(raw) = explicit {
        let content = to_content(raw);
        min = min.max(content);
        max = max.max(min);
    }
    let min_w = if table_style.min_width().has_percentage() { 0.0 } else { table_style.min_width().resolve(Some(basis)).filter(|v| v.is_finite()).map(to_content).unwrap_or(0.0).max(0.0) };
    let max_w = if table_style.max_width().has_percentage() { f32::INFINITY } else { table_style.max_width().resolve(Some(basis)).filter(|v| v.is_finite()).map(to_content).unwrap_or(f32::INFINITY).max(min_w) };
    // No limit makes a table narrower than its columns.
    let max_w = max_w.max(floor);
    min = min.max(min_w).min(max_w).max(min_w);
    max = max.max(min).min(max_w).max(min);
    // The caller adds the borders of the style, which collapsed ones differ from.
    let excess = if collapse { bp - style_edges(table_style, basis)[0] } else { 0.0 };
    let (min, max) = ((min + excess).max(0.0), (max + excess).max(0.0));
    IntrinsicSizes { min_content: min, max_content: max.max(min) }
}
/// The inline and block sums of the borders and padding that a parent sees on a table.
fn style_edges(style: &BoxStyle, basis: f32) -> [f32; 2] {
    let (border, padding) = (edges(style.border), padding_edges(style, basis));
    [(1, 3), (0, 2)].map(|(start, end)| border[start] + border[end] + padding[start] + padding[end])
}

/// Whether `stretch` gives a positioned table the room between its insets. `normal` does not.
fn stretches_between_insets(style: &BoxStyle) -> bool {
    matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
        && (style.align_self() == AlignValue::Stretch
            || style.justify_self() == AlignValue::Stretch)
}
#[rustfmt::skip]
pub(crate) fn table_is_flex_or_grid_item(boxes: &BoxTree, box_id: BoxId) -> bool {
    let mut current = box_id;
    for _ in 0..8 {
        let Some(parent) = boxes.get(current).and_then(|node| node.parent) else { return false };
        let Some(parent_node) = boxes.get(parent) else { return false };
        match parent_node.kind {
            BoxKind::Flex | BoxKind::Grid => return true,
            BoxKind::AnonymousTableWrapper => current = parent,
            _ => return false,
        }
    }
    false
}

/// Whether the percentages of columns count in the content width of a table. A cell or an item
/// around it would take the width for its own, which can be without a bound.
fn percentages_widen(boxes: &BoxTree, table: BoxId) -> bool {
    let position_of = |id| boxes.style(id).map_or(PositionKind::Static, |s| s.position);
    let mut position = position_of(table);
    let mut current = boxes.get(table).and_then(|node| node.parent);
    while let Some(id) = current {
        let Some(node) = boxes.get(id) else {
            return true;
        };
        let own = position_of(id);
        let holds = match position {
            PositionKind::Absolute => own != PositionKind::Static,
            PositionKind::Fixed => false,
            _ => true,
        };
        if holds {
            if matches!(
                node.kind,
                BoxKind::TableCell | BoxKind::Flex | BoxKind::Grid
            ) {
                return false;
            }
            position = own;
        }
        current = node.parent;
    }
    true
}

#[rustfmt::skip]
pub(crate) fn effective_table(boxes: &BoxTree, box_id: BoxId) -> BoxId {
    if !boxes.get(box_id).is_some_and(|n| n.kind == BoxKind::AnonymousTableWrapper) { return box_id; }
    boxes.children(box_id).find(|child| boxes.get(*child).is_some_and(|n| n.kind == BoxKind::Table)).unwrap_or(box_id)
}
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
    let clips = !matches!(style.overflow_x, OverflowMode::Visible)
        || !matches!(style.overflow_y, OverflowMode::Visible)
        || style.clips_paint_contain();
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
                let scroll = run.ctx.scroll_container_fragment(cell_id);
                let cb_rect = table_padding_rect(border, border_box_width, grid_border_h);
                if let Some(cs) = style_of(boxes, cell_id).filter(|s| s.position == PositionKind::Sticky) {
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
/// How many columns a `<col>` or a `<colgroup>` without any stands for.
fn column_span(boxes: &BoxTree, doc: Option<&Document>, id: BoxId) -> usize {
    let node = boxes.get(id).and_then(|node| node.node_id);
    let span = doc.zip(node).map_or(1, |(doc, node)| {
        parse_table_span(doc, node, "span", MAX_SPAN as i64)
    });
    usize::from(span).max(1)
}
/// Take out the columns in which no cell starts, unless a `<col>` gives them a width. They have no
/// width and no border spacing.
fn merge_unused_columns(boxes: &BoxTree, st: &mut Structure) {
    let mut is_used = vec![false; st.cols];
    let has_width = |id| style_of(boxes, id).is_some_and(|style| !style.width.is_auto());
    let sized = st.col_specs.iter().filter(|(_, id)| has_width(*id));
    let columns = st.cells.iter().map(|cell| cell.col);
    for column in columns.chain(sized.map(|spec| spec.0)) {
        if let Some(slot) = is_used.get_mut(column) {
            *slot = true;
        }
    }
    if is_used.iter().all(|&used| used) {
        return;
    }
    let mut place = Vec::with_capacity(st.cols + 1);
    let mut count = 0;
    for &used in &is_used {
        place.push(count);
        count += usize::from(used);
    }
    place.push(count);
    let last = st.cols;
    for cell in &mut st.cells {
        let end = place[(cell.col + cell.col_span).min(last)];
        cell.col = place[cell.col];
        cell.col_span = end - cell.col;
    }
    st.col_specs.retain(|spec| is_used[spec.0]);
    for spec in &mut st.col_specs {
        spec.0 = place[spec.0];
    }
    let mut used = is_used.iter();
    st.col_ids.retain(|_| used.next() == Some(&true));
    for group in &mut st.col_groups {
        (group.0, group.1) = (place[group.0], place[group.1]);
    }
    st.cols = count;
}

#[rustfmt::skip]
pub(crate) fn collect_structure(boxes: &BoxTree, doc: Option<&Document>, table: BoxId, is_fixed: bool) -> Structure {
    let mut st = Structure::default();
    let mut ordered = Vec::new();
    let (mut has_head, mut has_foot) = (false, false);
    let mut col_cursor = 0usize;
    for child in boxes.children(table) {
        let Some(node) = boxes.get(child) else { continue };
        match node.kind {
            BoxKind::TableCaption => if boxes.style_by_id(node.style_id).caption_side() == CaptionSide::Bottom { st.bottom_caps.push(child) } else { st.top_caps.push(child) },
            BoxKind::TableColumn => {
                for _ in 0..column_span(boxes, doc, child) {
                    ensure_col_id(&mut st.col_ids, col_cursor, Some(child));
                    st.col_specs.push((col_cursor, child));
                    col_cursor += 1;
                }
            }
            BoxKind::TableColumnGroup => {
                let group_start = col_cursor;
                let mut had_col = false;
                for col_child in boxes.children(child) {
                    if boxes.get(col_child).map(|n| n.kind) != Some(BoxKind::TableColumn) { continue; }
                    had_col = true;
                    for _ in 0..column_span(boxes, doc, col_child) {
                        ensure_col_id(&mut st.col_ids, col_cursor, Some(col_child));
                        st.col_specs.push((col_cursor, col_child));
                        st.col_specs.push((col_cursor, child));
                        col_cursor += 1;
                    }
                }
                if had_col {
                    st.col_groups.push((group_start, col_cursor, child));
                } else {
                    for _ in 0..column_span(boxes, doc, child) {
                        st.col_specs.push((col_cursor, child));
                        col_cursor += 1;
                    }
                    st.col_groups.push((group_start, col_cursor, child));
                }
            }
            // Only the first header and footer move. Later ones stay where they are.
            BoxKind::TableHeaderGroup if !has_head => {
                has_head = true;
                ordered.push((0u8, child));
            }
            BoxKind::TableFooterGroup if !has_foot => {
                has_foot = true;
                ordered.push((2u8, child));
            }
            BoxKind::TableHeaderGroup | BoxKind::TableFooterGroup | BoxKind::TableRowGroup | BoxKind::TableRow => ordered.push((1u8, child)),
            _ => {}
        }
    }
    sort_keyed(&mut ordered, &mut |&(k, _)| (k as usize, 0));
    let mut placements: Vec<(usize, BoxId, usize)> = Vec::new();
    let mut idx = 0;
    while idx < ordered.len() {
        let (_, child) = ordered[idx];
        let Some(node) = boxes.get(child) else { idx += 1; continue };
        if node.kind == BoxKind::TableRow {
            let mut end_idx = idx + 1;
            while end_idx < ordered.len() && boxes.get(ordered[end_idx].1).map(|n| n.kind) == Some(BoxKind::TableRow) {
                end_idx += 1;
            }
            let pstart = placements.len();
            let mut last_anon: Option<usize> = None;
            for &(_, raw) in &ordered[idx..end_idx] {
                push_row_placement(boxes, &mut st, &mut placements, raw, None, &mut last_anon);
            }
            let end = st.rows.len();
            for p in &mut placements[pstart..] { p.2 = end; }
            idx = end_idx;
            continue;
        }
        let pstart = placements.len();
        let mut last_anon: Option<usize> = None;
        let mut had_row = false;
        for raw in boxes.children(child) {
            if boxes.get(raw).map(|n| n.kind) != Some(BoxKind::TableRow) { continue; }
            had_row = true;
            push_row_placement(boxes, &mut st, &mut placements, raw, Some(child), &mut last_anon);
        }
        if !had_row { st.empty_groups.push((st.rows.len(), child)); }
        let end = st.rows.len();
        for p in &mut placements[pstart..] { p.2 = end; }
        idx += 1;
    }
    let mut occ = OccGrid::default();
    for (row, rid, limit) in placements { add_row_cells(boxes, &mut st, &mut occ, row, rid, limit); }
    st.cols = st.cols.max(col_cursor);
    if !is_fixed { merge_unused_columns(boxes, &mut st); }
    let mut collapsed_cols = vec![false; st.cols];
    for c in 0..st.cols {
        if box_visibility_collapse(boxes, doc, st.col_ids.get(c).copied().flatten()) {
            collapsed_cols[c] = true;
        }
    }
    for &(start, end, gid) in &st.col_groups {
        if !box_visibility_collapse(boxes, doc, Some(gid)) { continue; }
        for c in start.min(st.cols)..end.min(st.cols) { collapsed_cols[c] = true; }
    }
    st.collapsed_cols = collapsed_cols;
    let collapsed_rows: Vec<bool> = st.rows.iter().map(|&(rid, gid)| {
        box_visibility_collapse(boxes, doc, rid) || box_visibility_collapse(boxes, doc, gid)
    }).collect();
    st.collapsed_rows = collapsed_rows;
    st
}
#[rustfmt::skip]
fn is_anonymous_table_row(boxes: &BoxTree, row: BoxId) -> bool {
    boxes.get(row).is_some_and(|n| n.node_id.is_none() && boxes.style_by_id(n.style_id).display == DisplayMode::TableRow)
}
#[rustfmt::skip]
fn push_row_placement(boxes: &BoxTree, st: &mut Structure, placements: &mut Vec<(usize, BoxId, usize)>, raw: BoxId, group: Option<BoxId>, last_anon: &mut Option<usize>) {
    let rc = unwrap_table_row(boxes, raw);
    let anon = is_anonymous_table_row(boxes, rc);
    if anon && last_anon.is_some() {
        placements.push((last_anon.unwrap(), rc, 0));
        return;
    }
    st.rows.push((Some(rc), group));
    let r = st.rows.len() - 1;
    *last_anon = if anon { Some(r) } else { None };
    placements.push((r, rc, 0));
}
#[rustfmt::skip]
fn unwrap_table_row(boxes: &BoxTree, row: BoxId) -> BoxId {
    let Some(node) = boxes.get(row) else { return row };
    if node.kind != BoxKind::TableRow || !is_anonymous_table_row(boxes, row) { return row; }
    let mut cells = boxes.children(row).filter(|c| boxes.get(*c).is_some_and(|n| n.kind == BoxKind::TableCell));
    let Some(cell) = cells.next() else { return row };
    if cells.next().is_some() { return row; }
    let Some(cell_node) = boxes.get(cell) else { return row };
    if cell_node.node_id.is_some() { return row; }
    let mut inner = boxes.children(cell).filter(|c| boxes.get(*c).is_some_and(|n| n.kind == BoxKind::TableRow));
    let Some(inner_row) = inner.next() else { return row };
    if inner.next().is_some() { return row; }
    inner_row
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
    let meta = boxes.meta_of(id, node);
    let cs = usize::from(meta.col_span);
    let rs = usize::from(meta.row_span.max(1)).min(row_limit.saturating_sub(row).max(1));
    let mut col = 0;
    while (col..col + cs).any(|c| occ.is_occupied(row, c)) { col += 1; }
    let col_end = col + cs;
    if !occ.ensure_rows(row + rs, col_end) { return; }
    for r in row..row + rs { occ.mark(r, col, col_end); }
    st.cols = st.cols.max(col_end);
    st.cells.push(Cell { box_id: id, row, col, row_span: rs, col_span: col_end - col });
}
#[rustfmt::skip]
pub(crate) fn table_edges(style: &BoxStyle, col: Option<&Collapsed>, basis: f32) -> (E4, E4, f32, f32) {
    let (padding, sx, sy) = match style.border_collapse() {
        BorderCollapse::Collapse => ([0.0; 4], 0.0, 0.0),
        BorderCollapse::Separate => (padding_edges(style, basis), style.border_spacing().0, style.border_spacing().1),
    };
    let border = col.map_or_else(|| edges(style.border), |g| g.outer());
    let border = if style.border_collapse() == BorderCollapse::Collapse { border.map(|w| w * 0.5) } else { border };
    (border, padding, sx, sy)
}
#[rustfmt::skip]
pub(crate) fn visible_tracks(collapsed: &[bool], count: usize) -> usize {
    (0..count).filter(|&i| !collapsed.get(i).copied().unwrap_or(false)).count()
}
#[rustfmt::skip]
pub(crate) fn track_spacing(gap: f32, visible: usize) -> f32 {
    gap * if visible == 0 { 2.0 } else { visible as f32 + 1.0 }
}
/// Where each track starts, and where the last one ends. A collapsed track has no size and no gap,
/// but every section keeps the gap to the one before it.
#[rustfmt::skip]
pub(crate) fn axis_positions(sizes: &[f32], collapsed: &[bool], origin: f32, gap: f32, starts_section: impl Fn(usize) -> bool) -> (Vec<f32>, f32) {
    let (mut out, mut cursor) = (Vec::with_capacity(sizes.len()), origin);
    let mut has_shown = false;
    for (i, &size) in sizes.iter().enumerate() {
        if i > 0 && starts_section(i) {
            cursor += gap;
            has_shown = false;
        }
        let is_collapsed = collapsed.get(i).copied().unwrap_or(false);
        if has_shown && !is_collapsed { cursor += gap; }
        out.push(cursor);
        if is_collapsed { continue; }
        cursor += size;
        has_shown = true;
    }
    (out, cursor)
}
#[rustfmt::skip]
fn row_positions(st: &Structure, rows: &[f32], origin: f32, gap: f32) -> (Vec<f32>, f32) {
    axis_positions(rows, &st.collapsed_rows, origin, gap, |row| st.rows[row].1 != st.rows[row - 1].1)
}
#[rustfmt::skip]
#[inline]
pub(crate) fn spanned_size(sizes: &[f32], collapsed: &[bool], start: usize, span: usize, gap: f32) -> f32 {
    let end = (start + span).min(sizes.len());
    if start >= end { return 0.0; }
    let mut total = 0.0;
    let mut visible = 0usize;
    for i in start..end {
        if collapsed.get(i).copied().unwrap_or(false) { continue; }
        total += sizes[i];
        visible += 1;
    }
    // A cell that starts in a collapsed track also covers the gap behind it.
    let starts_hidden = collapsed.get(start).copied().unwrap_or(false);
    let gaps = if starts_hidden { visible } else { visible.saturating_sub(1) };
    total + gap * gaps as f32
}
#[rustfmt::skip]
pub(crate) fn distribute_row_extra(rows: &mut [f32], definite: &[bool], extra: f32) {
    if rows.is_empty() || extra <= 1e-4 { return; }
    let any_auto = rows.iter().enumerate().any(|(i, _)| !definite.get(i).copied().unwrap_or(false));
    let eligible = |i: usize| !any_auto || !definite.get(i).copied().unwrap_or(false);
    let sum: f32 = rows.iter().enumerate().filter(|(i, _)| eligible(*i)).map(|(_, h)| *h).sum();
    if sum > 0.0 {
        for (i, h) in rows.iter_mut().enumerate() {
            if eligible(i) { *h += extra * (*h / sum); }
        }
    } else {
        let count = rows.iter().enumerate().filter(|(i, _)| eligible(*i)).count();
        if count == 0 { return; }
        let share = extra / count as f32;
        for (i, h) in rows.iter_mut().enumerate() {
            if eligible(i) { *h += share; }
        }
    }
}
/// What the boxes of rows and sections are worked out from: the inline extent of the columns, the
/// block extent of each row, and each row's relative offset with its section's.
struct PartTracks<'a> {
    inline: (f32, f32),
    block: &'a [(f32, f32)],
    offsets: &'a [(f32, f32)],
    basis: (Option<f32>, Option<f32>),
    relative_dir: Direction,
    table: PhysicalSize,
    mode: WritingMode,
    dir: Direction,
}
struct PartFrags {
    row_frags: Vec<Option<FragmentId>>,
    row_origins: Vec<(f32, f32)>,
    row_rects: Vec<PhysicalRect>,
    group_for_row: Vec<Option<FragmentId>>,
    group_rects: Vec<PhysicalRect>,
}
#[rustfmt::skip]
/// Boxes of a table's rows and sections. They come from the tracks: a row spans every column and
/// has its full height whichever cells it holds.
fn part_rects(boxes: &BoxTree, st: &Structure, tracks: &PartTracks<'_>) -> (Vec<PhysicalRect>, Vec<PhysicalRect>) {
    let n = st.rows.len();
    let (inline, block) = (tracks.inline, tracks.block);
    let to_physical = |y: f32, bottom: f32, (dx, dy): (f32, f32)| {
        LogicalRect {
            origin: crate::geometry::LogicalPoint { inline: inline.0 + dx, block: y + dy },
            size: LogicalSize { inline: (inline.1 - inline.0).max(0.0), block: (bottom - y).max(0.0) },
        }
        .to_physical(tracks.table, tracks.mode, tracks.dir)
    };
    let (mut rows, mut groups) = (Vec::with_capacity(n), Vec::with_capacity(n));
    let mut start = 0;
    while start < n {
        let gid = st.rows[start].1;
        let end = (start + 1..n).find(|&r| st.rows[r].1 != gid).unwrap_or(n);
        let top = block[start].0;
        let bottom = (start..end).rev()
            .find(|&r| !st.collapsed_rows.get(r).copied().unwrap_or(false))
            .map_or(top, |r| block[r].1);
        let offset = gid
            .and_then(|id| style_of(boxes, id))
            .map_or((0.0, 0.0), |s| relative_offset(s, tracks.basis.0, tracks.basis.1, tracks.relative_dir));
        let group = if gid.is_some() { to_physical(top, bottom, offset) } else { rect(0.0, 0.0, 0.0, 0.0) };
        for r in start..end {
            rows.push(to_physical(block[r].0, block[r].1, tracks.offsets[r]));
            groups.push(group);
        }
        start = end;
    }
    (rows, groups)
}
#[rustfmt::skip]
fn allocate_column_fragments(
    ctx: &mut Ctx<'_>,
    boxes: &BoxTree,
    st: &Structure,
    grid_frag: FragmentId,
    grid_last: &mut Option<FragmentId>,
    widths: &[f32],
    col_x: &[f32],
    rows: &[f32],
    grid_top: f32,
    grid_origin: (f32, f32),
    sy: f32,
    phys_table_size: PhysicalSize,
    table_mode: WritingMode,
    table_dir: Direction,
) {
    if widths.is_empty() || rows.is_empty() { return; }
    if st.col_groups.is_empty() && st.col_ids.iter().all(Option::is_none) { return; }
    let height = row_positions(st, rows, 0.0, sy).1;
    // A column without a width has no height, and a group without one is at the top of the table.
    let mut is_in_empty_group = vec![false; widths.len()];
    let local_rect = |x: f32, width: f32, in_empty_group: bool| {
        let logical = LogicalRect {
            origin: crate::geometry::LogicalPoint { inline: x, block: if in_empty_group { 0.0 } else { grid_top + sy } },
            size: LogicalSize { inline: width, block: if width > 0.0 { height } else { 0.0 } },
        };
        let physical = logical.to_physical(phys_table_size, table_mode, table_dir);
        rect(physical.x - grid_origin.0, physical.y - grid_origin.1, physical.width, physical.height)
    };
    for &(start, end, gid) in &st.col_groups {
        let end = end.min(widths.len());
        if end <= start { continue; }
        let (Some(&x), Some(&last), Some(&last_w)) = (col_x.get(start), col_x.get(end - 1), widths.get(end - 1)) else { continue; };
        let width = (last + last_w - x).max(0.0);
        if width <= 0.0 { is_in_empty_group[start..end].fill(true); }
        alloc_column_fragment(ctx, boxes, grid_frag, grid_last, gid, local_rect(x, width, width <= 0.0));
    }
    let mut next = 0;
    for ids in st.col_ids[..st.col_ids.len().min(widths.len())].chunk_by(|a, b| a == b) {
        let (first, last) = (next, next + ids.len() - 1);
        next = last + 1;
        let (Some(id), Some(&x), Some(&last_x)) = (ids[0], col_x.get(first), col_x.get(last)) else { continue; };
        alloc_column_fragment(ctx, boxes, grid_frag, grid_last, id, local_rect(x, (last_x + widths[last] - x).max(0.0), is_in_empty_group[first]));
    }
}
#[rustfmt::skip]
fn alloc_column_fragment(ctx: &mut Ctx<'_>, boxes: &BoxTree, grid_frag: FragmentId, grid_last: &mut Option<FragmentId>, id: BoxId, local: PhysicalRect) {
    let (Some(node), Some(style)) = (boxes.get(id), style_of(boxes, id)) else { return; };
    let frag = ctx.fragments.alloc_fragment(
        FragmentInit::new(id, node.node_id, local)
            .z_index(style.z_index())
            .stacking_context(style.creates_stacking_context(false))
            .positioned(style.position != PositionKind::Static),
    );
    // CSS Transforms: table columns and column groups are not transformable.
    ctx.fragments.set_visibility_hidden(frag, style.visibility_hidden());
    ctx.fragments.set_pointer_events_none(frag, style.pointer_events_none());
    *grid_last = ctx.fragments.append_child_after(grid_frag, *grid_last, frag);
}
fn resolve_deferred_style_transform(ctx: &Ctx<'_>, frag: FragmentId, style: &BoxStyle) {
    if let Some(fragment) = ctx.fragments.get(frag) {
        style.resolve_deferred_transform(fragment.border_rect.width, fragment.border_rect.height);
    }
}
#[rustfmt::skip]
fn allocate_empty_group_fragments(
    ctx: &mut Ctx<'_>, boxes: &BoxTree, st: &Structure, grid_frag: FragmentId, grid_last: &mut Option<FragmentId>,
    x: f32, inline_end: f32, grid_origin: (f32, f32), grid_top: f32, block: &[(f32, f32)],
    phys_table_size: PhysicalSize, table_mode: WritingMode, table_dir: Direction,
) {
    for &(row_index, gid) in &st.empty_groups {
        let (Some(node), Some(style)) = (boxes.get(gid), style_of(boxes, gid)) else { continue; };
        let block_y = if row_index == 0 {
            grid_top
        } else {
            block.get(row_index - 1).map_or(grid_top, |row| row.1)
        };
        let logical = LogicalRect {
            origin: crate::geometry::LogicalPoint { inline: x, block: block_y },
            size: LogicalSize { inline: (inline_end - x).max(0.0), block: 0.0 },
        };
        let physical = logical.to_physical(phys_table_size, table_mode, table_dir);
        let local = rect(physical.x - grid_origin.0, physical.y - grid_origin.1, physical.width, physical.height);
        let frag = ctx.fragments.alloc_fragment(
            FragmentInit::new(gid, node.node_id, local)
                .z_index(style.z_index())
                .stacking_context(style.creates_stacking_context(false))
                .positioned(style.position != PositionKind::Static),
        );
        resolve_deferred_style_transform(ctx, frag, style);
        ctx.fragments.set_transform(frag, style.transform(), style.transform_origin_pct());
        ctx.fragments.set_perspective_transform(frag, style.transform_perspective(), style.transform_origin_pct());
        ctx.fragments.set_visibility_hidden(frag, style.visibility_hidden());
        ctx.fragments.set_pointer_events_none(frag, style.pointer_events_none());
        *grid_last = ctx.fragments.append_child_after(grid_frag, *grid_last, frag);
    }
}
#[rustfmt::skip]
fn allocate_part_fragments(ctx: &mut Ctx<'_>, boxes: &BoxTree, st: &Structure, grid_frag: FragmentId, grid_last: &mut Option<FragmentId>, row_rects: Vec<PhysicalRect>, group_rects: Vec<PhysicalRect>, grid_origin: (f32, f32)) -> PartFrags {
    let n = st.rows.len();
    let mut out = PartFrags { row_frags: vec![None; n], row_origins: vec![grid_origin; n], row_rects, group_for_row: vec![None; n], group_rects };
    let mut i = 0;
    while i < n {
        let gid = st.rows[i].1;
        let mut end = i + 1;
        while end < n && st.rows[end].1 == gid { end += 1; }
        let group_rect = out.group_rects[i];
        let group_origin = (group_rect.x, group_rect.y);
        let group_frag = gid.and_then(|id| {
            let node = boxes.get(id)?;
            let style = style_of(boxes, id)?;
            let local = rect(group_rect.x - grid_origin.0, group_rect.y - grid_origin.1, group_rect.width, group_rect.height);
            let frag = ctx.fragments.alloc_fragment(FragmentInit::new(id, node.node_id, local).z_index(style.z_index()).stacking_context(style.creates_stacking_context(false)).positioned(style.position != PositionKind::Static));
            resolve_deferred_style_transform(ctx, frag, style);
            ctx.fragments.set_transform(frag, style.transform(), style.transform_origin_pct());
            ctx.fragments.set_perspective_transform(frag, style.transform_perspective(), style.transform_origin_pct());
            ctx.fragments.set_visibility_hidden(frag, style.visibility_hidden());
            ctx.fragments.set_pointer_events_none(frag, style.pointer_events_none());
            Some(frag)
        });
        if let Some(frag) = group_frag {
            *grid_last = ctx.fragments.append_child_after(grid_frag, *grid_last, frag);
        }
        let mut group_last: Option<FragmentId> = None;
        for r in i..end {
            let row_rect = out.row_rects[r];
            out.group_for_row[r] = group_frag;
            out.row_origins[r] = (row_rect.x, row_rect.y);
            let Some(rid) = st.rows[r].0 else { continue };
            let Some(node) = boxes.get(rid) else { continue };
            let row_style = style_of(boxes, rid);
            let (z, sc, positioned, vis, pe) = row_style.map_or((None, false, false, false, false), |s| (s.z_index(), s.creates_stacking_context(false), s.position != PositionKind::Static, s.visibility_hidden(), s.pointer_events_none()));
            let (parent, parent_origin) = match group_frag { Some(g) => (g, group_origin), None => (grid_frag, grid_origin) };
            let local = rect(row_rect.x - parent_origin.0, row_rect.y - parent_origin.1, row_rect.width, row_rect.height);
            let frag = ctx.fragments.alloc_fragment(FragmentInit::new(rid, node.node_id, local).z_index(z).stacking_context(sc).positioned(positioned));
            let (transform, perspective, origin_pct) = row_style.map_or((None, None, [0.5, 0.5]), |s| {
                resolve_deferred_style_transform(ctx, frag, s);
                (s.transform(), s.transform_perspective(), s.transform_origin_pct())
            });
            ctx.fragments.set_transform(frag, transform, origin_pct);
            ctx.fragments.set_perspective_transform(frag, perspective, origin_pct);
            ctx.fragments.set_visibility_hidden(frag, vis);
            ctx.fragments.set_pointer_events_none(frag, pe);
            let tail = if group_frag.is_some() { &mut group_last } else { &mut *grid_last };
            *tail = ctx.fragments.append_child_after(parent, *tail, frag);
            out.row_frags[r] = Some(frag);
        }
        i = end;
    }
    out
}
#[rustfmt::skip]
fn claim_oof(run: &mut Run<'_, '_, '_>, claimed: &mut Vec<PlacedOof>, mark: usize, cb_frag: FragmentId, area: PhysicalRect, space: &ConstraintSpace) {
    if mark >= run.ctx.oof_candidates.len() { return; }
    let viewport = run.ctx.doc.map_or(PhysicalSize { width: space.available.inline, height: space.available.block }, |d| PhysicalSize { width: d.viewport().width, height: d.viewport().height });
    let owned: Vec<_> = run.ctx.oof_candidates.drain(mark..).collect();
    claimed.extend(place_oof_candidates(run.ctx, cb_frag, area, viewport, owned));
}
#[rustfmt::skip]
fn claim_cell_oof(run: &mut Run<'_, '_, '_>, cell_id: BoxId, mark: usize, cb_frag: FragmentId, area: PhysicalRect, space: &ConstraintSpace) {
    let is_fixed_cb = style_of(run.ctx.boxes, cell_id).is_some_and(|s| s.is_fixed_cb());
    let owned = run.ctx.take_oof_candidates(mark, is_fixed_cb);
    if owned.is_empty() { return; }
    let viewport = run.ctx.doc.map_or(PhysicalSize { width: space.available.inline, height: space.available.block }, |d| PhysicalSize { width: d.viewport().width, height: d.viewport().height });
    let placed = place_oof_candidates(run.ctx, cb_frag, area, viewport, owned);
    attach_in_tree_order(run.ctx, cb_frag, &placed);
}
#[rustfmt::skip]
fn record_sticky(ctx: &mut Ctx<'_>, frag: FragmentId, style: &BoxStyle, cb_frag: FragmentId, cb_rect: PhysicalRect, scroll: Option<FragmentId>) {
    crate::fc::replaced_oof::record_sticky_constraint_in(ctx, frag, style, cb_rect, Some(cb_frag), scroll);
}
#[rustfmt::skip]
fn table_padding_rect(border: E4, width: f32, height: f32) -> PhysicalRect {
    rect(border[3], border[0], (width - border[1] - border[3]).max(0.0), (height - border[0] - border[2]).max(0.0))
}
#[rustfmt::skip]
fn place_captions(ctx: &mut Ctx<'_>, parent: FragmentId, caps: &[CapPlan], last: &mut Option<FragmentId>, block_offset: f32, table: PhysicalSize, mode: WritingMode, dir: Direction) {
    let (inline_start, ..) = logical_slot_indices(mode, dir);
    for cap in caps {
        let Some(frag) = cap.frag else { continue };
        let mut placed = LogicalRect {
            origin: crate::geometry::LogicalPoint { inline: cap.margin[inline_start], block: cap.y + block_offset },
            size: LogicalSize { inline: cap.width, block: cap.height },
        }
        .to_physical(table, mode, dir);
        placed.x += cap.offset.0;
        placed.y += cap.offset.1;
        crate::fc::flex::helpers::place_fragment(ctx, frag, placed, pe(cap.padding), pe(cap.border), pe(cap.margin));
        *last = ctx.fragments.append_child_after(parent, *last, frag);
    }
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
#[inline]
fn style_of(boxes: &BoxTree, id: BoxId) -> Option<&BoxStyle> { boxes.style(id) }
/// The `<col>` and the `<colgroup>` of a column, in that order.
fn specs_of(st: &Structure, index: usize) -> &[(usize, BoxId)] {
    let start = st.col_specs.partition_point(|&(col, _)| col < index);
    let own = &st.col_specs[start..];
    &own[..own.partition_point(|&(col, _)| col == index)]
}
/// The first length or percentage that a column's `<col>` or `<colgroup>` sets.
pub(crate) fn column_width(
    boxes: &BoxTree,
    st: &Structure,
    index: usize,
    vertical: bool,
) -> LengthPctAuto {
    let own = specs_of(st, index).iter();
    own.filter_map(|(_, id)| style_of(boxes, *id))
        .map(|style| if vertical { style.height } else { style.width })
        .find(|width| matches!(width, LengthPctAuto::Px(_) | LengthPctAuto::Percent(_)))
        .unwrap_or(LengthPctAuto::Auto)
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

fn cell_needs_inline_grouping(boxes: &BoxTree, cell_id: BoxId) -> bool {
    let (mut has_block, mut has_inline) = (false, false);
    for child in boxes.children(cell_id) {
        let Some(cnode) = boxes.get(child) else {
            continue;
        };
        let cstyle = boxes.style_by_id(cnode.style_id);
        if matches!(
            cstyle.position,
            PositionKind::Absolute | PositionKind::Fixed
        ) {
            continue;
        }
        if crate::box_tree::is_inline_level_box(cnode.kind, cstyle.display) {
            has_inline = true;
        } else {
            has_block = true;
        }
    }
    has_block && has_inline
}

/// Depth limit for copying a cell subtree; deeper boxes are not copied.
const MAX_COPY_DEPTH: usize = 512;

fn copy_cell_subtree(
    src: &BoxTree,
    id: BoxId,
    dst: &mut BoxTree,
    table_mode: WritingMode,
    orig_mode: WritingMode,
    map: &mut Vec<(BoxId, BoxId)>,
    normalize: bool,
    depth: usize,
) -> Option<BoxId> {
    if crate::fc::stack_is_low() || depth >= MAX_COPY_DEPTH {
        return None;
    }
    let Some(node) = src.get(id) else {
        return None;
    };
    let mut style = src.style_by_id(node.style_id).clone();
    if style.writing_mode == orig_mode {
        style.writing_mode = table_mode;
    }
    let style_id = dst.push_style(style);
    let meta = *src.meta_of(id, node);
    let mut extra = dst.push_meta(meta);
    let mut new_node = BoxNode::new(node.kind, node.node_id, style_id);
    new_node.flags = node.flags;
    if let Some(slice) = src.text_slice(id, node) {
        extra = dst.push_text_slice(slice);
    }
    let new_id = dst.alloc_box_with_extra(new_node, extra);
    map.push((id, new_id));
    let children: Vec<BoxId> = src.children(id).collect();
    if !normalize {
        let mut added = Vec::new();
        for child in children {
            let new_child = copy_cell_subtree(
                src,
                child,
                dst,
                table_mode,
                orig_mode,
                map,
                false,
                depth + 1,
            );
            if let Some(new_child) = new_child {
                added.push(new_child);
            }
        }
        dst.append_children(new_id, added);
        return Some(new_id);
    }
    let mut copied: Vec<(BoxId, BoxId)> = Vec::with_capacity(children.len());
    for child in children {
        let new_child = copy_cell_subtree(
            src,
            child,
            dst,
            table_mode,
            orig_mode,
            map,
            false,
            depth + 1,
        );
        if let Some(new_child) = new_child {
            copied.push((child, new_child));
        }
    }
    let is_inline = |child: BoxId| {
        let Some(cnode) = src.get(child) else {
            return false;
        };
        let cstyle = src.style_by_id(cnode.style_id);
        if matches!(
            cstyle.position,
            PositionKind::Absolute | PositionKind::Fixed
        ) {
            return false;
        }
        crate::box_tree::is_inline_level_box(cnode.kind, cstyle.display)
    };
    let has_block = copied.iter().any(|(child, _)| {
        src.get(*child).is_some_and(|cnode| {
            let cstyle = src.style_by_id(cnode.style_id);
            !matches!(
                cstyle.position,
                PositionKind::Absolute | PositionKind::Fixed
            ) && !is_inline(*child)
        })
    });
    let has_inline = copied.iter().any(|(child, _)| is_inline(*child));
    if !(has_block && has_inline) {
        dst.append_children(new_id, copied.into_iter().map(|(_, child)| child));
        return Some(new_id);
    }
    let mut added = Vec::with_capacity(copied.len());
    let mut index = 0usize;
    while index < copied.len() {
        let (src_child, new_child) = copied[index];
        if !is_inline(src_child) {
            added.push(new_child);
            index += 1;
            continue;
        }
        let block_style =
            BoxStyle::inherited_for_anonymous(dst.style_by_id(style_id), DisplayMode::Block);
        let block_style_id = dst.push_style(block_style);
        let block_node = BoxNode::new(BoxKind::AnonymousBlock, None, block_style_id);
        let wrapper = dst.alloc_box(block_node);
        let start = index;
        while index < copied.len() && is_inline(copied[index].0) {
            index += 1;
        }
        dst.append_children(
            wrapper,
            copied[start..index].iter().map(|&(_, child)| child),
        );
        added.push(wrapper);
    }
    dst.append_children(new_id, added);
    Some(new_id)
}

#[rustfmt::skip]
pub(crate) fn baseline_aligned(va: VerticalAlign) -> bool {
    matches!(va, VerticalAlign::Baseline | VerticalAlign::Length(_) | VerticalAlign::Percent(_))
}

/// How high the content of a laid out cell is. `natural` is what the cell took before it got its
/// place in the row, which counts all floats and also a height of its own.
fn cell_content_height(
    ctx: &Ctx<'_>,
    boxes: &BoxTree,
    frag: FragmentId,
    natural: f32,
    mode: WritingMode,
) -> f32 {
    let in_flow = in_flow_content_height(ctx, boxes, frag, mode);
    let cell = ctx.fragments.get(frag);
    let is_auto = cell
        .and_then(|cell| style_of(boxes, cell.box_id))
        .is_some_and(|style| {
            if mode.is_vertical() {
                style.width.is_auto()
            } else {
                style.height.is_auto()
            }
        });
    if is_auto {
        in_flow.max(natural)
    } else {
        in_flow
    }
}

#[allow(clippy::too_many_arguments)]
fn apply_cell_vertical_align(
    ctx: &mut Ctx<'_>,
    boxes: &BoxTree,
    frag: FragmentId,
    va: VerticalAlign,
    content_h: f32,
    used: f32,
    row_baseline: f32,
    cell_baseline: f32,
    mode: WritingMode,
) {
    let delta = match va {
        VerticalAlign::Baseline | VerticalAlign::Length(_) | VerticalAlign::Percent(_) => {
            row_baseline - cell_baseline
        }
        // Content that is higher than the cell stays at its top.
        VerticalAlign::Middle => (content_h - used).max(0.0) / 2.0,
        VerticalAlign::Bottom => (content_h - used).max(0.0),
        _ => 0.0,
    };
    if delta.abs() > 1e-4 {
        shift_cell_content(ctx, boxes, frag, delta, mode);
    }
}
/// Whether an inline box in the cell is the containing block of `id`. It moves with its line.
fn is_held_by_inline(boxes: &BoxTree, cell: BoxId, id: BoxId) -> bool {
    let parent_of = |id| boxes.get(id).and_then(|node| node.parent);
    std::iter::successors(parent_of(id), |id| parent_of(*id))
        .take_while(|id| *id != cell)
        .any(|id| style_of(boxes, id).is_some_and(|s| s.position != PositionKind::Static))
}
/// Move the content of a cell. The box of the cell stays, and so does a positioned box in it that
/// an inset places against that box.
fn shift_cell_content(
    ctx: &mut Ctx<'_>,
    boxes: &BoxTree,
    frag: FragmentId,
    delta: f32,
    mode: WritingMode,
) {
    let is_vertical = mode.is_vertical();
    let cell = ctx.fragments.get(frag).map(|fragment| fragment.box_id);
    let is_pinned = |child: &FragmentId| {
        let Some(id) = ctx.fragments.get(*child).map(|fragment| fragment.box_id) else {
            return false;
        };
        style_of(boxes, id).is_some_and(|style| {
            let [top, right, bottom, left] = style.inset();
            let (start, end) = if is_vertical {
                (left, right)
            } else {
                (top, bottom)
            };
            let held = style.position == PositionKind::Absolute
                && cell.is_some_and(|cell| is_held_by_inline(boxes, cell, id));
            matches!(style.position, PositionKind::Absolute | PositionKind::Fixed)
                && !(start.is_auto() && end.is_auto())
                && !held
        })
    };
    let pinned: Vec<_> = ctx
        .fragments
        .children(frag)
        .filter(is_pinned)
        .filter_map(|child| Some((child, ctx.fragments.get(child)?.border_rect)))
        .collect();
    ctx.fragments.shift_lines_and_items(frag, delta, mode);
    for (child, place) in pinned {
        if let Some(fragment) = ctx.fragments.get_mut(child) {
            fragment.border_rect = place;
        }
    }
}
fn in_flow_content_height(
    ctx: &Ctx<'_>,
    boxes: &BoxTree,
    frag: FragmentId,
    mode: WritingMode,
) -> f32 {
    let Some(fragment) = ctx.fragments.get(frag) else {
        return 0.0;
    };
    if mode.is_vertical() {
        let content = fragment.content_rect(ctx.fragments);
        // Only the side where the content starts counts. The other one is where it may move to.
        let start = content.x
            + if mode.starts_right() {
                content.width
            } else {
                0.0
            };
        let (mut lo, mut hi) = (start, start);
        for line in ctx.fragments.lines_for(fragment) {
            lo = lo.min(line.rect.x);
            hi = hi.max(line.rect.x + line.rect.width);
        }
        for child in ctx.fragments.children(frag) {
            let Some(child_frag) = ctx.fragments.get(child) else {
                continue;
            };
            let out_of_flow = boxes.get(child_frag.box_id).is_some_and(|node| {
                matches!(
                    boxes.style_by_id(node.style_id).position,
                    PositionKind::Absolute | PositionKind::Fixed
                )
            });
            if out_of_flow {
                continue;
            }
            let margin = child_frag.margin(ctx.fragments);
            lo = lo.min(child_frag.border_rect.x - margin.left);
            hi = hi.max(child_frag.border_rect.x + child_frag.border_rect.width + margin.right);
        }
        return if mode.starts_right() {
            start - lo
        } else {
            hi - start
        };
    }
    let top = fragment.content_rect(ctx.fragments).y;
    let evicted = ctx.fragments.evicted_layout(frag);
    let mut bottom = evicted.map_or(top, |layout| top.max(layout.lines_end));
    // A sticky cell keeps its text in a child that is as high as the cell, so that child does not
    // tell how high the lines are.
    let text = ctx.fragments.text_fragment(frag);
    let holder = text.and_then(|text| ctx.fragments.get(text));
    for line in holder.map_or(&[][..], |text| ctx.fragments.lines_for(text)) {
        bottom = bottom.max(line.rect.y + line.rect.height);
    }
    for child in ctx
        .fragments
        .children(frag)
        .filter(|&child| text != Some(child))
    {
        let Some(child_frag) = ctx.fragments.get(child) else {
            continue;
        };
        let out_of_flow = boxes.get(child_frag.box_id).is_some_and(|node| {
            matches!(
                boxes.style_by_id(node.style_id).position,
                PositionKind::Absolute | PositionKind::Fixed
            )
        });
        if out_of_flow {
            continue;
        }
        let margin = child_frag.margin(ctx.fragments);
        bottom =
            bottom.max(child_frag.border_rect.y + child_frag.border_rect.height + margin.bottom);
    }
    (bottom - top).max(0.0)
}

#[rustfmt::skip]
fn cell_baseline(
    fragments: &crate::fragment::FragmentTree,
    frag: FragmentId,
    natural_height: f32,
    padding: E4,
    border: E4,
    mode: WritingMode,
    dir: Direction,
) -> f32 {
    let p = pe(padding).to_logical(mode, dir);
    let b = pe(border).to_logical(mode, dir);
    fragments.get(frag).and_then(|f| f.first_baseline())
        .unwrap_or_else(|| (natural_height - b.block_end - p.block_end).max(b.block_start + p.block_start))
}
#[rustfmt::skip]
pub(crate) fn cell_block_edges(padding: E4, border: E4, mode: WritingMode, dir: Direction) -> f32 {
    let p = pe(padding).to_logical(mode, dir);
    let b = pe(border).to_logical(mode, dir);
    p.block_start + p.block_end + b.block_start + b.block_end
}
#[rustfmt::skip]
pub(crate) fn caption_extra(style: &BoxStyle, basis: f32, vertical: bool) -> f32 {
    let (p, b, m) = (padding_edges(style, basis), edges(style.border), margin_edges(style.margin, basis));
    inline_edges(p, b, vertical) + if vertical { m[0] + m[2] } else { m[1] + m[3] }
}
/// The padding and border on both sides of a box in the inline axis of its table.
fn inline_edges(padding: E4, border: E4, vertical: bool) -> f32 {
    let (start, end) = if vertical { (0, 2) } else { (3, 1) };
    padding[start] + padding[end] + border[start] + border[end]
}
#[rustfmt::skip]
fn size(width: f32, height: f32) -> PhysicalSize { PhysicalSize { width, height } }
#[rustfmt::skip]
fn pe([top, right, bottom, left]: E4) -> PhysicalEdges { PhysicalEdges { top, right, bottom, left } }
#[rustfmt::skip]
pub(crate) fn edges(values: E4) -> E4 { values.map(|v| v.max(0.0)) }
#[rustfmt::skip]
pub(crate) fn padding_edges(style: &BoxStyle, basis: f32) -> E4 {
    let Some(rare) = style.rare.as_deref() else { return [0.0; 4]; };
    rare.padding.map(|v| v.resolve(basis).max(0.0))
}
#[rustfmt::skip]
pub(crate) fn margin_edges(margin: [LengthPctAuto; 4], basis: f32) -> E4 { margin.map(|v| v.resolve(Some(basis)).unwrap_or(0.0)) }
#[rustfmt::skip]
pub(crate) fn cell_border(style: &BoxStyle, collapsed: Option<&Collapsed>, cell: &Cell) -> E4 {
    collapsed.map_or_else(|| edges(style.border), |grid| grid.cell_edges(cell))
}
#[cfg(test)]
#[rustfmt::skip]
mod tests {
    use super::*; use crate::box_tree::BoxNode;
    #[test]
    fn occ_grid_refuses_overflowing_allocation() {
        let mut occ = OccGrid::default();
        assert!(!occ.ensure_rows(usize::MAX, 2));
        assert!(occ.cells.is_empty());
        assert!(occ.ensure_rows(1_000, 1_000));
        assert_eq!(occ.cells.len(), 1_000_000);
    }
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
        let id = tree.alloc_box_with_extra(BoxNode::new(BoxKind::TableCell, None, sid), mid);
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
        let style = BoxStyle {
                width: LengthPctAuto::Px(95.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.border_spacing = (5.0, 7.0);
            });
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
        let style = BoxStyle {
                width: LengthPctAuto::Px(300.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.table_layout = TableLayoutMode::Fixed;
            });
        let table = add(&mut tree, None, BoxKind::Table, style);
        let r = row(&mut tree, table, BoxStyle::default());
        let pct = BoxStyle { width: LengthPctAuto::Percent(0.5), height: LengthPctAuto::Px(10.0), ..BoxStyle::default() };
        let pad = [LengthPct::Px(0.0), LengthPct::Px(20.0), LengthPct::Px(0.0), LengthPct::Px(20.0)];
        let floor = BoxStyle {
                width: LengthPctAuto::Px(10.0),
                height: LengthPctAuto::Px(10.0),
                box_sizing: BoxSizing::BorderBox,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.padding = pad;
            });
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
        rect_is(abs_rect(&frags, root, b), (0.0, 10.0, 150.0, 80.0));
        rect_is(abs_rect(&frags, root, c), (150.0, 10.0, 450.0, 40.0));
        rect_is(abs_rect(&frags, root, d), (150.0, 50.0, 450.0, 40.0));
    }
    #[test]
    fn collapsed_drops_padding_and_resolves_widest_borders() {
        let mut tree = BoxTree::new();
        let pad = [LengthPct::Px(12.0); 4];
        let style = BoxStyle {
                width: LengthPctAuto::Px(100.0),
                border: [2.0, 4.0, 2.0, 5.0],
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.border_collapse = BorderCollapse::Collapse;
                rare.padding = pad;
            });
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
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
                width: LengthPctAuto::Px(300.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.table_layout = TableLayoutMode::Fixed;
            }));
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
        let c = cell(&mut tree, r, BoxStyle {
                position: PositionKind::Relative,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.inset = [LengthPctAuto::Px(5.0), LengthPctAuto::Auto, LengthPctAuto::Auto, LengthPctAuto::Px(7.0)];
            }), 1, 1);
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
    fn captions_sit_outside_the_tables_definite_height() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(200.0), height: LengthPctAuto::Px(200.0), ..BoxStyle::default()
        });
        let top = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle { height: LengthPctAuto::Px(15.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, px(200.0, 20.0), 1, 1);
        let bottom = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle {
                height: LengthPctAuto::Px(25.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.caption_side = CaptionSide::Bottom;
            }));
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
                border: [5.0; 4],
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.padding = [LengthPct::Px(10.0); 4];
            }));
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
                width: LengthPctAuto::Px(300.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.table_layout = TableLayoutMode::Fixed;
            }));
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
                width: LengthPctAuto::Px(200.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.max_width = LengthPctAuto::Px(100.0);
            }));
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(50.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).width, 100.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
                width: LengthPctAuto::Px(50.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.min_width = LengthPctAuto::Px(150.0);
            }));
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(50.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).width, 150.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.min_height = LengthPctAuto::Px(100.0);
            }));
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, px(100.0, 20.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).height, 100.0);
        close(abs_rect(&frags, root, c).height, 100.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.max_height = LengthPctAuto::Px(50.0);
            }));
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(100.0, 80.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, table).height, 80.0);
    }

    #[test]
    fn measure_table_clamps_min_max_width() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.max_width = LengthPctAuto::Px(30.0);
            }));
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(50.0, 10.0), 1, 1);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let s = space();
        let mut ctx = LayoutCtx::new(None, &tree, &mut text, &mut fragments, &mut cache);
        let sizes = measure_table(&mut ctx, table, &s);
        close(sizes.min_content, 0.0);
        close(sizes.max_content, 30.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.min_width = LengthPctAuto::Px(80.0);
            }));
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
        let empty = cell(&mut tree, r, px(100.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(find(&frags, root, table).border_rect.width, 50.0);
        add(&mut tree, Some(empty), BoxKind::Block, px(100.0, 10.0));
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
                width: LengthPctAuto::Px(100.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.border_spacing = (0.0, 5.0);
            }));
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
        let mut rare_style = crate::style_extract::RareBoxStyle::default();
        rare_style.transform = Some([1.0, 0.0, 0.0, 1.0, 4.0, 0.0]);
        let rare = std::sync::Arc::new(rare_style);
        let group = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle {
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.opacity = 0.5;
            }));
        let row_style = BoxStyle {
                rare: Some(rare),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.opacity = 0.5;
            });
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
    fn table_row_and_group_percent_transforms_resolve_against_own_rect() {
        let calcs = crate::style_extract::CalcStore::default();
        let _guard = calcs.enter();
        let mut doc = wave_dom::Document::from_html("<div style=\"transform: translate(50%, 50%)\"></div>");
        doc.resolve_styles();
        let node = doc.query_selector(doc.root(), "div").expect("selector").expect("div");
        let style = doc.with_computed_style(node, crate::style_extract::extract_box_style).expect("style");
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(200.0), ..BoxStyle::default() });
        let group = add(&mut tree, Some(table), BoxKind::TableRowGroup, style.clone());
        let col = add(&mut tree, Some(table), BoxKind::TableColumn, style.clone());
        let r0 = row(&mut tree, group, style.clone());
        cell(&mut tree, r0, px(200.0, 30.0), 1, 1);
        let r1 = row(&mut tree, group, style.clone());
        cell(&mut tree, r1, px(200.0, 70.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        let group_id = find_id(&frags, root, group);
        let group_rect = frags.get(group_id).expect("group").border_rect;
        let group_transform = frags.transform(group_id).expect("group transform");
        close(group_transform[4], group_rect.width / 2.0);
        close(group_transform[5], group_rect.height / 2.0);
        for (rid, height) in [(r0, 30.0), (r1, 70.0)] {
            let id = find_id(&frags, root, rid);
            let width = frags.get(id).expect("row").border_rect.width;
            let transform = frags.transform(id).expect("row transform");
            close(transform[4], width / 2.0);
            close(transform[5], height / 2.0);
        }
        assert_eq!(frags.transform(find_id(&frags, root, col)), None);
    }

    #[test]
    fn table_columns_ignore_fixed_transforms() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle { width: LengthPctAuto::Px(100.0), ..BoxStyle::default() });
        let moved = BoxStyle::default().with_rare_field(|rare| {
            rare.transform = Some([1.0, 0.0, 0.0, 1.0, 4.0, 0.0]);
        });
        let col = add(&mut tree, Some(table), BoxKind::TableColumn, moved.clone());
        let r = row(&mut tree, table, moved);
        cell(&mut tree, r, px(100.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        assert_eq!(frags.transform(find_id(&frags, root, col)), None);
        assert_eq!(frags.transform(find_id(&frags, root, r)), Some([1.0, 0.0, 0.0, 1.0, 4.0, 0.0]));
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
                width: LengthPctAuto::Px(100.0),
                border: [5.0; 4],
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.padding = [LengthPct::Px(10.0); 4];
            }));
        let top = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle { height: LengthPctAuto::Px(15.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(50.0, 20.0), 1, 1);
        let bottom = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle {
                height: LengthPctAuto::Px(25.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.caption_side = CaptionSide::Bottom;
            }));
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
        let a = cell(&mut tree, r, BoxStyle {
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.padding = pad;
            }), 1, 1);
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
        let bottom_style = BoxStyle {
                height: LengthPctAuto::Px(25.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.caption_side = CaptionSide::Bottom;
            });
        let bottom = add(&mut tree, Some(table), BoxKind::TableCaption, bottom_style);
        let body = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle::default());
        let row_style = BoxStyle {
                position: PositionKind::Relative,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.inset = [LengthPctAuto::Px(5.0), LengthPctAuto::Auto, LengthPctAuto::Auto, LengthPctAuto::Px(7.0)];
            });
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
        close(rect.width, 200.0);
        close(rect.height, 20.0);
    }

    #[test]
    fn table_without_captions_is_the_grid_box_directly() {
        let mut tree = BoxTree::new();
        let style = BoxStyle {
                width: LengthPctAuto::Px(100.0),
                overflow_x: OverflowMode::Hidden,
                overflow_y: OverflowMode::Hidden,
                border: [5.0; 4],
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.padding = [LengthPct::Px(10.0); 4];
            });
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
                width: LengthPctAuto::Px(100.0),
                overflow_x: OverflowMode::Hidden,
                overflow_y: OverflowMode::Hidden,
                border: [5.0; 4],
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.padding = [LengthPct::Px(10.0); 4];
            });
        let table = add_node(&mut tree, None, BoxKind::Table, style, Some(node(11)));
        let top = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle { height: LengthPctAuto::Px(15.0), ..BoxStyle::default() });
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, px(40.0, 20.0), 1, 1);
        let bottom = add(&mut tree, Some(table), BoxKind::TableCaption, BoxStyle {
                height: LengthPctAuto::Px(25.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.caption_side = CaptionSide::Bottom;
            }));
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
        let style = BoxStyle { width: LengthPctAuto::Px(100.0), ..BoxStyle::default() }
            .with_rare_field(|rare| rare.clips_paint_contain = true);
        let table = add(&mut tree, None, BoxKind::Table, style);
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, px(40.0, 10.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        assert!(frags.get(root).expect("table").clips_overflow());

        let mut tree = BoxTree::new();
        let style = BoxStyle { width: LengthPctAuto::Px(100.0), ..BoxStyle::default() }
            .with_rare_field(|rare| rare.clips_paint_contain = true);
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
        let group = add(&mut tree, Some(table), BoxKind::TableRowGroup, {
            let mut __style = BoxStyle {
                position: PositionKind::Relative,
                ..BoxStyle::default()
            };
            __style.set_visibility_hidden(true);
            __style.set_pointer_events_none(true);
            __style
        });
        let r = row(&mut tree, group, {
            let mut __style = BoxStyle {
                position: PositionKind::Relative,
                ..BoxStyle::default()
            };
            __style.set_visibility_hidden(true);
            __style.set_pointer_events_none(true);
            __style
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

    #[test]
    fn empty_sibling_cell_does_not_shift_baseline_text_cell() {
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
                width: LengthPctAuto::Px(300.0),
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.table_layout = TableLayoutMode::Fixed;
            }));
        let r = row(&mut tree, table, BoxStyle::default());
        cell(&mut tree, r, BoxStyle::default(), 1, 1);
        let mid = cell(&mut tree, r, BoxStyle { width: LengthPctAuto::Px(80.0), ..BoxStyle::default() }, 1, 1);
        cell(&mut tree, r, BoxStyle::default(), 1, 1);
        text(&mut tree, mid, "A01", BoxStyle { font_size: 20.0, line_height: Some(24.0), ..BoxStyle::default() });
        let (frags, root) = layout(&tree, table);
        let mid_frag = find(&frags, root, mid);
        let line = frags.lines_for(mid_frag).first().expect("line");
        close(line.rect.y, 0.0);
        close(mid_frag.border_rect.height, 24.0);
    }

    #[test]
    fn empty_inline_table_synthesizes_bottom_margin_baseline() {
        let mut tree = BoxTree::new();
        let style = BoxStyle {
            display: DisplayMode::InlineTable,
            width: LengthPctAuto::Px(50.0),
            height: LengthPctAuto::Px(50.0),
            border: [25.0, 25.0, 25.0, 25.0],
            box_sizing: BoxSizing::ContentBox,
            ..BoxStyle::default()
        };
        let table = add(&mut tree, None, BoxKind::Table, style);
        let (frags, root) = layout(&tree, table);
        let frag = find(&frags, root, table);
        close(frag.border_rect.width, 100.0);
        close(frag.border_rect.height, 100.0);
        close(frag.first_baseline().expect("baseline"), 100.0);
    }

    fn find_box_by_node(boxes: &BoxTree, node: wave_dom::NodeId) -> BoxId {
        let root = boxes.root().expect("box root");
        let mut stack = vec![root];
        while let Some(id) = stack.pop() {
            if boxes.get(id).is_some_and(|n| n.node_id == Some(node)) { return id; }
            stack.extend(boxes.children(id));
        }
        panic!("missing box for node");
    }

    fn layout_document_table(
        html: &str,
        selector: &str,
    ) -> (wave_dom::Document, BoxTree, FragmentTree, FragmentId) {
        let mut doc = wave_dom::Document::from_html(html);
        doc.resolve_styles();
        let boxes = crate::box_builder::build_box_tree(&doc);
        let node = doc.query_selector(doc.root(), selector).expect("selector").expect("table");
        let table = find_box_by_node(&boxes, node);
        let mut text = TextContext::new();
        let mut fragments = FragmentTree::new();
        let mut cache = LayoutCache::new();
        let space = space();
        let root = {
            let mut ctx = LayoutCtx::new(Some(&doc), &boxes, &mut text, &mut fragments, &mut cache);
            layout_table(&mut ctx, table, &space)
        };
        (doc, boxes, fragments, root)
    }

    #[test]
    fn table_parts_resolve_percent_insets_against_their_parent() {
        let pct_style = |pct: f32| BoxStyle {
                position: PositionKind::Relative,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.inset = [LengthPctAuto::Percent(pct), LengthPctAuto::Auto, LengthPctAuto::Auto, LengthPctAuto::Auto];
            });
        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle::default());
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, BoxStyle {
            width: LengthPctAuto::Px(100.0), height: LengthPctAuto::Px(100.0), ..pct_style(1.0)
        }, 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, c).y, 0.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(100.0), height: LengthPctAuto::Px(100.0), ..BoxStyle::default()
        });
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, BoxStyle {
            width: LengthPctAuto::Px(100.0), height: LengthPctAuto::Px(100.0), ..pct_style(0.5)
        }, 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, c).y, 0.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(100.0), height: LengthPctAuto::Px(100.0), ..BoxStyle::default()
        });
        let r = row(&mut tree, table, pct_style(0.5));
        let c = cell(&mut tree, r, px(100.0, 100.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, r).y, 0.0);
        close(abs_rect(&frags, root, c).y, 0.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(100.0), height: LengthPctAuto::Px(100.0), ..BoxStyle::default()
        });
        let group = add(&mut tree, Some(table), BoxKind::TableRowGroup, pct_style(0.5));
        let r = row(&mut tree, group, BoxStyle::default());
        let c = cell(&mut tree, r, px(100.0, 100.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, group).y, 50.0);
        close(abs_rect(&frags, root, r).y, 50.0);
        close(abs_rect(&frags, root, c).y, 50.0);

        let mut tree = BoxTree::new();
        let table = add(&mut tree, None, BoxKind::Table, BoxStyle {
            width: LengthPctAuto::Px(100.0), height: LengthPctAuto::Px(100.0), ..BoxStyle::default()
        });
        let r = row(&mut tree, table, BoxStyle::default());
        let c = cell(&mut tree, r, BoxStyle {
                width: LengthPctAuto::Px(100.0),
                height: LengthPctAuto::Px(100.0),
                position: PositionKind::Relative,
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.inset = [LengthPctAuto::Px(50.0), LengthPctAuto::Auto, LengthPctAuto::Auto, LengthPctAuto::Auto];
            }), 1, 1);
        let (frags, root) = layout(&tree, table);
        close(abs_rect(&frags, root, c).y, 50.0);
    }

    #[test]
    fn collapsed_row_cells_keep_column_width() {
        let html = "<!DOCTYPE html><style>body{margin:0}table{border-collapse:separate;border-spacing:0}tr{display:table-row}td{display:table-cell;padding:0}</style>\
                    <table id=t><tr id=r1 style='visibility:collapse'><td id=a style='height:50px;width:100px'></td></tr>\
                    <tr id=r2><td id=b style='height:50px;width:20px'></td></tr></table>";
        let (doc, boxes, frags, root) = layout_document_table(html, "#t");
        let node = |id: &str| doc.query_selector(doc.root(), &format!("#{id}")).expect("selector").expect("node");
        let table = find_box_by_node(&boxes, node("t"));
        let r1 = find_box_by_node(&boxes, node("r1"));
        let a = find_box_by_node(&boxes, node("a"));
        let b = find_box_by_node(&boxes, node("b"));
        close(abs_rect(&frags, root, table).width, 100.0);
        close(abs_rect(&frags, root, r1).height, 0.0);
        rect_is(abs_rect(&frags, root, a), (0.0, 0.0, 100.0, 0.0));
        rect_is(abs_rect(&frags, root, b), (0.0, 0.0, 100.0, 50.0));

        let html = "<!DOCTYPE html><style>body{margin:0}table{border-collapse:separate;border-spacing:0}td{display:table-cell;padding:0}</style>\
                    <table id=t2><col id=c1 style='visibility:collapse;width:100px'><col id=c2 style='width:30px'>\
                    <tr><td id=a2 style='height:50px'></td><td id=b2 style='height:50px'></td></tr></table>";
        let (doc, boxes, frags, root) = layout_document_table(html, "#t2");
        let node = |id: &str| doc.query_selector(doc.root(), &format!("#{id}")).expect("selector").expect("node");
        let a = find_box_by_node(&boxes, node("a2"));
        let b = find_box_by_node(&boxes, node("b2"));
        rect_is(abs_rect(&frags, root, a), (0.0, 0.0, 0.0, 50.0));
        rect_is(abs_rect(&frags, root, b), (0.0, 0.0, 30.0, 50.0));
    }

    #[test]
    fn empty_row_group_sits_at_grid_origin() {
        let mut tree = BoxTree::new();
        let style = BoxStyle {
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.border_spacing = (10.0, 10.0);
            });
        let table = add(&mut tree, None, BoxKind::Table, style);
        let empty = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle::default());
        let body = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle::default());
        let r = row(&mut tree, body, BoxStyle::default());
        cell(&mut tree, r, px(100.0, 100.0), 1, 1);
        let (frags, root) = layout(&tree, table);
        rect_is(abs_rect(&frags, root, empty), (10.0, 0.0, 100.0, 0.0));
        rect_is(abs_rect(&frags, root, body), (10.0, 10.0, 100.0, 100.0));

        let mut tree = BoxTree::new();
        let style = BoxStyle {
                ..BoxStyle::default()
            }.with_rare_field(|rare| {
                rare.border_spacing = (10.0, 10.0);
            });
        let table = add(&mut tree, None, BoxKind::Table, style);
        let g1 = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle::default());
        let r1 = row(&mut tree, g1, BoxStyle::default());
        cell(&mut tree, r1, px(100.0, 100.0), 1, 1);
        let between = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle::default());
        let g2 = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle::default());
        let r2 = row(&mut tree, g2, BoxStyle::default());
        cell(&mut tree, r2, px(100.0, 100.0), 1, 1);
        let after = add(&mut tree, Some(table), BoxKind::TableRowGroup, BoxStyle::default());
        let (frags, root) = layout(&tree, table);
        rect_is(abs_rect(&frags, root, g1), (10.0, 10.0, 100.0, 100.0));
        rect_is(abs_rect(&frags, root, between), (10.0, 110.0, 100.0, 0.0));
        rect_is(abs_rect(&frags, root, g2), (10.0, 120.0, 100.0, 100.0));
        rect_is(abs_rect(&frags, root, after), (10.0, 220.0, 100.0, 0.0));
    }
    #[test]
    fn collapsed_grid_builds_every_segment() {
        let mut tree = BoxTree::new();
        let style = BoxStyle::default().with_rare_field(|rare| {
            rare.border_collapse = BorderCollapse::Collapse;
        });
        let table = add(&mut tree, None, BoxKind::Table, style);
        let rows = 501;
        for _ in 0..rows {
            let r = row(&mut tree, table, BoxStyle::default());
            cell(&mut tree, r, px(1.0, 1.0), 1000, 1);
        }
        // Automatic layout merges the columns that only a colspan uses, fixed layout keeps them.
        let st = collect_structure(&tree, None, table, true);
        assert_eq!(st.cols, 1000);
        assert_eq!(st.rows.len(), rows);
        assert_eq!(Collapsed::build(&tree, None, table, &st).rows, rows);
    }
    #[test]
    fn copy_cell_subtree_skips_boxes_beyond_the_depth_cap() {
        let mut src = BoxTree::new();
        let mut parent = None;
        let mut root = None;
        for _ in 0..(MAX_COPY_DEPTH + 8) {
            let id = add(&mut src, parent, BoxKind::Block, BoxStyle::default());
            root.get_or_insert(id);
            parent = Some(id);
        }
        let root = root.expect("root box");
        let mut dst = BoxTree::new();
        let mut map = Vec::new();
        let mode = WritingMode::HorizontalTb;
        let copied = copy_cell_subtree(&src, root, &mut dst, mode, mode, &mut map, true, 0)
            .expect("root copied");
        let mut count = 0usize;
        let mut stack = vec![copied];
        while let Some(id) = stack.pop() {
            assert!(dst.get(id).is_some(), "foreign box id in the copy");
            count += 1;
            stack.extend(dst.children(id));
        }
        assert_eq!(count, MAX_COPY_DEPTH);
    }
}
