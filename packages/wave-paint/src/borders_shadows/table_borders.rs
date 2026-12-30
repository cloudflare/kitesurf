// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Collapsed table border model and table-part border suppression.

use std::cell::RefCell;

use super::border_paint::{border_side_visible, paint_border_side, side_geometries};
use super::BorderStyleKind;
use crate::style_extract::{current_color, resolve_color, resolve_element_node};
use crate::{PaintSink, Rgba8};
use style::color::AbsoluteColor;
use style::properties::ComputedValues;
use style::values::computed::{
    BorderCollapse, BorderSideWidth, BorderStyle, Color, DirectionProperty, Display, EmptyCells,
    Visibility, WhiteSpaceCollapse,
};
use wave_dom::{Document, NodeId, NodeKind};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect};
use wave_layout::query::RunText;
use wave_layout::view::{LayoutView, Piece, Rounded, ViewItem};

/// Whether a table part cannot paint individual borders in the separated model.
pub fn is_separated_borderless_table_part(cv: &ComputedValues) -> bool {
    matches!(
        *cv.get_box().get_display(),
        Display::TableRow
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableColumn
            | Display::TableColumnGroup
    )
}

/// Whether a table part or cell must suppress its background and borders.
pub fn should_suppress_empty_table_part(
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    cv: &ComputedValues,
    collapsed_ancestor: bool,
) -> bool {
    match *cv.get_box().get_display() {
        Display::TableColumn | Display::TableColumnGroup => true,
        Display::TableRow
        | Display::TableRowGroup
        | Display::TableHeaderGroup
        | Display::TableFooterGroup => !table_part_has_cell_fragment(doc, view, piece),
        Display::TableCell => {
            if collapsed_ancestor
                || !matches!(
                    cv.get_inherited_table().border_collapse,
                    BorderCollapse::Separate
                )
                || !matches!(cv.get_inherited_table().empty_cells, EmptyCells::Hide)
            {
                return false;
            }
            is_empty_table_cell(doc, view, piece)
        }
        _ => false,
    }
}

fn table_part_has_cell_fragment(doc: &Document, view: LayoutView, root: Piece) -> bool {
    let mut stack: Vec<Piece> = view.children(root).collect();
    while let Some(child) = stack.pop() {
        let is_container = view.node(child).is_some_and(|node| {
            doc.with_computed_style(node, is_separated_borderless_table_part)
                .unwrap_or(false)
        });
        if is_container {
            stack.extend(view.children(child));
        } else {
            return true;
        }
    }
    false
}

fn is_empty_table_cell(doc: &Document, view: LayoutView, piece: Piece) -> bool {
    if cell_has_visible_line_content(doc, view, piece) {
        return false;
    }
    if cell_has_visible_child_fragment(doc, view, piece) {
        return false;
    }
    if let Some(cell_node) = view.node(piece) {
        if cell_dom_has_visible_content(doc, cell_node) {
            return false;
        }
    }
    true
}

fn text_is_non_empty_for_empty_cells(text: &str, collapse: WhiteSpaceCollapse) -> bool {
    match collapse {
        WhiteSpaceCollapse::Preserve
        | WhiteSpaceCollapse::BreakSpaces
        | WhiteSpaceCollapse::PreserveSpaces => !text.is_empty(),
        WhiteSpaceCollapse::PreserveBreaks => text
            .chars()
            .any(|ch| !matches!(ch, ' ' | '\t' | '\r' | '\x0C')),
        WhiteSpaceCollapse::Collapse => text
            .chars()
            .any(|ch| !matches!(ch, ' ' | '\t' | '\n' | '\r' | '\x0C')),
    }
}

fn text_node_is_visible_non_empty(
    doc: &Document,
    text_node: NodeId,
    range: Option<(usize, usize)>,
) -> bool {
    let Some(owner) = resolve_element_node(doc, text_node) else {
        return false;
    };
    let Some((visible, collapse)) = doc.with_computed_style(owner, |cv| {
        (
            matches!(cv.get_inherited_box().visibility, Visibility::Visible),
            cv.get_inherited_text().white_space_collapse,
        )
    }) else {
        return false;
    };
    if !visible {
        return false;
    }
    let Some(full) = doc.text(text_node) else {
        return false;
    };
    let text = range.and_then(|_| RunText::of_node(doc, text_node));
    let part = text.as_ref().zip(range);
    let part = part.and_then(|(text, (start, end))| text.text().get(start..end));
    text_is_non_empty_for_empty_cells(part.unwrap_or(full), collapse)
}

fn element_visibility_visible(doc: &Document, node: NodeId) -> bool {
    let Some(owner) = resolve_element_node(doc, node) else {
        return true;
    };
    doc.with_computed_style(owner, |cv| {
        matches!(cv.get_inherited_box().visibility, Visibility::Visible)
    })
    .unwrap_or(true)
}

fn line_item_is_visible_content(doc: &Document, item: ViewItem) -> bool {
    match item {
        ViewItem::TextRun {
            node,
            glyph_len,
            source_start,
            source_end,
            ..
        } => {
            if glyph_len == 0 {
                return false;
            }
            match node {
                Some(node) if doc.text(node).is_some() => text_node_is_visible_non_empty(
                    doc,
                    node,
                    Some((source_start as usize, source_end as usize)),
                ),
                Some(node) => element_visibility_visible(doc, node),
                None => true,
            }
        }
        ViewItem::Decoration { node, .. } => {
            node.is_none_or(|node| element_visibility_visible(doc, node))
        }
        ViewItem::Atomic { .. } => false,
    }
}

fn cell_has_visible_line_content(doc: &Document, view: LayoutView, piece: Piece) -> bool {
    for line in view.lines(piece) {
        if line
            .items()
            .any(|item| line_item_is_visible_content(doc, item))
        {
            return true;
        }
    }
    false
}

