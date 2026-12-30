// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Table column and cell background painting and collapsed table helpers.
use wave_dom::{Document, NodeId};
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect};
use wave_layout::view::{LayoutView, Piece};

use crate::backgrounds_text;
use crate::borders_shadows;
use crate::sand_style::{backgrounds, replaced, tables};
use crate::sink::{ClipShape, PaintResourceProvider, PaintSink};
use crate::stacking;

pub(super) fn has_collapsed_table_ancestor(view: LayoutView, doc: &Document, piece: Piece) -> bool {
    let mut current = view.parent(piece);
    while let Some(piece) = current {
        if !view.contains(piece) {
            return false;
        }
        if let Some(node) = view.node(piece) {
            if let Some(style) = doc.style_id(node) {
                let styles = doc.styles();
                if tables::is_collapsed_table_style(&styles.pool, style) {
                    return true;
                }
            }
        } else if borders_shadows::anonymous_fragment_has_collapsed_dom_ancestor(doc, view, piece) {
            return true;
        }
        current = view.parent(piece);
    }
    false
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_backgrounds_clipped_to_cells<S: PaintSink>(
    sink: &mut S,
    node: Option<NodeId>,
    bounds: PhysicalRect,
    radii: [borders_shadows::CornerRadius; 4],
    viewport_clip: PhysicalRect,
    layers: &[backgrounds_text::BackgroundLayer],
    cells: impl Iterator<Item = PhysicalRect>,
    origin: PhysicalPoint,
) {
    for cell in cells {
        let clip = PhysicalRect {
            x: origin.x + cell.x,
            y: origin.y + cell.y,
            width: cell.width,
            height: cell.height,
        }
        .pixel_snapped();
        if !stacking::rects_intersect(clip, viewport_clip) {
            continue;
        }
        sink.push_clip(ClipShape::Rect(clip));
        backgrounds_text::paint_backgrounds(sink, node, bounds, radii, viewport_clip, layers);
        sink.pop_clip();
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn paint_table_column_backgrounds<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    view: LayoutView,
    table_node: NodeId,
    grid: Piece,
    grid_origin: PhysicalPoint,
    viewport_clip: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) {
    let Some(table_style) = doc.style_id(table_node) else {
        return;
    };
    let rtl = {
        let styles = doc.styles();
        replaced::is_rtl(&styles.pool, table_style)
    };
    let Some((xs, ys)) = borders_shadows::table_grid_axes(doc, view, grid) else {
        return;
    };
    let columns = borders_shadows::table_columns_for_paint(doc, table_node, rtl);
    if columns.is_empty() {
        return;
    }
    let cells = borders_shadows::table_grid_cell_rects(doc, view, grid);
    let mut index = 0usize;
    while index < columns.len() {
        let group = columns[index].1;
        let start = index;
        let mut end = index + 1;
        if group.is_some() {
            while end < columns.len() && columns[end].1 == group {
                end += 1;
            }
            let grid_end = end.min(xs.len() - 1);
            if start < grid_end {
                if let Some(group_node) = group {
                    paint_table_column_box(
                        sink,
                        doc,
                        group_node,
                        grid_origin,
                        &xs,
                        &ys,
                        &cells,
                        start,
                        grid_end,
                        viewport_clip,
                        resources,
                    );
                }
            }
            index = end;
        } else {
            index += 1;
        }
    }
    for (index, (node, _)) in columns.iter().enumerate() {
        let Some(node) = *node else {
            continue;
        };
        let grid_end = (index + 1).min(xs.len() - 1);
        if index < grid_end {
            paint_table_column_box(
                sink,
                doc,
                node,
                grid_origin,
                &xs,
                &ys,
                &cells,
                index,
                grid_end,
                viewport_clip,
                resources,
            );
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn paint_table_column_box<S: PaintSink>(
    sink: &mut S,
    doc: &Document,
    node: NodeId,
    grid_origin: PhysicalPoint,
    xs: &[f32],
    ys: &[f32],
    cells: &[PhysicalRect],
    start: usize,
    end: usize,
    viewport_clip: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) {
    let Some(style) = doc.style_id(node) else {
        return;
    };
    let bounds = PhysicalRect {
        x: grid_origin.x + xs[start],
        y: grid_origin.y + ys[0],
        width: (xs[end] - xs[start]).max(0.0),
        height: (ys[ys.len() - 1] - ys[0]).max(0.0),
    }
    .pixel_snapped();
    if bounds.width <= 0.0 || bounds.height <= 0.0 {
        return;
    }
    let radii = [borders_shadows::CornerRadius::ZERO; 4];
    let styles = doc.styles();
    let layers = backgrounds::extract_background_layers_with_viewport(
        &styles.pool,
        style,
        Some(node),
        bounds,
        bounds,
        bounds,
        radii,
        PhysicalEdges::default(),
        PhysicalEdges::default(),
        resources,
        Some(viewport_clip),
    );
    if layers.is_empty() {
        return;
    }
    let (left, right) = (xs[start], xs[end]);
    paint_backgrounds_clipped_to_cells(
        sink,
        Some(node),
        bounds,
        radii,
        viewport_clip,
        &layers,
        cells
            .iter()
            .copied()
            .filter(|cell| cell.x < right - 0.05 && cell.x + cell.width > left + 0.05),
        grid_origin,
    );
}
