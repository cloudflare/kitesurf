// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Small rectangle, radius and hash helpers shared by the paint features.
use std::hash::{Hash, Hasher};

use wave_layout::geometry::{PhysicalPoint, PhysicalRect};

use crate::borders_shadows;

/// A rectangle from its origin and size.
pub(crate) fn rect(x: f32, y: f32, width: f32, height: f32) -> PhysicalRect {
    PhysicalRect {
        x,
        y,
        width,
        height,
    }
}

pub(crate) fn shift_rect(rect: PhysicalRect, dx: f32, dy: f32) -> PhysicalRect {
    PhysicalRect {
        x: rect.x + dx,
        y: rect.y + dy,
        width: rect.width,
        height: rect.height,
    }
}

pub(crate) fn elliptical_radii_xy(radii: [borders_shadows::CornerRadius; 4]) -> [f32; 8] {
    let mut xy = [0.0_f32; 8];
    for (index, radius) in radii.iter().enumerate() {
        xy[index * 2] = radius.rx.max(0.0);
        xy[index * 2 + 1] = radius.ry.max(0.0);
    }
    xy
}

pub(super) fn local_to_abs(
    local: PhysicalRect,
    border_rect: PhysicalRect,
    abs_origin: PhysicalPoint,
) -> PhysicalRect {
    PhysicalRect {
        x: abs_origin.x + local.x - border_rect.x,
        y: abs_origin.y + local.y - border_rect.y,
        width: local.width,
        height: local.height,
    }
    .pixel_snapped()
}

pub(super) fn hash_str(value: &str) -> u64 {
    let mut hasher = rustc_hash::FxHasher::default();
    value.hash(&mut hasher);
    hasher.finish()
}
