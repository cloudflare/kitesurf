// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! List marker and content image layers painted for a box.
use sand::selectors::PseudoElement as SandPseudo;
use wave_dom::{Document, NodeId};
use wave_layout::geometry::{PhysicalPoint, PhysicalRect, PhysicalSize};

use crate::backgrounds_text;
use crate::sand_style;
use crate::sink::{ClipShape, PaintResourceProvider};

/// The image `frag` draws if it is the image box of a list marker. The item names the image, but
/// `currentColor` in a gradient is the color of the marker, which a `::marker` rule can change.
pub(super) fn marker_image_layer(
    doc: &Document,
    node: Option<NodeId>,
    box_id: wave_layout::BoxId,
    rect: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<backgrounds_text::BackgroundLayer> {
    if node.is_some() {
        return None;
    }
    let source = resources?.pseudo_box(box_id)?;
    if !source.pseudo.is_marker() {
        return None;
    }
    let item = doc.style_id(source.origin)?;
    let marker = doc
        .pseudo_id(source.origin, SandPseudo::Marker)
        .map(|probed| probed.style);
    let styles = doc.styles();
    sand_style::backgrounds::extract_marker_image_layer(
        &styles.pool,
        marker.unwrap_or(item),
        item,
        source.origin,
        rect,
        resources,
    )
}

/// The picture of a `content: url()` box, which fills its own replaced box.
pub(super) fn content_image_layer(
    box_id: wave_layout::BoxId,
    rect: PhysicalRect,
    resources: Option<&dyn PaintResourceProvider>,
) -> Option<backgrounds_text::BackgroundLayer> {
    let (image_hash, _, _) = resources?.content_image(box_id)?;
    if rect.width <= 0.0 || rect.height <= 0.0 {
        return None;
    }
    Some(backgrounds_text::BackgroundLayer::TiledImage {
        image_hash,
        tile_size: PhysicalSize {
            width: rect.width,
            height: rect.height,
        },
        tile_position: PhysicalPoint {
            x: rect.x,
            y: rect.y,
        },
        repeat_x: false,
        repeat_y: false,
        clip: Some(ClipShape::Rect(rect)),
    })
}
