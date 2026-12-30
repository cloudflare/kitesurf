// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Sand readers for the SVG snapshot that have no twin in wave-paint.

use sand::values::color::{ColorSpace, SpecifiedColor};
use wave_dom::{Document, NodeId};

/// The computed font size of `node`, which `em` and, on the root, `rem` lengths refer to.
/// Font sizes that only usvg reads, such as those of the attribute, do not count here.
pub(crate) fn computed_font_size(doc: &Document, node: NodeId) -> f32 {
    let Some(style) = doc.style_id(node) else {
        return 16.0;
    };
    let styles = doc.styles();
    let pool = &styles.pool;
    let size = pool.get(style).font_size;
    let zoom = pool.effective_zoom(style);
    let size = if zoom == 1.0 { size } else { size / zoom };
    if size.is_finite() && size > 0.0 {
        size
    } else {
        16.0
    }
}

/// Parse a CSS color function attribute value into an `rgb()`/`rgba()` attribute.
pub(crate) fn parse_css_color(value: &str) -> Option<String> {
    let SpecifiedColor::Absolute(color) =
        wave_paint::sand_style::host_paint::parse_computed_color(value)?
    else {
        return None;
    };
    let srgb = color.convert(ColorSpace::Srgb);
    let to_u8 = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    let [r, g, b] = srgb.components.map(to_u8);
    let alpha = if srgb.alpha.is_nan() {
        1.0
    } else {
        srgb.alpha.clamp(0.0, 1.0)
    };
    if alpha >= 1.0 {
        Some(format!("rgb({r},{g},{b})"))
    } else {
        Some(format!("rgba({r},{g},{b},{alpha})"))
    }
}