fn cell_has_visible_child_fragment(doc: &Document, view: LayoutView, root: Piece) -> bool {
    let mut stack: Vec<Piece> = view.children(root).collect();
    while let Some(child) = stack.pop() {
        let Some(node) = view.node(child) else {
            if cell_has_visible_line_content(doc, view, child) {
                return true;
            }
            stack.extend(view.children(child));
            continue;
        };
        let is_abs = doc
            .with_computed_style(node, |cv| cv.get_box().position.is_absolutely_positioned())
            .unwrap_or(false);
        if is_abs {
            continue;
        }
        if !view.visibility_hidden(child) && element_visibility_visible(doc, node) {
            return true;
        }
        stack.extend(view.children(child));
    }
    false
}

fn cell_dom_has_visible_content(doc: &Document, cell_node: NodeId) -> bool {
    let mut stack: Vec<NodeId> = doc.children(cell_node);
    while let Some(id) = stack.pop() {
        let Some(links) = doc.links(id) else {
            continue;
        };
        match links.kind {
            NodeKind::Text => {
                if text_node_is_visible_non_empty(doc, id, None) {
                    return true;
                }
            }
            NodeKind::Element => {
                if check_cell_element_child(doc, id, &mut stack) {
                    return true;
                }
            }
            _ => {}
        }
    }
    false
}

fn check_cell_element_child(doc: &Document, node: NodeId, stack: &mut Vec<NodeId>) -> bool {
    let Some((skip, contents, visible)) = doc.with_computed_style(node, |cv| {
        let display = *cv.get_box().get_display();
        let skip = display.is_none() || cv.get_box().position.is_absolutely_positioned();
        let visible = matches!(cv.get_inherited_box().visibility, Visibility::Visible);
        (skip, display.is_contents(), visible)
    }) else {
        return false;
    };
    if skip {
        return false;
    }
    if contents || !visible {
        stack.extend(doc.children(node));
        return false;
    }
    true
}

/// Whether a computed style is a table box.
pub fn is_table_style(cv: &ComputedValues) -> bool {
    matches!(
        *cv.get_box().get_display(),
        Display::Table | Display::InlineTable
    )
}

/// Whether a computed style is a table or collapsed-model cell.
pub fn is_collapsed_table_style(cv: &ComputedValues) -> bool {
    matches!(
        *cv.get_box().get_display(),
        Display::Table | Display::InlineTable | Display::TableCell
    ) && matches!(
        cv.get_inherited_table().border_collapse,
        BorderCollapse::Collapse
    )
}

/// Whether a computed style is a collapsed-model table part.
pub fn is_collapsed_border_cell_style(cv: &ComputedValues) -> bool {
    matches!(
        *cv.get_box().get_display(),
        Display::TableCell
            | Display::TableRow
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableColumn
            | Display::TableColumnGroup
    ) && matches!(
        cv.get_inherited_table().border_collapse,
        BorderCollapse::Collapse
    )
}

#[derive(Clone, Copy)]
pub(crate) struct CollapsedEdge {
    pub(crate) width: f32,
    pub(crate) style: BorderStyleKind,
    pub(crate) hidden: bool,
    pub(crate) color: Rgba8,
    pub(crate) side: u8,
}

impl CollapsedEdge {
    const EMPTY: Self = Self {
        width: 0.0,
        style: BorderStyleKind::None,
        hidden: false,
        color: Rgba8::TRANSPARENT,
        side: 0,
    };
}

#[derive(Clone, Copy)]
pub(super) struct CollapsedCandidate {
    pub(super) edge: CollapsedEdge,
    pub(super) elem: u8,
    pub(super) order: u32,
}

pub(super) const EMPTY_COLLAPSED_CANDIDATE: CollapsedCandidate = CollapsedCandidate {
    edge: CollapsedEdge::EMPTY,
    elem: 0,
    order: u32::MAX,
};

fn collapsed_edge_from_side(
    width: &BorderSideWidth,
    style: BorderStyle,
    color: &Color,
    current: &AbsoluteColor,
    side: u8,
) -> CollapsedEdge {
    if matches!(style, BorderStyle::Hidden) {
        return CollapsedEdge {
            hidden: true,
            side,
            ..CollapsedEdge::EMPTY
        };
    }
    let kind = match style {
        BorderStyle::None => BorderStyleKind::None,
        BorderStyle::Solid => BorderStyleKind::Solid,
        BorderStyle::Dashed => BorderStyleKind::Dashed,
        BorderStyle::Dotted => BorderStyleKind::Dotted,
        BorderStyle::Double => BorderStyleKind::Double,
        BorderStyle::Groove => BorderStyleKind::Groove,
        BorderStyle::Ridge => BorderStyleKind::Ridge,
        BorderStyle::Inset => BorderStyleKind::Inset,
        BorderStyle::Outset => BorderStyleKind::Outset,
        BorderStyle::Hidden => BorderStyleKind::None,
    };
    if kind == BorderStyleKind::None {
        return CollapsedEdge {
            side,
            ..CollapsedEdge::EMPTY
        };
    }
    let width = width.0.to_f32_px().max(0.0);
    CollapsedEdge {
        width,
        style: kind,
        hidden: false,
        color: resolve_color(color, current),
        side,
    }
}

pub(crate) fn border_edges_from_cv(cv: &ComputedValues) -> [CollapsedEdge; 4] {
    let current = current_color(cv);
    let b = cv.get_border();
    let sides = [
        (&b.border_top_width, b.border_top_style, &b.border_top_color),
        (
            &b.border_right_width,
            b.border_right_style,
            &b.border_right_color,
        ),
        (
            &b.border_bottom_width,
            b.border_bottom_style,
            &b.border_bottom_color,
        ),
        (
            &b.border_left_width,
            b.border_left_style,
            &b.border_left_color,
        ),
    ];
    std::array::from_fn(|i| {
        let (width, style, color) = sides[i];
        collapsed_edge_from_side(width, style, color, &current, i as u8)
    })
}

fn collapsed_style_rank(edge: &CollapsedEdge) -> u8 {
    if edge.hidden {
        return 9;
    }
    match edge.style {
        BorderStyleKind::Double => 8,
        BorderStyleKind::Solid => 7,
        BorderStyleKind::Dashed => 6,
        BorderStyleKind::Dotted => 5,
        BorderStyleKind::Ridge => 4,
        BorderStyleKind::Outset => 3,
        BorderStyleKind::Groove => 2,
        BorderStyleKind::Inset => 1,
        BorderStyleKind::None => 0,
    }
}

