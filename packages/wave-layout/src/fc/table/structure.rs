// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collecting the rows, columns, cells and captions of a table into the grid model.

use super::model::{Cell, OccGrid, Structure};
use super::stylo::box_visibility_collapse;
use super::{style_of, MAX_SPAN};
use crate::box_builder::parse_table_span;
use crate::box_tree::{BoxKind, BoxTree};
use crate::sort::sort_keyed;
use crate::style_extract::{CaptionSide, DisplayMode};
use crate::BoxId;
use wave_dom::Document;

#[rustfmt::skip]
fn ensure_col_id(col_ids: &mut Vec<Option<BoxId>>, index: usize, id: Option<BoxId>) {
    while col_ids.len() <= index { col_ids.push(None); }
    col_ids[index] = id;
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
