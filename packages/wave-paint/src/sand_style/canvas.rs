// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use sand::cascade::DocumentStyles;
use sand::computed::{LengthPctAuto, StyleId, StylePool};
use wave_dom::{Document, NodeId};
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect};
use wave_layout::view::{LayoutView, Rounded};

use super::{backgrounds, borders};
use crate::backgrounds_text::BackgroundLayer;
use crate::borders_shadows::CornerRadius;
use crate::geometry::shift_rect;
use crate::sink::PaintResourceProvider;

#[derive(Default)]
pub(crate) struct CanvasPosition {
    pub(crate) border_rect: PhysicalRect,
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
}

fn inset_rect(rect: PhysicalRect, edges: PhysicalEdges) -> PhysicalRect {
    PhysicalRect {
        x: rect.x + edges.left,
        y: rect.y + edges.top,
        width: (rect.width - edges.left - edges.right).max(0.0),
        height: (rect.height - edges.top - edges.bottom).max(0.0),
    }
}

pub fn canvas_axis_size(
    pool: &StylePool,
    style: StyleId,
    viewport: f32,
    layout: f32,
    horizontal: bool,
) -> f32 {
    let box_ = pool.get(style);
    let value = if horizontal { box_.width } else { box_.height };
    let basis = viewport.max(0.0);
    let resolved = match value {
        LengthPctAuto::Px(px) => px,
        LengthPctAuto::Pct(pct) => basis * pct / 100.0,
        LengthPctAuto::Calc { px, pct } => px + basis * pct / 100.0,
        LengthPctAuto::Expr(id) => pool.resolve_calc_expr(id, basis),
        _ => return layout,
    };
    if resolved.is_finite() {
        resolved.max(0.0)
    } else {
        layout
    }
}

fn canvas_position_box(
    styles: &DocumentStyles,
    view: LayoutView,
    html: NodeId,
    viewport_clip: PhysicalRect,
    root_scroll: PhysicalPoint,
) -> Option<CanvasPosition> {
    let html_piece = view.own_pieces(html).next()?;
    let Rounded(html_border) = view.border_box(html_piece)?;
    let root_piece = view.root_piece();
    let root_rect = root_piece
        .and_then(|root| view.border_box(root))
        .map_or((0.0, 0.0), |Rounded(root)| (root.x, root.y));
    let (dx, dy) = if Some(html_piece) == root_piece {
        (0.0, 0.0)
    } else {
        (html_border.x, html_border.y)
    };
    let origin = PhysicalPoint {
        x: root_rect.0 - root_scroll.x + dx,
        y: root_rect.1 - root_scroll.y + dy,
    };
    let pool = &styles.pool;
    let style = styles.style_for(html.index() as usize);
    let width = canvas_axis_size(pool, style, viewport_clip.width, html_border.width, true);
    let height = canvas_axis_size(pool, style, viewport_clip.height, html_border.height, false);
    let edges = view.edges(html_piece)?;
    let border_rect = PhysicalRect {
        x: origin.x,
        y: origin.y,
        width,
        height,
    }
    .pixel_snapped();
    Some(CanvasPosition {
        border_rect,
        radii: borders::border_radii(pool, style, border_rect),
        border: edges.border,
        padding: edges.padding,
    })
}

pub(crate) fn canvas_layers_for(
    styles: &DocumentStyles,
    node: NodeId,
    position: &CanvasPosition,
    viewport_clip: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<Vec<BackgroundLayer>> {
    let pool = &styles.pool;
    let style = styles.style_for(node.index() as usize);
    if !backgrounds::has_background(pool, style) {
        return None;
    }
    let padding_rect = inset_rect(position.border_rect, position.border);
    let content_rect = inset_rect(padding_rect, position.padding);
    let mut layers = backgrounds::extract_background_layers_with_viewport(
        pool,
        style,
        Some(node),
        position.border_rect,
        padding_rect,
        content_rect,
        position.radii,
        position.border,
        position.padding,
        resources,
        Some(viewport_clip),
    );
    for layer in &mut layers {
        match layer {
            BackgroundLayer::Solid { clip, .. }
            | BackgroundLayer::LinearGradient { clip, .. }
            | BackgroundLayer::RadialGradient { clip, .. }
            | BackgroundLayer::ConicGradient { clip, .. }
            | BackgroundLayer::TiledImage { clip, .. } => *clip = None,
        }
    }
    Some(layers)
}

pub fn canvas_background(
    styles: &DocumentStyles,
    doc: &Document,
    view: LayoutView,
    viewport_clip: PhysicalRect,
    root_scroll: PhysicalPoint,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<(NodeId, Vec<BackgroundLayer>)> {
    let html = crate::canvas::element_child(doc, doc.root(), "html")?;
    let body = crate::canvas::element_child(doc, html, "body");
    let has_background = |node: NodeId| {
        backgrounds::has_background(&styles.pool, styles.style_for(node.index() as usize))
    };
    if !has_background(html) && !body.is_some_and(has_background) {
        return None;
    }
    let fallback = shift_rect(viewport_clip, -root_scroll.x, -root_scroll.y);
    let position = canvas_position_box(styles, view, html, viewport_clip, root_scroll).unwrap_or(
        CanvasPosition {
            border_rect: fallback,
            ..Default::default()
        },
    );
    if let Some(layers) = canvas_layers_for(styles, html, &position, viewport_clip, resources) {
        return Some((html, layers));
    }
    let body = body?;
    let layers = canvas_layers_for(styles, body, &position, viewport_clip, resources)?;
    Some((body, layers))
}

#[cfg(test)]
mod tests;
