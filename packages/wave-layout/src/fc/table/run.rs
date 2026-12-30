// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The layout run of one table: cell plans, probing, and the spaces of cells and captions.

use super::cell_copy::{cell_needs_inline_grouping, copy_cell_subtree};
use super::fixed::{
    collect_fixed_cells, collect_fixed_cols, resolve_fixed_columns, specified_px, FixedColumn,
};
use super::model::{cell_column_visible, cell_visible, Cell, Collapsed, Structure};
use super::tracks::{distribute_row_extra, spanned_size, visible_tracks};
use super::Columns;
use super::{
    baseline_aligned, cell_border, column_width, edges, inline_edges, logical_slot_indices,
    margin_edges, padding_edges, style_of, Ctx, E4,
};
use crate::box_tree::{BoxKind, BoxTree};
use crate::context::{ConstraintSpace, ExclusionSpace, KeyHasher, OuterHeights};
use crate::fc::block::cell_block_sizing;
use crate::fc::probe::Trial;
use crate::fc::{border_box_size, box_border_size, relative_offset, LayoutCtx};
use crate::fragment::LayoutCache;
use crate::geometry::{Direction, LogicalSize, WritingMode};
use crate::sort::sort_keyed;
use crate::style_extract::{BoxSizing, BoxStyle, LengthPctAuto};
use crate::{BoxId, FragmentId};
use rustc_hash::FxHashMap;
use std::hash::{Hash, Hasher};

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
    pub(super) trial: Option<Trial>,
    /// The absolute block position that the trial was laid out at.
    pub(super) trial_y: f32,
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
pub(super) struct CapPlan {
    pub(super) id: BoxId,
    pub(super) margin: E4,
    pub(super) padding: E4,
    pub(super) border: E4,
    pub(super) width: f32,
    pub(super) height: f32,
    pub(super) y: f32,
    pub(super) offset: (f32, f32),
    pub(super) frag: Option<FragmentId>,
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
    pub(super) probe_heights: Vec<f32>,
    pub(super) definite: Vec<bool>,
    pub(super) rows: Vec<f32>,
    pub(super) row_definite: Vec<bool>,
    pub(super) row_percent: Vec<f32>,
}

impl TableScratch {
    pub(in crate::fc) fn clear(&mut self) {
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
    pub(in crate::fc) fn clear(&mut self) {
        self.map.clear();
        self.sources.clear();
        self.stack.clear();
        self.children.clear();
    }
}
pub(super) fn vertical_table_style(
    style: &BoxStyle,
    mode: WritingMode,
    dir: Direction,
) -> BoxStyle {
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
pub(super) fn table_layout_space(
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
    pub(super) fn basis(&self) -> f32 { self.space.pct_inline.unwrap_or(self.space.available.inline).max(0.0) }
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
    pub(super) fn fixed(&self, st: &Structure, col: Option<&Collapsed>, grid_avail: f32, content_width: f32, basis: f32, sx: f32) -> Vec<f32> {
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
    pub(super) fn fit_baselines(&mut self, st: &Structure, laid: &mut [CellPlan<'_>], row_cells: &[Vec<usize>], rows: &mut [f32]) {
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
    pub(super) fn needs_normalize(&self, cell_id: BoxId) -> bool {
        let orig_mode = style_of(self.boxes, cell_id).map_or(self.table_mode, |s| s.writing_mode);
        self.boxes.get(cell_id).is_some_and(|n| n.node_id.is_none())
            && (orig_mode != self.table_mode || cell_needs_inline_grouping(self.boxes, cell_id))
    }
    pub(super) fn probe_cell_width(&mut self, cell_id: BoxId, child: &ConstraintSpace) -> f32 {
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
    pub(super) fn layout_cell(&mut self, cell_id: BoxId, child: &ConstraintSpace) -> FragmentId {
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

    pub(super) fn cell_space(&self, id: BoxId, content_w: f32, content_h: f32, use_inline: bool, use_block: bool) -> ConstraintSpace {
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
    pub(super) fn plan_captions(&mut self, caps: &[BoxId], content: f32, table: (f32, Option<f32>)) -> Vec<CapPlan> {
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
    pub(super) fn layout_captions(&mut self, caps: &mut [CapPlan], start_y: f32) {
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
    pub(super) fn apply_group_heights(&self, st: &Structure, heights: &mut [f32], definite: &mut [bool], sy: f32, block: Option<f32>) {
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
