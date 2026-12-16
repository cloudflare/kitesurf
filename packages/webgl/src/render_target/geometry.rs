// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::state::Rect;

/// Bounding top-down pixel rect of a GL rect, clamped to `width` x `height`.
pub(crate) fn dst_topdown_region(width: u32, height: u32, gl_rect: [i32; 4]) -> Rect {
    let gx0 = gl_rect[0] as i64;
    let gx1 = gx0 + gl_rect[2] as i64;
    let gy0 = gl_rect[1] as i64;
    let gy1 = gy0 + gl_rect[3] as i64;
    let (gx0, gx1) = (gx0.min(gx1), gx0.max(gx1));
    let (gy0, gy1) = (gy0.min(gy1), gy0.max(gy1));
    let x0 = gx0.clamp(0, width as i64);
    let x1 = gx1.clamp(0, width as i64);
    let y0 = (height as i64 - gy1).clamp(0, height as i64);
    let y1 = (height as i64 - gy0).clamp(0, height as i64);
    Rect {
        x: x0 as i32,
        y: y0 as i32,
        w: (x1 - x0).max(0) as i32,
        h: (y1 - y0).max(0) as i32,
    }
}

/// True when `rect` covers the whole `width` x `height` plane.
pub(super) fn is_full_rect(width: u32, height: u32, rect: Rect) -> bool {
    rect.x == 0 && rect.y == 0 && rect.w == width as i32 && rect.h == height as i32
}

/// True when `rect` is non-empty and lies fully inside the `width` x `height` plane.
pub(super) fn rect_fits_plane(width: u32, height: u32, rect: Rect) -> bool {
    let x0 = i64::from(rect.x);
    let y0 = i64::from(rect.y);
    !rect.is_empty()
        && x0 >= 0
        && y0 >= 0
        && x0 + i64::from(rect.w) <= i64::from(width)
        && y0 + i64::from(rect.h) <= i64::from(height)
}

/// True when a bottom-left GL rect is non-empty and lies fully inside the plane.
pub(super) fn rect_in_bounds(width: u32, height: u32, gl_rect: [i32; 4]) -> bool {
    let x = i64::from(gl_rect[0]);
    let y = i64::from(gl_rect[1]);
    let w = i64::from(gl_rect[2]);
    let h = i64::from(gl_rect[3]);
    w > 0 && h > 0 && x >= 0 && y >= 0 && x + w <= i64::from(width) && y + h <= i64::from(height)
}

/// Contiguous element range of one top-down plane row inside `rect`.
pub(super) fn row_span(width: u32, rect: Rect, y: i32, channels: usize) -> (usize, usize) {
    let start = (y as usize * width as usize + rect.x as usize) * channels;
    (start, start + rect.w as usize * channels)
}