fn collapsed_candidate_wins(a: &CollapsedCandidate, b: &CollapsedCandidate) -> bool {
    if a.edge.hidden != b.edge.hidden {
        return a.edge.hidden;
    }
    if (a.edge.width - b.edge.width).abs() > 1e-4 {
        return a.edge.width > b.edge.width;
    }
    let (rank_a, rank_b) = (collapsed_style_rank(&a.edge), collapsed_style_rank(&b.edge));
    if rank_a != rank_b {
        return rank_a > rank_b;
    }
    if a.elem != b.elem {
        return a.elem > b.elem;
    }
    a.order < b.order
}

fn offer_collapsed(slots: &mut [CollapsedCandidate], index: usize, candidate: CollapsedCandidate) {
    let Some(slot) = slots.get_mut(index) else {
        return;
    };
    if collapsed_candidate_wins(&candidate, slot) {
        *slot = candidate;
    }
}

fn paint_vertical_order(rtl: bool, side: usize) -> u32 {
    match (rtl, side) {
        (false, 1) | (true, 3) => 0,
        _ => 1,
    }
}

fn paint_horizontal_order(side: usize) -> u32 {
    if side == 2 {
        0
    } else {
        1
    }
}

/// Paint one collapsed border edge segment using the normal border styles.
pub fn paint_collapsed_border_edge<S: PaintSink>(
    sink: &mut S,
    band: PhysicalRect,
    side: usize,
    width: f32,
    style: BorderStyleKind,
    color: Rgba8,
) {
    if !border_side_visible(width, style, color) || band.width <= 0.0 || band.height <= 0.0 {
        return;
    }
    let mut widths = [0.0; 4];
    widths[side] = width;
    let geometries = side_geometries(band, widths);
    paint_border_side(sink, band, geometries[side], side, width, style, color);
}

struct CollapsedPaintCell {
    rect: PhysicalRect,
    node: Option<NodeId>,
    row_node: Option<NodeId>,
    group_node: Option<NodeId>,
}

struct CollapsedColumnInfo {
    node: Option<NodeId>,
    group: Option<NodeId>,
    collapsed: bool,
}

struct CollapsedMappedCell {
    r0: usize,
    r1: usize,
    c0: usize,
    c1: usize,
    edges: [CollapsedEdge; 4],
}

fn collect_collapsed_cells(
    doc: &Document,
    view: LayoutView,
    grid: Piece,
    mut visit: impl FnMut(CollapsedPaintCell),
) {
    for child in view.children(grid) {
        let node = view.node(child);
        let display = node
            .and_then(|n| doc.primary_styles(n))
            .map(|cv| *cv.get_box().get_display());
        match display {
            Some(Display::TableRowGroup)
            | Some(Display::TableHeaderGroup)
            | Some(Display::TableFooterGroup) => {
                let Some(Rounded(border)) = view.border_box(child) else {
                    continue;
                };
                for row in view.children(child) {
                    collect_collapsed_row(view, row, node, border.x, border.y, &mut visit);
                }
            }
            Some(Display::TableRow) | None => {
                collect_collapsed_row(view, child, None, 0.0, 0.0, &mut visit);
            }
            Some(Display::TableCell) => {
                collect_collapsed_cell(view, child, 0.0, 0.0, None, None, &mut visit);
            }
            _ => {}
        }
    }
}

fn collect_collapsed_row(
    view: LayoutView,
    row: Piece,
    group_node: Option<NodeId>,
    gx: f32,
    gy: f32,
    visit: &mut impl FnMut(CollapsedPaintCell),
) {
    let Some(Rounded(row_box)) = view.border_box(row) else {
        return;
    };
    let row_node = view.node(row);
    let rx = gx + row_box.x;
    let ry = gy + row_box.y;
    for cell in view.children(row) {
        collect_collapsed_cell(view, cell, rx, ry, row_node, group_node, visit);
    }
}

#[allow(clippy::too_many_arguments)]
fn collect_collapsed_cell(
    view: LayoutView,
    cell: Piece,
    ox: f32,
    oy: f32,
    row_node: Option<NodeId>,
    group_node: Option<NodeId>,
    visit: &mut impl FnMut(CollapsedPaintCell),
) {
    let Some(Rounded(cell_box)) = view.border_box(cell) else {
        return;
    };
    if view.visibility_hidden(cell) {
        return;
    }
    visit(CollapsedPaintCell {
        rect: PhysicalRect {
            x: ox + cell_box.x,
            y: oy + cell_box.y,
            width: cell_box.width,
            height: cell_box.height,
        },
        node: view.node(cell),
        row_node,
        group_node,
    });
}

fn collect_collapsed_columns(doc: &Document, table: NodeId) -> Vec<CollapsedColumnInfo> {
    let mut out = Vec::new();
    for child in doc.children(table) {
        let Some(cv) = doc.primary_styles(child) else {
            continue;
        };
        let collapsed = matches!(cv.get_inherited_box().visibility, Visibility::Collapse);
        match *cv.get_box().get_display() {
            Display::TableColumn => out.push(CollapsedColumnInfo {
                node: Some(child),
                group: None,
                collapsed,
            }),
            Display::TableColumnGroup => {
                let mut cols = Vec::new();
                for grandchild in doc.children(child) {
                    let Some(gcv) = doc.primary_styles(grandchild) else {
                        continue;
                    };
                    if matches!(*gcv.get_box().get_display(), Display::TableColumn) {
                        cols.push(grandchild);
                    }
                }
                if cols.is_empty() {
                    out.push(CollapsedColumnInfo {
                        node: None,
                        group: Some(child),
                        collapsed,
                    });
                    continue;
                }
                for col in cols {
                    let col_collapsed = doc.primary_styles(col).is_some_and(|ccv| {
                        matches!(ccv.get_inherited_box().visibility, Visibility::Collapse)
                    });
                    out.push(CollapsedColumnInfo {
                        node: Some(col),
                        group: Some(child),
                        collapsed: collapsed || col_collapsed,
                    });
                }
            }
            _ => {}
        }
    }
    out.retain(|col| !col.collapsed);
    out
}

