// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! CSS Tables Level 3 sizing, border models, and grid layout.

mod cell_copy;
mod columns;
mod fixed;
#[cfg(test)]
mod kept_trials;
#[cfg(test)]
mod large_collapsed;
mod layout;
mod measure;
mod model;
mod parts;
mod run;
mod structure;
mod stylo;
mod tracks;
mod vertical_align;

pub use layout::layout_table;
pub use measure::measure_table;
pub(crate) use columns::Columns;
pub(super) use fixed::measure_cell_content;
pub(crate) use run::{CellScratch, TableScratch};
pub(super) use measure::widest_item;

use crate::box_tree::BoxTree;
use crate::fc::LayoutCtx;
use crate::geometry::{Direction, PhysicalEdges, PhysicalSize, WritingMode};
use crate::style_extract::{BoxStyle, LengthPctAuto, VerticalAlign};
use crate::BoxId;
use model::{Cell, Collapsed, Structure};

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

fn logical_slot_indices(mode: WritingMode, dir: Direction) -> (usize, usize, usize, usize) {
    crate::fc::align::side_indices(mode, dir)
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

#[rustfmt::skip]
pub(crate) fn baseline_aligned(va: VerticalAlign) -> bool {
    matches!(va, VerticalAlign::Baseline | VerticalAlign::Length(_) | VerticalAlign::Percent(_) | VerticalAlign::Calc { .. } | VerticalAlign::Math(_))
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
mod tests;
