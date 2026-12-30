// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Border specification helpers shared by Stylo and Sand style extraction.

use wave_layout::geometry::PhysicalEdges;

use crate::borders_shadows::{BorderSpec, BorderStyleKind, CornerRadius, CornerShape};
use crate::Rgba8;

pub(crate) fn border_widths_visible(widths: PhysicalEdges) -> bool {
    widths.top > 0.0 || widths.right > 0.0 || widths.bottom > 0.0 || widths.left > 0.0
}

pub(crate) fn empty_border_spec(widths: PhysicalEdges) -> BorderSpec {
    BorderSpec {
        widths,
        colors: [Rgba8::TRANSPARENT; 4],
        styles: [BorderStyleKind::None; 4],
        radii: [CornerRadius::ZERO; 4],
        corner_shapes: [CornerShape::Round; 4],
    }
}

pub(crate) fn corner_shape_from_k(k: f32) -> CornerShape {
    if k.is_nan() || k == 1.0 {
        CornerShape::Round
    } else if k == 0.0 {
        CornerShape::Bevel
    } else if k == -1.0 {
        CornerShape::Scoop
    } else if k == f32::INFINITY {
        CornerShape::Square
    } else if k == f32::NEG_INFINITY {
        CornerShape::Notch
    } else {
        CornerShape::Superellipse(k)
    }
}

/// Extracted CSS outline properties.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OutlineSpec {
    pub width: f32,
    pub offset: f32,
    pub style: BorderStyleKind,
    pub color: Rgba8,
}