fn sorted_unique(values: &mut Vec<f32>) {
    values.sort_by(|a, b| a.total_cmp(b));
    values.dedup_by(|a, b| (*a - *b).abs() <= 0.05);
}

fn collect_collapsed_axes(cells: &[CollapsedPaintCell]) -> (Vec<f32>, Vec<f32>) {
    let mut xs = Vec::new();
    let mut ys = Vec::new();
    for cell in cells {
        xs.push(cell.rect.x);
        xs.push(cell.rect.x + cell.rect.width);
        ys.push(cell.rect.y);
        ys.push(cell.rect.y + cell.rect.height);
    }
    sorted_unique(&mut xs);
    sorted_unique(&mut ys);
    (xs, ys)
}

fn boundary_index(bounds: &[f32], value: f32) -> Option<usize> {
    if bounds.is_empty() {
        return None;
    }
    let mut lo = 0usize;
    let mut hi = bounds.len();
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if bounds[mid] < value {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let start = lo.saturating_sub(1);
    let end = (lo + 1).min(bounds.len() - 1);
    for index in start..=end {
        if (bounds[index] - value).abs() <= 0.05 {
            return Some(index);
        }
    }
    None
}

/// The collapsed-border candidate grid one table band offers its own edges into.
struct CollapsedOffer<'a> {
    h: &'a mut [CollapsedCandidate],
    v: &'a mut [CollapsedCandidate],
    cols: usize,
    rows: usize,
    rtl: bool,
    row_start: usize,
    row_end: usize,
}

impl CollapsedOffer<'_> {
    /// Offer `edge` on the horizontal line above `line`, across `c0..c1`.
    fn h_edge(
        &mut self,
        line: usize,
        c0: usize,
        c1: usize,
        elem: u8,
        side: usize,
        edge: CollapsedEdge,
    ) {
        let order = paint_horizontal_order(side);
        let base = (line - self.row_start) * self.cols;
        for c in c0..c1 {
            let index = base + c;
            offer_collapsed(self.h, index, CollapsedCandidate { edge, elem, order });
        }
    }

    /// Offer `edge` on the vertical line left of `col`, down `r0..r1`.
    fn v_edge(
        &mut self,
        r0: usize,
        r1: usize,
        col: usize,
        elem: u8,
        side: usize,
        edge: CollapsedEdge,
    ) {
        let order = paint_vertical_order(self.rtl, side);
        let stride = self.cols + 1;
        for r in r0..r1 {
            let index = (r - self.row_start) * stride + col;
            offer_collapsed(self.v, index, CollapsedCandidate { edge, elem, order });
        }
    }

    /// Offer the top and bottom of a box spanning `col_start..col_end`, and both its sides.
    fn box_edges(
        &mut self,
        col_start: usize,
        col_end: usize,
        elem: u8,
        edges: &[CollapsedEdge; 4],
    ) {
        if self.row_start == 0 {
            self.h_edge(0, col_start, col_end, elem, 0, edges[0]);
        }
        if self.row_end == self.rows {
            self.h_edge(self.rows, col_start, col_end, elem, 2, edges[2]);
        }
        self.v_edge(self.row_start, self.row_end, col_start, elem, 3, edges[3]);
        self.v_edge(self.row_start, self.row_end, col_end, elem, 1, edges[1]);
    }

    /// Offer one row band's sides, and the horizontal lines its own box or group owns.
    fn row_edges(
        &mut self,
        row: usize,
        elem: u8,
        edges: &[CollapsedEdge; 4],
        top: bool,
        bottom: bool,
    ) {
        let cols = self.cols;
        if top {
            self.h_edge(row, 0, cols, elem, 0, edges[0]);
        }
        if bottom {
            self.h_edge(row + 1, 0, cols, elem, 2, edges[2]);
        }
        self.v_edge(row, row + 1, 0, elem, 3, edges[3]);
        self.v_edge(row, row + 1, cols, elem, 1, edges[1]);
    }
}

fn offer_collapsed_column_edges(
    doc: &Document,
    grid: &mut CollapsedOffer<'_>,
    col_index: usize,
    columns: &[CollapsedColumnInfo],
) {
    let Some(col) = columns.get(col_index) else {
        return;
    };
    let (row_start, row_end) = (grid.row_start, grid.row_end);
    if let Some(node) = col.node {
        if let Some(cv) = doc.primary_styles(node) {
            let edges = border_edges_from_cv(&*cv);
            grid.box_edges(col_index, col_index + 1, 2, &edges);
        }
    }
    let Some(group) = col.group else {
        return;
    };
    let Some(cv) = doc.primary_styles(group) else {
        return;
    };
    let edges = border_edges_from_cv(&*cv);
    grid.box_edges(col_index, col_index + 1, 1, &edges);
    // The grid may have more columns than there are column elements.
    let in_group = |index: usize| {
        columns
            .get(index)
            .is_some_and(|col| col.group == Some(group))
    };
    if col_index == 0 || !in_group(col_index - 1) {
        grid.v_edge(row_start, row_end, col_index, 1, 3, edges[3]);
    }
    if col_index + 1 == grid.cols || !in_group(col_index + 1) {
        grid.v_edge(row_start, row_end, col_index + 1, 1, 1, edges[1]);
    }
}
fn offer_collapsed_row_edges(
    doc: &Document,
    grid: &mut CollapsedOffer<'_>,
    row_index: usize,
    row_nodes: &[Option<NodeId>],
    row_groups: &[Option<NodeId>],
) {
    if let Some(node) = row_nodes[row_index] {
        if let Some(cv) = doc.primary_styles(node) {
            let edges = border_edges_from_cv(&*cv);
            grid.row_edges(row_index, 4, &edges, true, true);
        }
    }
    let Some(group) = row_groups[row_index] else {
        return;
    };
    let Some(cv) = doc.primary_styles(group) else {
        return;
    };
    let edges = border_edges_from_cv(&*cv);
    let group_start = row_index == 0 || row_groups[row_index - 1] != Some(group);
    let group_end = row_index + 1 == grid.rows || row_groups[row_index + 1] != Some(group);
    grid.row_edges(row_index, 3, &edges, group_start, group_end);
}

