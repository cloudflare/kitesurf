// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The painted box and legend gap of an HTML `<fieldset>` with a rendered `<legend>`.

use wave_dom::Document;
use wave_layout::geometry::PhysicalRect;
use wave_layout::view::{LayoutView, Piece, Rounded};

/// The fieldset's adjusted paint bounds and the rectangle the border skips for the legend.
pub struct FieldsetPaint {
    pub bounds: PhysicalRect,
    pub gap: PhysicalRect,
}

/// Compute the fieldset paint bounds and legend gap from its own child pieces.
pub fn fieldset_paint(
    doc: &Document,
    view: LayoutView,
    piece: Piece,
    bounds: PhysicalRect,
) -> Option<FieldsetPaint> {
    let node = view.node(piece)?;
    let el = doc.element(node)?;
    if !el.ns.is_html() || &*el.local_name != "fieldset" {
        return None;
    }
    let legend = view.children(piece).find_map(|child| {
        let legend_node = view.node(child)?;
        let legend_el = doc.element(legend_node)?;
        if !legend_el.ns.is_html() || &*legend_el.local_name != "legend" {
            return None;
        }
        let in_flow = doc
            .with_computed_style(legend_node, |cv| {
                let b = cv.get_box();
                !b.position.is_absolutely_positioned() && !b.float.is_floating()
            })
            .unwrap_or(true);
        in_flow.then_some(child)
    })?;
    let Rounded(legend_border) = view.border_box(legend)?;
    let legend_rect = PhysicalRect {
        x: bounds.x + legend_border.x,
        y: bounds.y + legend_border.y,
        width: legend_border.width,
        height: legend_border.height,
    };
    let border_top = view.edges(piece)?.border.top;
    let inset = ((legend_rect.height - border_top) * 0.5).max(0.0);
    let painted = PhysicalRect {
        x: bounds.x,
        y: bounds.y + inset,
        width: bounds.width,
        height: (bounds.height - inset).max(0.0),
    };
    let gap_top = legend_rect.y.min(painted.y);
    let gap_bottom = (legend_rect.y + legend_rect.height).max(painted.y + border_top);
    let gap = PhysicalRect {
        x: legend_rect.x,
        y: gap_top,
        width: legend_rect.width,
        height: (gap_bottom - gap_top).max(0.0),
    };
    Some(FieldsetPaint {
        bounds: painted,
        gap,
    })
}
