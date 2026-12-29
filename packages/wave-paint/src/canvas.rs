// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Canvas background position and layer extraction for the root element.
use wave_dom::{Document, NodeId};
use wave_layout::geometry::{PhysicalEdges, PhysicalPoint, PhysicalRect};
use wave_layout::view::{LayoutView, Rounded};

use crate::backgrounds_text;
use crate::borders_shadows;
use crate::geometry::shift_rect;
use crate::sink::PaintResourceProvider;
use crate::style_extract;

pub(super) fn element_child(doc: &Document, parent: NodeId, name: &str) -> Option<NodeId> {
    let mut child = doc.links(parent).and_then(|links| links.first_child());
    while let Some(id) = child {
        if let Some(el) = doc.element(id) {
            let local: &str = doc.tag_name(el);
            if el.ns().is_html() && local.eq_ignore_ascii_case(name) {
                return Some(id);
            }
        }
        child = doc.links(id).and_then(|links| links.next_sibling);
    }
    None
}

fn clear_layer_clip(layer: &mut backgrounds_text::BackgroundLayer) {
    match layer {
        backgrounds_text::BackgroundLayer::Solid { clip, .. }
        | backgrounds_text::BackgroundLayer::LinearGradient { clip, .. }
        | backgrounds_text::BackgroundLayer::RadialGradient { clip, .. }
        | backgrounds_text::BackgroundLayer::ConicGradient { clip, .. }
        | backgrounds_text::BackgroundLayer::TiledImage { clip, .. } => *clip = None,
    }
}

pub(super) struct CanvasPositionBox {
    pub(super) border_rect: PhysicalRect,
    padding_rect: PhysicalRect,
    content_rect: PhysicalRect,
    radii: [borders_shadows::CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
}

pub(super) fn canvas_position_box(
    doc: &Document,
    view: LayoutView,
    html: NodeId,
    viewport_clip: PhysicalRect,
    root_scroll: PhysicalPoint,
) -> CanvasPositionBox {
    let fallback = shift_rect(viewport_clip, -root_scroll.x, -root_scroll.y);
    let empty = |rect: PhysicalRect| CanvasPositionBox {
        border_rect: rect,
        padding_rect: rect,
        content_rect: rect,
        radii: [borders_shadows::CornerRadius::ZERO; 4],
        border: PhysicalEdges::default(),
        padding: PhysicalEdges::default(),
    };
    let Some(html_piece) = view.own_pieces(html).next() else {
        return empty(fallback);
    };
    let Some(Rounded(html_border)) = view.border_box(html_piece) else {
        return empty(fallback);
    };
    let root_piece = view.root_piece();
    let root_rect = root_piece
        .and_then(|root| view.border_box(root))
        .map_or((0.0, 0.0), |Rounded(root)| (root.x, root.y));
    let origin = if Some(html_piece) == root_piece {
        PhysicalPoint {
            x: root_rect.0 - root_scroll.x,
            y: root_rect.1 - root_scroll.y,
        }
    } else {
        PhysicalPoint {
            x: root_rect.0 - root_scroll.x + html_border.x,
            y: root_rect.1 - root_scroll.y + html_border.y,
        }
    };
    let width = canvas_axis_size(doc, html, viewport_clip.width, html_border.width, true);
    let height = canvas_axis_size(doc, html, viewport_clip.height, html_border.height, false);
    let Some(edges) = view.edges(html_piece) else {
        return empty(fallback);
    };
    let (border, padding) = (edges.border, edges.padding);
    let border_rect = PhysicalRect {
        x: origin.x,
        y: origin.y,
        width,
        height,
    }
    .pixel_snapped();
    let padding_rect = PhysicalRect {
        x: border_rect.x + border.left,
        y: border_rect.y + border.top,
        width: (border_rect.width - border.left - border.right).max(0.0),
        height: (border_rect.height - border.top - border.bottom).max(0.0),
    };
    let content_rect = PhysicalRect {
        x: padding_rect.x + padding.left,
        y: padding_rect.y + padding.top,
        width: (padding_rect.width - padding.left - padding.right).max(0.0),
        height: (padding_rect.height - padding.top - padding.bottom).max(0.0),
    };
    let radii = doc
        .with_computed_style(html, |cv| style_extract::border_radii(cv, border_rect))
        .unwrap_or([borders_shadows::CornerRadius::ZERO; 4]);
    CanvasPositionBox {
        border_rect,
        padding_rect,
        content_rect,
        radii,
        border,
        padding,
    }
}

fn canvas_axis_size(
    doc: &Document,
    html: NodeId,
    viewport: f32,
    layout: f32,
    horizontal: bool,
) -> f32 {
    use style::values::computed::{Length, Size};
    let styled = doc
        .with_computed_style(html, |cv| {
            let position = cv.get_position();
            let size = if horizontal {
                &position.width
            } else {
                &position.height
            };
            match size {
                Size::LengthPercentage(lp) => {
                    let resolved = lp.0.resolve(Length::new(viewport.max(0.0))).px();
                    resolved.is_finite().then_some(resolved.max(0.0))
                }
                _ => None,
            }
        })
        .flatten();
    styled.unwrap_or(layout)
}

fn canvas_layers_for(
    doc: &Document,
    node: NodeId,
    position: &CanvasPositionBox,
    viewport_clip: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<Vec<backgrounds_text::BackgroundLayer>> {
    doc.with_computed_style(node, |cv| {
        if !style_extract::has_background(cv) {
            return None;
        }
        let mut layers = style_extract::extract_background_layers_with_viewport(
            cv,
            Some(node),
            position.border_rect,
            position.padding_rect,
            position.content_rect,
            position.radii,
            position.border,
            position.padding,
            resources,
            Some(viewport_clip),
        );
        for layer in &mut layers {
            clear_layer_clip(layer);
        }
        Some(layers)
    })
    .flatten()
}

pub(super) fn canvas_background(
    doc: &Document,
    view: LayoutView,
    viewport_clip: PhysicalRect,
    root_scroll: PhysicalPoint,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<(NodeId, Vec<backgrounds_text::BackgroundLayer>)> {
    let html = element_child(doc, doc.root(), "html")?;
    let body = element_child(doc, html, "body");
    let has_background = |node: NodeId| {
        doc.with_computed_style(node, style_extract::has_background)
            .unwrap_or(false)
    };
    if !has_background(html) && !body.is_some_and(has_background) {
        return None;
    }
    let position = canvas_position_box(doc, view, html, viewport_clip, root_scroll);
    if let Some(layers) = canvas_layers_for(doc, html, &position, viewport_clip, resources) {
        return Some((html, layers));
    }
    let body = body?;
    let layers = canvas_layers_for(doc, body, &position, viewport_clip, resources)?;
    Some((body, layers))
}