fn offer_collapsed_cell_edges(grid: &mut CollapsedOffer<'_>, cell: &CollapsedMappedCell) {
    if cell.r0 >= grid.row_start {
        grid.h_edge(cell.r0, cell.c0, cell.c1, 5, 0, cell.edges[0]);
    }
    if cell.r1 <= grid.row_end {
        grid.h_edge(cell.r1, cell.c0, cell.c1, 5, 2, cell.edges[2]);
    }
    let (r0, r1) = (cell.r0.max(grid.row_start), cell.r1.min(grid.row_end));
    grid.v_edge(r0, r1, cell.c0, 5, 3, cell.edges[3]);
    grid.v_edge(r0, r1, cell.c1, 5, 1, cell.edges[1]);
}

fn collapsed_edge_paintable(edge: &CollapsedEdge) -> bool {
    !edge.hidden
        && edge.width > 0.0
        && edge.style != BorderStyleKind::None
        && !edge.color.is_transparent()
}

fn collapsed_h_extent(
    c: usize,
    r: usize,
    row_start: usize,
    cols: usize,
    rows: usize,
    band_rows: usize,
    x0: f32,
    x1: f32,
    h: &[CollapsedCandidate],
    v: &[CollapsedCandidate],
    rtl: bool,
) -> (f32, f32) {
    let side = h[(r - row_start) * cols + c].edge.side;
    let vr = if side == 0 {
        r.min(rows.saturating_sub(1))
    } else {
        r.saturating_sub(1)
    };
    let v_row = vr as isize - row_start as isize;
    let v_width = |col: usize| {
        if v_row < 0 || v_row as usize >= band_rows {
            return 0.0;
        }
        v[v_row as usize * (cols + 1) + col].edge.width.max(0.0)
    };
    let left_half = v_width(c) * 0.5;
    let right_half = v_width(c + 1) * 0.5;
    if rtl {
        let left = x0 - left_half;
        let right = if c + 1 == cols {
            x1 + right_half
        } else {
            x1 - right_half
        };
        (left, right)
    } else {
        let left = if c == 0 {
            x0 - left_half
        } else {
            x0 + left_half
        };
        (left, x1 + right_half)
    }
}

fn collapsed_v_extent(
    c: usize,
    r: usize,
    row_start: usize,
    cols: usize,
    y0: f32,
    y1: f32,
    h: &[CollapsedCandidate],
    v: &[CollapsedCandidate],
) -> (f32, f32) {
    let local_r = r - row_start;
    let side = v[local_r * (cols + 1) + c].edge.side;
    let hc = if side == 3 {
        c.min(cols.saturating_sub(1))
    } else {
        c.saturating_sub(1)
    };
    let top_half = h[local_r * cols + hc].edge.width.max(0.0) * 0.5;
    let bottom_half = h[(local_r + 1) * cols + hc].edge.width.max(0.0) * 0.5;
    (y0 - top_half, y1 + bottom_half)
}

// Higher rank paints later: inline-start vertical, top, inline-end vertical, bottom.
fn collapsed_paint_rank(rtl: bool, side: u8) -> u8 {
    match side {
        0 => 1,
        2 => 3,
        3 => {
            if rtl {
                2
            } else {
                0
            }
        }
        _ => {
            if rtl {
                0
            } else {
                2
            }
        }
    }
}

struct CollapsedPaintEdge {
    band: PhysicalRect,
    side: usize,
    width: f32,
    style: BorderStyleKind,
    color: Rgba8,
    rank: u8,
}

// Half-pixel edges go to the lower pixel, so an odd-width border gives its extra pixel to one side.
fn snap_collapsed_edge(value: f32) -> f32 {
    ((value * 64.0).round() / 64.0 - 0.5).ceil()
}

pub(super) fn snapped_collapsed_band(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    let (left, top) = (snap_collapsed_edge(x), snap_collapsed_edge(y));
    PhysicalRect {
        x: left,
        y: top,
        width: (snap_collapsed_edge(x + width) - left).max(0.0),
        height: (snap_collapsed_edge(y + height) - top).max(0.0),
    }
}

#[derive(Clone, Copy)]
enum CollapsedAxis {
    Horizontal,
    Vertical,
}

struct CollapsedGrid<'a> {
    h: &'a [CollapsedCandidate],
    v: &'a [CollapsedCandidate],
    xs: &'a [f32],
    ys: &'a [f32],
    origin: PhysicalPoint,
    cols: usize,
    rows: usize,
    rtl: bool,
}

impl CollapsedGrid<'_> {
    fn collect(
        &self,
        out: &mut Vec<CollapsedPaintEdge>,
        axis: CollapsedAxis,
        row_start: usize,
        row_end: usize,
    ) {
        let (cols, rows, rtl) = (self.cols, self.rows, self.rtl);
        let band_rows = row_end - row_start;
        let (row_limit, col_limit) = match axis {
            CollapsedAxis::Horizontal => (row_end + 1, cols),
            CollapsedAxis::Vertical => (row_end, cols + 1),
        };
        for r in row_start..row_limit {
            let local_r = r - row_start;
            for c in 0..col_limit {
                let edge = match axis {
                    CollapsedAxis::Horizontal => self.h[local_r * cols + c].edge,
                    CollapsedAxis::Vertical => self.v[local_r * (cols + 1) + c].edge,
                };
                if !collapsed_edge_paintable(&edge) {
                    continue;
                }
                let (band, side) = match axis {
                    CollapsedAxis::Horizontal => {
                        let (x0, x1) = collapsed_h_extent(
                            c,
                            r,
                            row_start,
                            cols,
                            rows,
                            band_rows,
                            self.origin.x + self.xs[c],
                            self.origin.x + self.xs[c + 1],
                            self.h,
                            self.v,
                            rtl,
                        );
                        let line_y = self.origin.y + self.ys[r];
                        let band = snapped_collapsed_band(
                            x0,
                            line_y - edge.width * 0.5,
                            x1 - x0,
                            edge.width,
                        );
                        (band, if edge.side == 2 { 2 } else { 0 })
                    }
                    CollapsedAxis::Vertical => {
                        let (y0, y1) = collapsed_v_extent(
                            c,
                            r,
                            row_start,
                            cols,
                            self.origin.y + self.ys[r],
                            self.origin.y + self.ys[r + 1],
                            self.h,
                            self.v,
                        );
                        let line_x = self.origin.x + self.xs[c];
                        let band = snapped_collapsed_band(
                            line_x - edge.width * 0.5,
                            y0,
                            edge.width,
                            y1 - y0,
                        );
                        (band, if edge.side == 1 { 1 } else { 3 })
                    }
                };
                out.push(CollapsedPaintEdge {
                    band,
                    side,
                    width: edge.width,
                    style: edge.style,
                    color: edge.color,
                    rank: collapsed_paint_rank(rtl, edge.side),
                });
            }
        }
    }
}

