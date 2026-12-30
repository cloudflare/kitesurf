// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! The painted box and legend gap of an HTML `<fieldset>` with a rendered `<legend>`.

use sand::computed::{FloatSide, PositionKind};
use wave_dom::{Document, NodeId};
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
    if !html_named(doc, view.node(piece)?, "fieldset") {
        return None;
    }
    let legend = view.children(piece).find_map(|child| {
        let legend_node = view.node(child)?;
        if !html_named(doc, legend_node, "legend") {
            return None;
        }
        let in_flow = doc.style_id(legend_node).is_none_or(|style| {
            let styles = doc.styles();
            let box_ = styles.pool.get(style);
            !matches!(box_.position, PositionKind::Absolute | PositionKind::Fixed)
                && box_.float == FloatSide::None
        });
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

fn html_named(doc: &Document, node: NodeId, name: &str) -> bool {
    doc.element(node)
        .is_some_and(|el| el.ns().is_html() && &**doc.tag_name(el) == name)
}
