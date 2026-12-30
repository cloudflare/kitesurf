// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Corner-radius helpers shared by Stylo and Sand style extraction.

use wave_layout::geometry::{PhysicalEdges, PhysicalRect};

use crate::borders_shadows::CornerRadius;
use crate::ClipShape;

pub(crate) fn inset_radii(
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
    padding: PhysicalEdges,
    include_padding: bool,
) -> [CornerRadius; 4] {
    let tl = CornerRadius::new(
        radii[0].rx - border.left - if include_padding { padding.left } else { 0.0 },
        radii[0].ry - border.top - if include_padding { padding.top } else { 0.0 },
    );
    let tr = CornerRadius::new(
        radii[1].rx - border.right - if include_padding { padding.right } else { 0.0 },
        radii[1].ry - border.top - if include_padding { padding.top } else { 0.0 },
    );
    let br = CornerRadius::new(
        radii[2].rx - border.right - if include_padding { padding.right } else { 0.0 },
        radii[2].ry - border.bottom - if include_padding { padding.bottom } else { 0.0 },
    );
    let bl = CornerRadius::new(
        radii[3].rx - border.left - if include_padding { padding.left } else { 0.0 },
        radii[3].ry - border.bottom - if include_padding { padding.bottom } else { 0.0 },
    );
    [tl, tr, br, bl].map(|r| CornerRadius::new(r.rx.max(0.0), r.ry.max(0.0)))
}

pub(crate) fn rounded_clip_shape(rect: PhysicalRect, radii: [CornerRadius; 4]) -> ClipShape {
    if radii.iter().all(|r| r.is_zero()) {
        return ClipShape::Rect(rect);
    }
    if radii.iter().all(|r| (r.rx - r.ry).abs() <= f32::EPSILON) {
        return ClipShape::RoundedRect {
            rect,
            radii: radii.map(|r| r.rx.max(0.0)),
        };
    }
    ClipShape::RoundedRectElliptical { rect, radii }
}

/// Padding-box elliptical radii from already-resolved border radii and widths.
pub fn padding_clip_elliptical_radii_from(
    radii: [CornerRadius; 4],
    border: PhysicalEdges,
) -> [CornerRadius; 4] {
    if radii.iter().all(|r| r.is_zero()) {
        return radii;
    }
    inset_radii(radii, border, PhysicalEdges::default(), false)
}