pub(super) fn paint_collapsed_edges<S: PaintSink>(
    sink: &mut S,
    h: &[CollapsedCandidate],
    v: &[CollapsedCandidate],
    xs: &[f32],
    ys: &[f32],
    origin: PhysicalPoint,
    cols: usize,
    rows: usize,
    rtl: bool,
    row_start: usize,
    row_end: usize,
) {
    let capacity = (row_end - row_start + 1) * cols + (row_end - row_start) * (cols + 1);
    let mut edges: Vec<CollapsedPaintEdge> = Vec::with_capacity(capacity);
    let grid = CollapsedGrid {
        h,
        v,
        xs,
        ys,
        origin,
        cols,
        rows,
        rtl,
    };
    grid.collect(&mut edges, CollapsedAxis::Horizontal, row_start, row_end);
    grid.collect(&mut edges, CollapsedAxis::Vertical, row_start, row_end);
    let uniform = edges.first().is_some_and(|first| {
        edges.iter().all(|edge| {
            (edge.width - first.width).abs() <= f32::EPSILON
                && edge.style == first.style
                && edge.color == first.color
        })
    });
    if !uniform {
        edges.sort_by(|a, b| a.width.total_cmp(&b.width).then(a.rank.cmp(&b.rank)));
    }
    for edge in &edges {
        paint_collapsed_border_edge(
            sink, edge.band, edge.side, edge.width, edge.style, edge.color,
        );
    }
}

/// Return the physical column and row grid boundaries of a table.
pub fn table_grid_axes(
    doc: &Document,
    view: LayoutView,
    grid: Piece,
) -> Option<(Vec<f32>, Vec<f32>)> {
    let mut cells = Vec::new();
    collect_collapsed_cells(doc, view, grid, |cell| cells.push(cell));
    if cells.is_empty() {
        return None;
    }
    let (xs, ys) = collect_collapsed_axes(&cells);
    (xs.len() >= 2 && ys.len() >= 2).then_some((xs, ys))
}

/// Border boxes of the table cells under a grid fragment, in grid coordinates.
pub fn table_grid_cell_rects(doc: &Document, view: LayoutView, grid: Piece) -> Vec<PhysicalRect> {
    let mut cells = Vec::new();
    collect_collapsed_cells(doc, view, grid, |cell| cells.push(cell));
    cells
        .into_iter()
        .map(|cell| cell.rect)
        .filter(|r| r.width > 0.0 && r.height > 0.0)
        .collect()
}

/// Border boxes of the cell fragments under a table part, relative to that part.
pub fn table_part_cell_rects(doc: &Document, view: LayoutView, part: Piece) -> Vec<PhysicalRect> {
    let mut out = Vec::new();
    collect_part_cell_rects(doc, view, part, 0.0, 0.0, &mut out);
    out
}

fn collect_part_cell_rects(
    doc: &Document,
    view: LayoutView,
    part: Piece,
    ox: f32,
    oy: f32,
    out: &mut Vec<PhysicalRect>,
) {
    for child in view.children(part) {
        let Some(node) = view.node(child) else {
            continue;
        };
        let Some(cv) = doc.primary_styles(node) else {
            continue;
        };
        let Some(Rounded(r)) = view.border_box(child) else {
            continue;
        };
        let (x, y) = (ox + r.x, oy + r.y);
        match *cv.get_box().get_display() {
            Display::TableCell => {
                if !view.visibility_hidden(child) && r.width > 0.0 && r.height > 0.0 {
                    out.push(PhysicalRect {
                        x,
                        y,
                        width: r.width,
                        height: r.height,
                    });
                }
            }
            Display::TableRow
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup => collect_part_cell_rects(doc, view, child, x, y, out),
            _ => {}
        }
    }
}

/// Return table column and column-group nodes in physical column order.
pub fn table_columns_for_paint(
    doc: &Document,
    table_node: NodeId,
    rtl: bool,
) -> Vec<(Option<NodeId>, Option<NodeId>)> {
    let mut columns = collect_collapsed_columns(doc, table_node);
    if rtl {
        columns.reverse();
    }
    let has_gaps = doc.primary_styles(table_node).is_some_and(|cv| {
        let table = cv.get_inherited_table();
        matches!(table.border_collapse, BorderCollapse::Separate)
            && table.border_spacing.0.width.px() > 0.0
    });
    if has_gaps && columns.len() > 1 {
        let mut spaced = Vec::with_capacity(columns.len() * 2 - 1);
        let mut prev_group = None;
        for col in columns {
            if !spaced.is_empty() {
                let shared = prev_group.is_some() && prev_group == col.group;
                spaced.push(CollapsedColumnInfo {
                    node: None,
                    group: if shared { col.group } else { None },
                    collapsed: false,
                });
            }
            prev_group = col.group;
            spaced.push(col);
        }
        columns = spaced;
    }
    columns
        .into_iter()
        .map(|col| (col.node, col.group))
        .collect()
}

fn nearest_dom_ancestor(doc: &Document, view: LayoutView, piece: Piece) -> Option<NodeId> {
    let mut current = view.parent(piece);
    for _ in 0..4096 {
        let id = current?;
        if let Some(node) = view.node(id) {
            if doc.primary_styles(node).is_some() {
                return Some(node);
            }
        }
        current = view.parent(id);
    }
    None
}

