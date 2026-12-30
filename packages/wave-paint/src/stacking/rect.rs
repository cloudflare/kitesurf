// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Rect union, intersection and overlap tests with a wasm SIMD fast path.
use wave_layout::geometry::PhysicalRect;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{f32x4_max, f32x4_min, v128};

/// Edge lanes `(x, y, x + width, y + height)` of one rect, or `None` on a NaN lane, where
/// wasm `min`/`max` propagates NaN and `f32::min`/`f32::max` ignore it.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn simd_rect_edges(rect: PhysicalRect) -> Option<v128> {
    use core::arch::wasm32::{f32x4_ne, f32x4_replace_lane, f32x4_splat, i32x4_bitmask};
    let lanes = f32x4_splat(rect.x);
    let lanes = f32x4_replace_lane::<1>(lanes, rect.y);
    let lanes = f32x4_replace_lane::<2>(lanes, rect.x + rect.width);
    let lanes = f32x4_replace_lane::<3>(lanes, rect.y + rect.height);
    (i32x4_bitmask(f32x4_ne(lanes, lanes)) == 0).then_some(lanes)
}

/// Rect from `lo` lanes 0,1 and `hi` lanes 2,3, or `None` when a size is NaN, as `f32::max`
/// would zero it where wasm `max` keeps the NaN.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline]
fn rect_from_edges(lo: v128, hi: v128) -> Option<PhysicalRect> {
    use core::arch::wasm32::{
        f32x4_extract_lane, f32x4_ne, f32x4_splat, f32x4_sub, i32x4_bitmask, i32x4_shuffle,
    };
    let edges = i32x4_shuffle::<0, 1, 6, 7>(lo, hi);
    let span = f32x4_sub(i32x4_shuffle::<2, 3, 0, 0>(edges, edges), edges);
    let sizes = f32x4_max(span, f32x4_splat(0.0));
    if i32x4_bitmask(f32x4_ne(sizes, sizes)) != 0 {
        return None;
    }
    let out = i32x4_shuffle::<0, 1, 4, 5>(edges, sizes);
    Some(PhysicalRect {
        x: f32x4_extract_lane::<0>(out),
        y: f32x4_extract_lane::<1>(out),
        width: f32x4_extract_lane::<2>(out),
        height: f32x4_extract_lane::<3>(out),
    })
}

pub(crate) fn union_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some(ea), Some(eb)) = (simd_rect_edges(a), simd_rect_edges(b)) {
        if let Some(rect) = rect_from_edges(f32x4_min(ea, eb), f32x4_max(ea, eb)) {
            return rect;
        }
    }
    let x0 = a.x.min(b.x);
    let y0 = a.y.min(b.y);
    let x1 = (a.x + a.width).max(b.x + b.width);
    let y1 = (a.y + a.height).max(b.y + b.height);
    PhysicalRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0.0),
        height: (y1 - y0).max(0.0),
    }
}

pub(crate) fn intersect_rect(a: PhysicalRect, b: PhysicalRect) -> PhysicalRect {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some(ea), Some(eb)) = (simd_rect_edges(a), simd_rect_edges(b)) {
        if let Some(rect) = rect_from_edges(f32x4_max(ea, eb), f32x4_min(ea, eb)) {
            return rect;
        }
    }
    let x0 = a.x.max(b.x);
    let y0 = a.y.max(b.y);
    let x1 = (a.x + a.width).min(b.x + b.width);
    let y1 = (a.y + a.height).min(b.y + b.height);
    PhysicalRect {
        x: x0,
        y: y0,
        width: (x1 - x0).max(0.0),
        height: (y1 - y0).max(0.0),
    }
}

/// Rect intersection test: four comparisons at once on wasm SIMD, with the scalar form for a
/// host build or a NaN lane, which compares false exactly as the scalar form does.
pub(crate) fn rects_intersect(a: PhysicalRect, b: PhysicalRect) -> bool {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    if let (Some(ea), Some(eb)) = (simd_rect_edges(a), simd_rect_edges(b)) {
        use core::arch::wasm32::{f32x4_gt, f32x4_lt, i32x4_bitmask, i32x4_shuffle, v128_and};
        let lo = i32x4_shuffle::<0, 1, 6, 7>(ea, eb);
        let hi = i32x4_shuffle::<2, 3, 4, 5>(ea, eb);
        let left = f32x4_lt(lo, i32x4_shuffle::<2, 3, 0, 1>(lo, lo));
        let above = f32x4_gt(hi, i32x4_shuffle::<2, 3, 0, 1>(hi, hi));
        return i32x4_bitmask(v128_and(left, above)) & 0b11 == 0b11;
    }
    a.x < b.x + b.width && a.x + a.width > b.x && a.y < b.y + b.height && a.y + a.height > b.y
}
