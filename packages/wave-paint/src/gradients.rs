// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Gradient stop and extent helpers shared by Stylo and Sand style extraction.

use wave_layout::geometry::PhysicalRect;

use crate::{GradientStop, Rgba8};

pub(crate) fn normalize_stops(raw: Vec<(Option<f32>, Rgba8)>) -> Vec<GradientStop> {
    if raw.is_empty() {
        return Vec::new();
    }
    let mut raw = raw;
    let len = raw.len();
    if raw[0].0.is_none() {
        raw[0].0 = Some(0.0);
    }
    if raw[len - 1].0.is_none() {
        raw[len - 1].0 = Some(1.0);
    }
    let mut index = 0;
    while index < len {
        if raw[index].0.is_some() {
            index += 1;
            continue;
        }
        let start = index - 1;
        let mut end = index;
        while end < len && raw[end].0.is_none() {
            end += 1;
        }
        let start_pos = raw[start].0.unwrap_or(0.0);
        let end_pos = raw[end].0.unwrap_or(1.0);
        let count = end - start;
        for step in 1..count {
            let fraction = step as f32 / count as f32;
            raw[start + step].0 = Some(start_pos + (end_pos - start_pos) * fraction);
        }
        index = end;
    }
    let mut max = f32::NEG_INFINITY;
    raw.into_iter()
        .map(|(position, color)| {
            let raw_offset = position.unwrap_or(0.0);
            let fallback = if max.is_finite() { max } else { 0.0 };
            let candidate = if raw_offset.is_finite() {
                raw_offset
            } else {
                fallback
            };
            let offset = candidate.max(max);
            max = offset;
            GradientStop { offset, color }
        })
        .collect()
}

pub(crate) fn corner_direction_degrees(hx: f32, vy: f32, width: f32, height: f32) -> f32 {
    (hx * height)
        .atan2(-vy * width)
        .to_degrees()
        .rem_euclid(360.0)
}

/// The neutral radial ending shape, shared with the Sand style reader.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum RadialExtent {
    ClosestSide,
    FarthestSide,
    ClosestCorner,
    FarthestCorner,
}

pub(crate) fn extent_radii(
    extent: RadialExtent,
    center: [f32; 2],
    rect: PhysicalRect,
    circle: bool,
) -> [f32; 2] {
    let cx = center[0] - rect.x;
    let cy = center[1] - rect.y;
    let left = cx.max(0.0);
    let right = (rect.width - cx).max(0.0);
    let top = cy.max(0.0);
    let bottom = (rect.height - cy).max(0.0);
    let near_x = left.min(right);
    let near_y = top.min(bottom);
    let far_x = left.max(right);
    let far_y = top.max(bottom);
    let sqrt2 = std::f32::consts::SQRT_2;
    match extent {
        RadialExtent::ClosestSide => {
            if circle {
                let r = near_x.min(near_y);
                [r, r]
            } else {
                [near_x, near_y]
            }
        }
        RadialExtent::FarthestSide => {
            if circle {
                let r = far_x.max(far_y);
                [r, r]
            } else {
                [far_x, far_y]
            }
        }
        RadialExtent::ClosestCorner => {
            if circle {
                let r = near_x.hypot(near_y);
                [r, r]
            } else {
                [near_x * sqrt2, near_y * sqrt2]
            }
        }
        RadialExtent::FarthestCorner => {
            if circle {
                let r = far_x.hypot(far_y);
                [r, r]
            } else {
                [far_x * sqrt2, far_y * sqrt2]
            }
        }
    }
}

#[cfg(test)]
mod tests;