/// Whether an anonymous fragment sits under a DOM ancestor using collapsed borders.
pub fn anonymous_fragment_has_collapsed_dom_ancestor(
    doc: &Document,
    view: LayoutView,
    piece: Piece,
) -> bool {
    nearest_dom_ancestor(doc, view, piece).is_some_and(|node| {
        doc.primary_styles(node).is_some_and(|cv| {
            matches!(
                cv.get_inherited_table().border_collapse,
                BorderCollapse::Collapse
            )
        })
    })
}

fn is_table_internal_display(display: Display) -> bool {
    matches!(
        display,
        Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableRow
            | Display::TableCell
            | Display::TableColumn
            | Display::TableColumnGroup
    )
}

/// Whether `piece` is the anonymous table fragment that roots a collapsed grid.
pub fn is_anonymous_collapsed_table_root(doc: &Document, view: LayoutView, piece: Piece) -> bool {
    if view.node(piece).is_some() {
        return false;
    }
    let box_id = view.box_id(piece);
    let grid_child = view
        .parent(piece)
        .is_some_and(|parent| view.node(parent).is_none() && view.box_id(parent) == box_id);
    if grid_child || !anonymous_fragment_has_collapsed_dom_ancestor(doc, view, piece) {
        return false;
    }
    view.children(piece).any(|child| {
        if view.node(child).is_none() && view.box_id(child) == box_id {
            return true;
        }
        view.node(child)
            .and_then(|node| doc.primary_styles(node))
            .is_some_and(|cv| is_table_internal_display(*cv.get_box().get_display()))
    })
}

fn collapsed_table_ancestor(doc: &Document, node: NodeId) -> Option<NodeId> {
    let mut current = doc.links(node).and_then(|links| links.parent);
    for _ in 0..4096 {
        let id = current?;
        if let Some(cv) = doc.primary_styles(id) {
            let display = *cv.get_box().get_display();
            if matches!(display, Display::Table | Display::InlineTable)
                && matches!(
                    cv.get_inherited_table().border_collapse,
                    BorderCollapse::Collapse
                )
            {
                return Some(id);
            }
        }
        current = doc.links(id).and_then(|links| links.parent);
    }
    None
}

/// Every cell of the table asks for this, so it goes backwards from the end and stops at the first.
fn last_visible_table_cell(doc: &Document, table: NodeId) -> Option<NodeId> {
    let mut current = doc.last_child(table)?;
    loop {
        let mut inside = None;
        if let Some(cv) = doc.primary_styles(current) {
            match *cv.get_box().get_display() {
                Display::TableCell => {
                    if matches!(cv.get_inherited_box().visibility, Visibility::Visible) {
                        return Some(current);
                    }
                }
                Display::None => {}
                _ => inside = doc.last_child(current),
            }
        }
        current = match inside {
            Some(child) => child,
            None => loop {
                if let Some(previous) = doc.prev_sibling(current) {
                    break previous;
                }
                current = doc.links(current)?.parent?;
                if current == table {
                    return None;
                }
            },
        };
    }
}

fn table_grid_fragment(view: LayoutView, table: Piece) -> (Piece, PhysicalPoint) {
    let Some(box_id) = view.box_id(table) else {
        return (table, PhysicalPoint::default());
    };
    for child in view.children(table) {
        if view.node(child).is_none() && view.box_id(child) == Some(box_id) {
            let Some(Rounded(rect)) = view.border_box(child) else {
                continue;
            };
            return (
                child,
                PhysicalPoint {
                    x: rect.x,
                    y: rect.y,
                },
            );
        }
    }
    (table, PhysicalPoint::default())
}

fn collapsed_cell_grid(
    view: LayoutView,
    cell: Piece,
    table_node: NodeId,
    cell_origin: PhysicalPoint,
) -> Option<(Piece, PhysicalPoint)> {
    let mut current = cell;
    let mut offset = PhysicalPoint::default();
    for _ in 0..4096 {
        let Rounded(rect) = view.border_box(current)?;
        if view.node(current) == Some(table_node) {
            let (grid, grid_offset) = table_grid_fragment(view, current);
            return Some((
                grid,
                PhysicalPoint {
                    x: cell_origin.x - offset.x + grid_offset.x,
                    y: cell_origin.y - offset.y + grid_offset.y,
                },
            ));
        }
        offset.x += rect.x;
        offset.y += rect.y;
        current = view.parent(current)?;
    }
    None
}

fn named_collapsed_table_grid(
    doc: &Document,
    view: LayoutView,
    node: NodeId,
    grid: Piece,
    grid_origin: PhysicalPoint,
) -> Option<(NodeId, Piece, PhysicalPoint)> {
    let style_cv = doc.primary_styles(node)?;
    let is_cell = matches!(*style_cv.get_box().get_display(), Display::TableCell);
    if !is_cell {
        if last_visible_table_cell(doc, node).is_some() {
            return None;
        }
        return Some((node, grid, grid_origin));
    }
    let table = collapsed_table_ancestor(doc, node)?;
    if last_visible_table_cell(doc, table) != Some(node) {
        return None;
    }
    let (grid, grid_origin) = collapsed_cell_grid(view, grid, table, grid_origin)?;
    Some((table, grid, grid_origin))
}

#[derive(Default)]
struct TableBorderScratch {
    xs: Vec<f32>,
    ys: Vec<f32>,
    mapped: Vec<CollapsedMappedCell>,
    row_nodes: Vec<Option<NodeId>>,
    row_groups: Vec<Option<NodeId>>,
    h: Vec<CollapsedCandidate>,
    v: Vec<CollapsedCandidate>,
    cells: Vec<CollapsedPaintCell>,
}

thread_local! {
    static TABLE_BORDER_SCRATCH: RefCell<TableBorderScratch> =
        RefCell::new(TableBorderScratch::default());
}

/// Resolve and paint all collapsed border edges for one table grid.
pub fn paint_collapsed_table_borders<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    view: LayoutView,
    table_node: Option<NodeId>,
    grid: Piece,
    grid_origin: PhysicalPoint,
    clip: PhysicalRect,
) {
    let (table_node, grid, grid_origin) = if let Some(node) = table_node {
        let Some((table, grid, grid_origin)) =
            named_collapsed_table_grid(doc, view, node, grid, grid_origin)
        else {
            return;
        };
        (Some(table), grid, grid_origin)
    } else {
        (None, grid, grid_origin)
    };
    let (rtl, table_edges, columns) = match table_node {
        Some(table) => {
            let Some(table_cv) = doc.primary_styles(table) else {
                return;
            };
            let collapse = table_cv.get_inherited_table().border_collapse;
            if !matches!(collapse, BorderCollapse::Collapse) {
                return;
            }
            let rtl = matches!(
                *table_cv.get_inherited_box().get_direction(),
                DirectionProperty::Rtl
            );
            (
                rtl,
                border_edges_from_cv(&*table_cv),
                collect_collapsed_columns(doc, table),
            )
        }
        None => {
            let dom_node = nearest_dom_ancestor(doc, view, grid);
            let rtl = dom_node
                .and_then(|node| doc.primary_styles(node))
                .is_some_and(|cv| {
                    matches!(
                        *cv.get_inherited_box().get_direction(),
                        DirectionProperty::Rtl
                    )
                });
            let columns =
                dom_node.map_or_else(Vec::new, |node| collect_collapsed_columns(doc, node));
            (rtl, [CollapsedEdge::EMPTY; 4], columns)
        }
    };
    let mut columns = columns;
    if rtl {
        columns.reverse();
    }
    let mut scratch = TABLE_BORDER_SCRATCH.with(|slot| std::mem::take(&mut *slot.borrow_mut()));
    let TableBorderScratch {
        xs,
        ys,
        cells,
        mapped,
        row_nodes,
        row_groups,
        h,
        v,
    } = &mut scratch;
    xs.clear();
    ys.clear();
    collect_collapsed_cells(doc, view, grid, |cell| {
        xs.push(cell.rect.x);
        xs.push(cell.rect.x + cell.rect.width);
        ys.push(cell.rect.y);
        ys.push(cell.rect.y + cell.rect.height);
    });
    sorted_unique(xs);
    sorted_unique(ys);
    if xs.len() < 2 || ys.len() < 2 {
        return;
    }
    let cols = xs.len() - 1;
    let rows = ys.len() - 1;
    if (rows + 1) * cols + rows * (cols + 1) > 100_000 {
        return;
    }
    let xs: &[f32] = xs;
    let ys: &[f32] = ys;
    let band_top = clip.y - grid_origin.y;
    let band_bottom = band_top + clip.height;
    let (mut first, mut end) = (
        ys[1..].partition_point(|&y| y <= band_top),
        ys[..rows].partition_point(|&y| y < band_bottom),
    );
    if first >= end {
        if band_bottom <= ys[0] {
            first = 0;
            end = 1;
        } else if band_top >= ys[rows] {
            first = rows - 1;
            end = rows;
        } else {
            return;
        }
    }
    let row_start = first.saturating_sub(1);
    let row_end = (end + 1).min(rows);
    let y_min = ys[row_start.saturating_sub(1)];
    let y_max = ys[(row_end + 1).min(rows)];
    cells.clear();
    collect_collapsed_cells(doc, view, grid, |cell| {
        if cell.rect.y < y_max && cell.rect.y + cell.rect.height > y_min {
            cells.push(cell);
        }
    });
    mapped.clear();
    row_nodes.clear();
    row_nodes.resize(rows, None);
    row_groups.clear();
    row_groups.resize(rows, None);
    for cell in cells.iter() {
        let Some(c0) = boundary_index(xs, cell.rect.x) else {
            continue;
        };
        let Some(c1) = boundary_index(xs, cell.rect.x + cell.rect.width) else {
            continue;
        };
        let Some(r0) = boundary_index(ys, cell.rect.y) else {
            continue;
        };
        let Some(r1) = boundary_index(ys, cell.rect.y + cell.rect.height) else {
            continue;
        };
        if c0 >= c1 || r0 >= r1 {
            continue;
        }
        if row_nodes[r0].is_none() {
            row_nodes[r0] = cell.row_node;
            row_groups[r0] = cell.group_node;
        }
        if r1 <= row_start || r0 >= row_end {
            continue;
        }
        let edges = cell
            .node
            .and_then(|node| doc.primary_styles(node))
            .map_or([CollapsedEdge::EMPTY; 4], |cv| border_edges_from_cv(&cv));
        mapped.push(CollapsedMappedCell {
            r0,
            r1,
            c0,
            c1,
            edges,
        });
    }
    if mapped.is_empty() {
        return;
    }
    let band_rows = row_end - row_start;
    h.clear();
    h.resize((band_rows + 1) * cols, EMPTY_COLLAPSED_CANDIDATE);
    v.clear();
    v.resize(band_rows * (cols + 1), EMPTY_COLLAPSED_CANDIDATE);
    let mut grid = CollapsedOffer {
        h: h.as_mut_slice(),
        v: v.as_mut_slice(),
        cols,
        rows,
        rtl,
        row_start,
        row_end,
    };
    grid.box_edges(0, cols, 0, &table_edges);
    for c in 0..cols {
        offer_collapsed_column_edges(doc, &mut grid, c, &columns);
    }
    let row_nodes: &[Option<NodeId>] = row_nodes;
    let row_groups: &[Option<NodeId>] = row_groups;
    for r in row_start..row_end {
        offer_collapsed_row_edges(doc, &mut grid, r, row_nodes, row_groups);
    }
    for cell in mapped.iter() {
        offer_collapsed_cell_edges(&mut grid, cell);
    }
    drop(grid);
    if let Some(node) = table_node {
        sink.begin_part(node, crate::PaintPartKind::TableBorder);
    }
    paint_collapsed_edges(
        sink,
        h.as_slice(),
        v.as_slice(),
        xs,
        ys,
        grid_origin,
        cols,
        rows,
        rtl,
        row_start,
        row_end,
    );
    if table_node.is_some() {
        sink.end_part();
    }
    TABLE_BORDER_SCRATCH.with(|slot| *slot.borrow_mut() = scratch);
}
