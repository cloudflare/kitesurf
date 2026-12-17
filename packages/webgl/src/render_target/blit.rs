// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::geometry::{dst_topdown_region, rect_fits_plane, rect_in_bounds};
use super::lifecycle::RenderTarget;
use super::plane::{linear_to_srgb_u8, srgb_to_linear_u8, to_u8, ColorPlane};
use super::state::Rect;
use std::rc::Rc;

/// Direct linear RGBA8 byte -> sRGB RGBA8 byte LUT for the RGB channels.
#[rustfmt::skip]
const LINEAR8_TO_SRGB8: [u8; 256] = [
    0, 13, 22, 28, 34, 38, 42, 46, 50, 53, 56, 59, 61, 64, 66, 69,
    71, 73, 75, 77, 79, 81, 83, 85, 86, 88, 90, 92, 93, 95, 96, 98,
    99, 101, 102, 104, 105, 106, 108, 109, 110, 112, 113, 114, 115, 117, 118, 119,
    120, 121, 122, 124, 125, 126, 127, 128, 129, 130, 131, 132, 133, 134, 135, 136,
    137, 138, 139, 140, 141, 142, 143, 144, 145, 146, 147, 148, 148, 149, 150, 151,
    152, 153, 154, 155, 155, 156, 157, 158, 159, 159, 160, 161, 162, 163, 163, 164,
    165, 166, 167, 167, 168, 169, 170, 170, 171, 172, 173, 173, 174, 175, 175, 176,
    177, 178, 178, 179, 180, 180, 181, 182, 182, 183, 184, 185, 185, 186, 187, 187,
    188, 189, 189, 190, 190, 191, 192, 192, 193, 194, 194, 195, 196, 196, 197, 197,
    198, 199, 199, 200, 200, 201, 202, 202, 203, 203, 204, 205, 205, 206, 206, 207,
    208, 208, 209, 209, 210, 210, 211, 212, 212, 213, 213, 214, 214, 215, 215, 216,
    216, 217, 218, 218, 219, 219, 220, 220, 221, 221, 222, 222, 223, 223, 224, 224,
    225, 226, 226, 227, 227, 228, 228, 229, 229, 230, 230, 231, 231, 232, 232, 233,
    233, 234, 234, 235, 235, 236, 236, 237, 237, 238, 238, 238, 239, 239, 240, 240,
    241, 241, 242, 242, 243, 243, 244, 244, 245, 245, 246, 246, 246, 247, 247, 248,
    248, 249, 249, 250, 250, 251, 251, 251, 252, 252, 253, 253, 254, 254, 255, 255,
];

/// Direct sRGB RGBA8 byte -> linear RGBA8 byte LUT for the RGB channels.
#[rustfmt::skip]
const SRGB8_TO_LINEAR8: [u8; 256] = [
    0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 1, 1, 1, 1, 1,
    1, 1, 2, 2, 2, 2, 2, 2, 2, 2, 3, 3, 3, 3, 3, 3,
    4, 4, 4, 4, 4, 5, 5, 5, 5, 6, 6, 6, 6, 7, 7, 7,
    8, 8, 8, 8, 9, 9, 9, 10, 10, 10, 11, 11, 12, 12, 12, 13,
    13, 13, 14, 14, 15, 15, 16, 16, 17, 17, 17, 18, 18, 19, 19, 20,
    20, 21, 22, 22, 23, 23, 24, 24, 25, 25, 26, 27, 27, 28, 29, 29,
    30, 30, 31, 32, 32, 33, 34, 35, 35, 36, 37, 37, 38, 39, 40, 41,
    41, 42, 43, 44, 45, 45, 46, 47, 48, 49, 50, 51, 51, 52, 53, 54,
    55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70,
    71, 72, 73, 74, 76, 77, 78, 79, 80, 81, 82, 84, 85, 86, 87, 88,
    90, 91, 92, 93, 95, 96, 97, 99, 100, 101, 103, 104, 105, 107, 108, 109,
    111, 112, 114, 115, 116, 118, 119, 121, 122, 124, 125, 127, 128, 130, 131, 133,
    134, 136, 138, 139, 141, 142, 144, 146, 147, 149, 151, 152, 154, 156, 157, 159,
    161, 163, 164, 166, 168, 170, 171, 173, 175, 177, 179, 181, 183, 184, 186, 188,
    190, 192, 194, 196, 198, 200, 202, 204, 206, 208, 210, 212, 214, 216, 218, 220,
    222, 224, 226, 229, 231, 233, 235, 237, 239, 242, 244, 246, 248, 250, 253, 255,
];

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use crate::math::Lane4;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    f32x4_add, f32x4_mul, f32x4_splat, i16x8_add, i16x8_mul, i16x8_narrow_i32x4, i16x8_shl,
    i16x8_shuffle, i16x8_splat, i16x8_sub, i32x4, i32x4_extract_lane, i32x4_splat,
    i32x4_trunc_sat_f32x4, i8x16_shuffle, u16x8_extend_high_u8x16, u16x8_extend_low_u8x16,
    u16x8_shr, u64x2, u64x2_extract_lane, u8x16_narrow_i16x8, v128,
};

impl RenderTarget {
    /// Copies/scales `src` into this target, honoring flips, filtering and scissor.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_color_from(
        &mut self,
        src: &RenderTarget,
        src_att: usize,
        dst_att: usize,
        src_gl_rect: [i32; 4],
        dst_gl_rect: [i32; 4],
        linear: bool,
        gl_scissor: Option<Rect>,
    ) {
        if dst_gl_rect[2] == 0 || dst_gl_rect[3] == 0 {
            return;
        }
        let Some(src_plane) = src.colors.get(src_att).and_then(Option::as_ref) else {
            return;
        };
        let scissor = self.gl_scissor_to_topdown(gl_scissor);
        let region = dst_topdown_region(self.width, self.height, dst_gl_rect).intersect(scissor);
        if region.is_empty() {
            return;
        }
        let whole_dst = region.x == 0
            && region.y == 0
            && region.w == self.width as i32
            && region.h == self.height as i32;
        if dst_att == 0 && whole_dst {
            self.discard_deferred_color0_f32();
        } else {
            self.materialize_color0_f32();
        }
        self.clean.invalidate_color0();
        self.mark_frame_dirty(region);
        let dst_width = self.width;
        let dst_height = self.height;
        let src_width = src.width;
        let src_height = src.height;
        let Some(Some(dst_plane)) = self.colors.get_mut(dst_att).map(Option::as_mut) else {
            return;
        };
        let src_dims = (src_width, src_height);
        let dst_dims = (dst_width, dst_height);
        // Equal-size rects sample exact texel centres, flipped or not, so row kernels apply.
        let same_size = src_gl_rect[2] != 0
            && src_gl_rect[3] != 0
            && i64::from(src_gl_rect[2]).abs() == i64::from(dst_gl_rect[2]).abs()
            && i64::from(src_gl_rect[3]).abs() == i64::from(dst_gl_rect[3]).abs();
        let mut args = BlitArgs {
            src: src_plane,
            dst: dst_plane,
            src_dims,
            dst_dims,
            src_gl_rect,
            dst_gl_rect,
            region,
            linear,
        };
        if !linear || same_size {
            let kind: usize = match (args.src, &*args.dst) {
                (ColorPlane::Rgba8(_), ColorPlane::Rgba8(_)) => 0,
                (ColorPlane::Rgba32F(_), ColorPlane::Rgba8(_)) => 1,
                (ColorPlane::Rgba32F(_), ColorPlane::Rgba32F(_)) => 2,
                _ => 3,
            };
            if COLOR_BLIT_1TO1[kind](&mut args) {
                return;
            }
        }
        let fallback: usize = match (args.src, &*args.dst) {
            (ColorPlane::Rgba8(s), ColorPlane::Rgba8(d)) if !s.srgb && !d.srgb => {
                if linear {
                    0
                } else {
                    2
                }
            }
            (ColorPlane::Rgba8(_), ColorPlane::Rgba8(_)) => {
                if linear {
                    3
                } else {
                    2
                }
            }
            _ => 4,
        };
        if COLOR_BLIT_FALLBACK[fallback](&mut args) {
            return;
        }
        let general: usize = match (args.src, &*args.dst) {
            (ColorPlane::Rgba8(s), ColorPlane::Rgba8(d)) if !s.srgb && !d.srgb && args.linear => 1,
            _ => 4,
        };
        COLOR_BLIT_FALLBACK[general](&mut args);
    }

    /// Copies the depth plane from `src` through both GL rects, nearest-sampled and scissored.
    pub fn blit_depth_from(
        &mut self,
        src: &RenderTarget,
        src_gl_rect: [i32; 4],
        dst_gl_rect: [i32; 4],
        gl_scissor: Option<Rect>,
    ) {
        let Some(src_depth) = src.depth.as_deref() else {
            return;
        };
        let (width, height) = (self.width, self.height);
        let scissor = self.gl_scissor_to_topdown(gl_scissor);
        let Some(region) = blit_region(width, height, dst_gl_rect, scissor) else {
            return;
        };
        self.materialize_depth();
        self.clean.invalidate_depth();
        self.invalidate_hiz();
        let Some(dst_depth) = self.depth.as_mut() else {
            return;
        };
        blit_scalar_plane(
            src_depth,
            (src.width, src.height),
            dst_depth,
            (width, height),
            src_gl_rect,
            dst_gl_rect,
            region,
        );
    }

    /// Copies the stencil plane from `src` through both GL rects, nearest-sampled and scissored.
    pub fn blit_stencil_from(
        &mut self,
        src: &RenderTarget,
        src_gl_rect: [i32; 4],
        dst_gl_rect: [i32; 4],
        gl_scissor: Option<Rect>,
    ) {
        let Some(src_stencil) = src.stencil.as_deref() else {
            return;
        };
        let (width, height) = (self.width, self.height);
        let scissor = self.gl_scissor_to_topdown(gl_scissor);
        let Some(region) = blit_region(width, height, dst_gl_rect, scissor) else {
            return;
        };
        self.materialize_stencil();
        self.clean.invalidate_stencil();
        let Some(dst_stencil) = self.stencil.as_mut() else {
            return;
        };
        blit_scalar_plane(
            src_stencil,
            (src.width, src.height),
            dst_stencil,
            (width, height),
            src_gl_rect,
            dst_gl_rect,
            region,
        );
    }
}

/// Arguments shared by every color blit kernel reached through the dispatch tables.
struct BlitArgs<'a> {
    src: &'a ColorPlane,
    dst: &'a mut ColorPlane,
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
    linear: bool,
}

/// Blit-kernel dispatch: runtime-indexed tables keep wasm-opt's single-caller inliner from
/// folding the scaled and generic kernels into `blit_color_from`.
type ColorBlitFn = for<'a, 'b> fn(&'a mut BlitArgs<'b>) -> bool;

const COLOR_BLIT_1TO1: [ColorBlitFn; 4] = [
    blit_kernel_1to1_rgba8,
    blit_kernel_1to1_rgba32f_to_rgba8,
    blit_kernel_1to1_rgba32f_to_rgba32f,
    blit_kernel_none,
];

const COLOR_BLIT_FALLBACK: [ColorBlitFn; 5] = [
    blit_kernel_rgba8_linear_2x,
    blit_kernel_scaled_rgba8_linear,
    blit_kernel_scaled_rgba8_nearest,
    blit_kernel_scaled_rgba8_linear_srgb,
    blit_kernel_generic,
];

fn blit_kernel_none(_args: &mut BlitArgs<'_>) -> bool {
    false
}

fn blit_kernel_1to1_rgba8(args: &mut BlitArgs<'_>) -> bool {
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let (region, src) = (args.region, args.src);
    blit_1to1_rgba8(
        src,
        &mut *args.dst,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
    )
}

fn blit_kernel_1to1_rgba32f_to_rgba8(args: &mut BlitArgs<'_>) -> bool {
    if args.linear {
        return false;
    }
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let region = args.region;
    let ColorPlane::Rgba32F(src) = args.src else {
        return false;
    };
    let ColorPlane::Rgba8(dst) = &mut *args.dst else {
        return false;
    };
    blit_1to1_rgba32f_to_rgba8(
        src,
        &mut dst.bytes,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
        dst.srgb,
    )
}

fn blit_kernel_1to1_rgba32f_to_rgba32f(args: &mut BlitArgs<'_>) -> bool {
    if args.linear {
        return false;
    }
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let region = args.region;
    let ColorPlane::Rgba32F(src) = args.src else {
        return false;
    };
    let ColorPlane::Rgba32F(dst) = &mut *args.dst else {
        return false;
    };
    blit_1to1_rgba32f_to_rgba32f(
        src,
        Rc::make_mut(dst).as_mut_slice(),
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
    )
}

fn blit_kernel_rgba8_linear_2x(args: &mut BlitArgs<'_>) -> bool {
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let region = args.region;
    let (ColorPlane::Rgba8(src), ColorPlane::Rgba8(dst)) = (args.src, &mut *args.dst) else {
        return false;
    };
    if src.srgb || dst.srgb {
        return false;
    }
    blit_linear_2x_if_exact(
        src.as_bytes(),
        &mut dst.bytes,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
    )
}

fn blit_kernel_scaled_rgba8_linear(args: &mut BlitArgs<'_>) -> bool {
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let region = args.region;
    let (ColorPlane::Rgba8(src), ColorPlane::Rgba8(dst)) = (args.src, &mut *args.dst) else {
        return false;
    };
    if src.srgb || dst.srgb {
        return false;
    }
    blit_scaled_rgba8_linear(
        src.as_bytes(),
        &mut dst.bytes,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
    );
    true
}

fn blit_kernel_scaled_rgba8_nearest(args: &mut BlitArgs<'_>) -> bool {
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let region = args.region;
    let (ColorPlane::Rgba8(src), ColorPlane::Rgba8(dst)) = (args.src, &mut *args.dst) else {
        return false;
    };
    let lut = match (src.srgb, dst.srgb) {
        (false, true) => Some(&LINEAR8_TO_SRGB8),
        (true, false) => Some(&SRGB8_TO_LINEAR8),
        _ => None,
    };
    blit_scaled_rgba8_nearest(
        src.as_bytes(),
        &mut dst.bytes,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
        lut,
    );
    true
}

fn blit_kernel_scaled_rgba8_linear_srgb(args: &mut BlitArgs<'_>) -> bool {
    if !args.linear {
        return false;
    }
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let region = args.region;
    let (ColorPlane::Rgba8(src), ColorPlane::Rgba8(dst)) = (args.src, &mut *args.dst) else {
        return false;
    };
    if !src.srgb && !dst.srgb {
        return false;
    }
    blit_scaled_rgba8_linear_srgb(
        src.as_bytes(),
        &mut dst.bytes,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
        src.srgb,
        dst.srgb,
    );
    true
}

fn blit_kernel_generic(args: &mut BlitArgs<'_>) -> bool {
    let (src_dims, dst_dims) = (args.src_dims, args.dst_dims);
    let (src_gl_rect, dst_gl_rect) = (args.src_gl_rect, args.dst_gl_rect);
    let (region, linear, src) = (args.region, args.linear, args.src);
    blit_color_from_generic(
        src,
        &mut *args.dst,
        src_dims,
        dst_dims,
        src_gl_rect,
        dst_gl_rect,
        region,
        linear,
    );
    true
}

/// Exact 1:1 mapping between equal-sized rects, including flipped axes.
struct Blit1To1 {
    src_stride: usize,
    dst_stride: usize,
    src_x: usize,
    src_y: usize,
    dst_x: usize,
    dst_y: usize,
    cols: usize,
    rows: usize,
    flip_x: bool,
    flip_y: bool,
}

impl Blit1To1 {
    /// Pixel index of the first source pixel of `row`'s span in top-down order.
    fn src_span_start(&self, row: usize) -> usize {
        let col = if self.flip_x {
            self.src_x + 1 - self.cols
        } else {
            self.src_x
        };
        let src_row = if self.flip_y {
            self.src_y - row
        } else {
            self.src_y + row
        };
        src_row * self.src_stride + col
    }

    /// Pixel index of the first destination pixel of `row`'s span.
    fn dst_span_start(&self, row: usize) -> usize {
        (self.dst_y + row) * self.dst_stride + self.dst_x
    }
}

/// True when a GL rect with nonzero signed extents lies fully inside the plane.
fn gl_rect_fits_plane(width: u32, height: u32, gl_rect: [i32; 4]) -> bool {
    if gl_rect[2] > 0 && gl_rect[3] > 0 {
        return rect_in_bounds(width, height, gl_rect);
    }
    let x0 = i64::from(gl_rect[0]);
    let y0 = i64::from(gl_rect[1]);
    let x1 = x0 + i64::from(gl_rect[2]);
    let y1 = y0 + i64::from(gl_rect[3]);
    gl_rect[2] != 0
        && gl_rect[3] != 0
        && x0.min(x1) >= 0
        && y0.min(y1) >= 0
        && x0.max(x1) <= i64::from(width)
        && y0.max(y1) <= i64::from(height)
}

/// Builds the exact 1:1 mapping when both GL rects are equal-sized and in bounds.
fn blit_1to1_plan(
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) -> Option<Blit1To1> {
    let (sw, sh) = (src_gl_rect[2], src_gl_rect[3]);
    let (dw, dh) = (dst_gl_rect[2], dst_gl_rect[3]);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 {
        return None;
    }
    if i64::from(sw).abs() != i64::from(dw).abs() || i64::from(sh).abs() != i64::from(dh).abs() {
        return None;
    }
    if !gl_rect_fits_plane(src_dims.0, src_dims.1, src_gl_rect)
        || !gl_rect_fits_plane(dst_dims.0, dst_dims.1, dst_gl_rect)
    {
        return None;
    }
    let src_rect = dst_topdown_region(src_dims.0, src_dims.1, src_gl_rect);
    let dst_rect = dst_topdown_region(dst_dims.0, dst_dims.1, dst_gl_rect);
    if !rect_fits_plane(src_dims.0, src_dims.1, src_rect)
        || !rect_fits_plane(dst_dims.0, dst_dims.1, dst_rect)
    {
        return None;
    }
    let (rx, ry) = (i64::from(region.x), i64::from(region.y));
    let (rw, rh) = (i64::from(region.w), i64::from(region.h));
    let (dx0, dy0) = (i64::from(dst_rect.x), i64::from(dst_rect.y));
    if region.is_empty()
        || rx < dx0
        || ry < dy0
        || rx + rw > dx0 + i64::from(dst_rect.w)
        || ry + rh > dy0 + i64::from(dst_rect.h)
    {
        return None;
    }
    let flip_x = (sw < 0) != (dw < 0);
    let flip_y = (sh < 0) != (dh < 0);
    let dx = rx - dx0;
    let dy = ry - dy0;
    let src_x = if flip_x {
        i64::from(src_rect.x) + i64::from(src_rect.w) - 1 - dx
    } else {
        i64::from(src_rect.x) + dx
    };
    let src_y = if flip_y {
        i64::from(src_rect.y) + i64::from(src_rect.h) - 1 - dy
    } else {
        i64::from(src_rect.y) + dy
    };
    if src_x < 0 || src_y < 0 {
        return None;
    }
    let cols = region.w as usize;
    let rows = region.h as usize;
    let src_x = src_x as usize;
    let src_y = src_y as usize;
    if (flip_x && src_x + 1 < cols) || (flip_y && src_y + 1 < rows) {
        return None;
    }
    Some(Blit1To1 {
        src_stride: src_dims.0 as usize,
        dst_stride: dst_dims.0 as usize,
        src_x,
        src_y,
        dst_x: region.x as usize,
        dst_y: region.y as usize,
        cols,
        rows,
        flip_x,
        flip_y,
    })
}

/// Copies RGBA8 rows through `Blit1To1`, preserving bytes on same-encoding pairs.
fn copy_rgba8_rows(src: &[u8], dst: &mut [u8], map: &Blit1To1) -> bool {
    let row_bytes = map.cols * 4;
    for row in 0..map.rows {
        let src_start = map.src_span_start(row) * 4;
        let dst_start = map.dst_span_start(row) * 4;
        let Some(src_row) = src.get(src_start..src_start + row_bytes) else {
            return false;
        };
        let Some(dst_row) = dst.get_mut(dst_start..dst_start + row_bytes) else {
            return false;
        };
        if map.flip_x {
            let (src_px, _) = src_row.as_chunks::<4>();
            let (dst_px, _) = dst_row.as_chunks_mut::<4>();
            for (dst_px, src_px) in dst_px.iter_mut().zip(src_px.iter().rev()) {
                *dst_px = *src_px;
            }
        } else {
            dst_row.copy_from_slice(src_row);
        }
    }
    true
}

/// Converts RGBA8 rows through one byte LUT, leaving alpha verbatim.
fn convert_rgba8_rows(src: &[u8], dst: &mut [u8], map: &Blit1To1, lut: &[u8; 256]) -> bool {
    let row_bytes = map.cols * 4;
    for row in 0..map.rows {
        let src_start = map.src_span_start(row) * 4;
        let dst_start = map.dst_span_start(row) * 4;
        let Some(src_row) = src.get(src_start..src_start + row_bytes) else {
            return false;
        };
        let Some(dst_row) = dst.get_mut(dst_start..dst_start + row_bytes) else {
            return false;
        };
        let (src_px, _) = src_row.as_chunks::<4>();
        let (dst_px, _) = dst_row.as_chunks_mut::<4>();
        if map.flip_x {
            for (dst_px, src_px) in dst_px.iter_mut().zip(src_px.iter().rev()) {
                write_lut_pixel(dst_px, src_px, lut);
            }
        } else {
            for (src_px, dst_px) in src_px.iter().zip(dst_px.iter_mut()) {
                write_lut_pixel(dst_px, src_px, lut);
            }
        }
    }
    true
}

/// Maps one RGB pixel through `lut`, copying alpha unchanged.
#[inline(always)]
fn write_lut_pixel(dst: &mut [u8; 4], src: &[u8; 4], lut: &[u8; 256]) {
    dst[0] = lut[usize::from(src[0])];
    dst[1] = lut[usize::from(src[1])];
    dst[2] = lut[usize::from(src[2])];
    dst[3] = src[3];
}

/// Copies an unscaled RGBA32F rect into linear or sRGB RGBA8 row by row.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_1to1_rgba32f_to_rgba8(
    src: &[f32],
    dst: &mut [u8],
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
    srgb: bool,
) -> bool {
    let Some(map) = blit_1to1_plan(src_dims, dst_dims, src_gl_rect, dst_gl_rect, region) else {
        return false;
    };
    let span = map.cols * 4;
    for row in 0..map.rows {
        let src_start = map.src_span_start(row) * 4;
        let dst_start = map.dst_span_start(row) * 4;
        let Some(src_row) = src.get(src_start..src_start + span) else {
            return false;
        };
        let Some(dst_row) = dst.get_mut(dst_start..dst_start + span) else {
            return false;
        };
        if srgb {
            pack_rgba32f_row_to_srgb8(src_row, dst_row, map.flip_x);
        } else if map.flip_x {
            let (src_px, _) = src_row.as_chunks::<4>();
            let (dst_px, _) = dst_row.as_chunks_mut::<4>();
            for (dst_px, src_px) in dst_px.iter_mut().zip(src_px.iter().rev()) {
                *dst_px = [
                    to_u8(src_px[0]),
                    to_u8(src_px[1]),
                    to_u8(src_px[2]),
                    to_u8(src_px[3]),
                ];
            }
        } else {
            pack_rgba32f_row_to_rgba8(src_row, dst_row);
        }
    }
    true
}

/// Copies an unscaled RGBA32F rect row by row, preserving every float bit.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_1to1_rgba32f_to_rgba32f(
    src: &[f32],
    dst: &mut [f32],
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) -> bool {
    let Some(map) = blit_1to1_plan(src_dims, dst_dims, src_gl_rect, dst_gl_rect, region) else {
        return false;
    };
    let span = map.cols * 4;
    for row in 0..map.rows {
        let src_start = map.src_span_start(row) * 4;
        let dst_start = map.dst_span_start(row) * 4;
        let Some(src_row) = src.get(src_start..src_start + span) else {
            return false;
        };
        let Some(dst_row) = dst.get_mut(dst_start..dst_start + span) else {
            return false;
        };
        if map.flip_x {
            let (src_px, _) = src_row.as_chunks::<4>();
            let (dst_px, _) = dst_row.as_chunks_mut::<4>();
            for (dst_px, src_px) in dst_px.iter_mut().zip(src_px.iter().rev()) {
                *dst_px = *src_px;
            }
        } else {
            dst_row.copy_from_slice(src_row);
        }
    }
    true
}

/// Packs RGBA32F texels into sRGB RGBA8 bytes using the fast encode LUT.
#[inline(never)]
fn pack_rgba32f_row_to_srgb8(src: &[f32], dst: &mut [u8], flip_x: bool) {
    let (src_px, _) = src.as_chunks::<4>();
    let (dst_px, _) = dst.as_chunks_mut::<4>();
    if flip_x {
        for (dst_px, src_px) in dst_px.iter_mut().zip(src_px.iter().rev()) {
            pack_srgb_pixel(dst_px, src_px);
        }
    } else {
        for (src_px, dst_px) in src_px.iter().zip(dst_px.iter_mut()) {
            pack_srgb_pixel(dst_px, src_px);
        }
    }
}

/// Encodes one linear RGBA32F pixel to sRGB RGB bytes and a linear alpha byte.
#[inline(always)]
fn pack_srgb_pixel(dst: &mut [u8; 4], src: &[f32; 4]) {
    dst[0] = linear_to_srgb_u8(src[0]);
    dst[1] = linear_to_srgb_u8(src[1]);
    dst[2] = linear_to_srgb_u8(src[2]);
    dst[3] = to_u8(src[3]);
}

/// Packs RGBA32F texels into linear RGBA8 bytes, four pixels per SIMD step.
#[inline(never)]
fn pack_rgba32f_row_to_rgba8(src: &[f32], dst: &mut [u8]) {
    let (src_chunks, src_tail) = src.as_chunks::<16>();
    let (dst_chunks, dst_tail) = dst.as_chunks_mut::<16>();
    for (chunk, out) in src_chunks.iter().zip(dst_chunks.iter_mut()) {
        let p0 = [chunk[0], chunk[1], chunk[2], chunk[3]];
        let p1 = [chunk[4], chunk[5], chunk[6], chunk[7]];
        let p2 = [chunk[8], chunk[9], chunk[10], chunk[11]];
        let p3 = [chunk[12], chunk[13], chunk[14], chunk[15]];
        *out = pack_rgba8_quad_simd(p0, p1, p2, p3);
    }
    let (src_pixels, _) = src_tail.as_chunks::<4>();
    let (dst_pixels, _) = dst_tail.as_chunks_mut::<4>();
    for (px, out) in src_pixels.iter().zip(dst_pixels.iter_mut()) {
        *out = [to_u8(px[0]), to_u8(px[1]), to_u8(px[2]), to_u8(px[3])];
    }
}

/// Packs four RGBA32F pixels into sixteen RGBA8 bytes with the scalar `to_u8` rounding.
#[inline(always)]
fn pack_rgba8_quad_simd(p0: [f32; 4], p1: [f32; 4], p2: [f32; 4], p3: [f32; 4]) -> [u8; 16] {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let r = Lane4::from_f32s(p0[0], p1[0], p2[0], p3[0]);
        let g = Lane4::from_f32s(p0[1], p1[1], p2[1], p3[1]);
        let b = Lane4::from_f32s(p0[2], p1[2], p2[2], p3[2]);
        let a = Lane4::from_f32s(p0[3], p1[3], p2[3], p3[3]);
        let scale = f32x4_splat(255.0);
        let half = f32x4_splat(0.5);
        let ri = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(r.0, scale), half));
        let gi = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(g.0, scale), half));
        let bi = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(b.0, scale), half));
        let ai = i32x4_trunc_sat_f32x4(f32x4_add(f32x4_mul(a.0, scale), half));
        let rg = i16x8_narrow_i32x4(ri, gi);
        let ba = i16x8_narrow_i32x4(bi, ai);
        let planar = u8x16_narrow_i16x8(rg, ba);
        let px =
            i8x16_shuffle::<0, 4, 8, 12, 1, 5, 9, 13, 2, 6, 10, 14, 3, 7, 11, 15>(planar, planar);
        let q0 = (i32x4_extract_lane::<0>(px) as u32).to_le_bytes();
        let q1 = (i32x4_extract_lane::<1>(px) as u32).to_le_bytes();
        let q2 = (i32x4_extract_lane::<2>(px) as u32).to_le_bytes();
        let q3 = (i32x4_extract_lane::<3>(px) as u32).to_le_bytes();
        [
            q0[0], q0[1], q0[2], q0[3], q1[0], q1[1], q1[2], q1[3], q2[0], q2[1], q2[2], q2[3],
            q3[0], q3[1], q3[2], q3[3],
        ]
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        [
            to_u8(p0[0]),
            to_u8(p0[1]),
            to_u8(p0[2]),
            to_u8(p0[3]),
            to_u8(p1[0]),
            to_u8(p1[1]),
            to_u8(p1[2]),
            to_u8(p1[3]),
            to_u8(p2[0]),
            to_u8(p2[1]),
            to_u8(p2[2]),
            to_u8(p2[3]),
            to_u8(p3[0]),
            to_u8(p3[1]),
            to_u8(p3[2]),
            to_u8(p3[3]),
        ]
    }
}

/// Copies an unscaled RGBA8 rect row by row, converting encoding with a byte LUT if needed.
#[inline(never)]
fn blit_1to1_rgba8(
    src_plane: &ColorPlane,
    dst_plane: &mut ColorPlane,
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) -> bool {
    let (ColorPlane::Rgba8(src), ColorPlane::Rgba8(dst)) = (src_plane, dst_plane) else {
        return false;
    };
    let Some(map) = blit_1to1_plan(src_dims, dst_dims, src_gl_rect, dst_gl_rect, region) else {
        return false;
    };
    match (src.srgb, dst.srgb) {
        (false, false) | (true, true) => copy_rgba8_rows(&src.bytes, &mut dst.bytes, &map),
        (false, true) => convert_rgba8_rows(&src.bytes, &mut dst.bytes, &map, &LINEAR8_TO_SRGB8),
        (true, false) => convert_rgba8_rows(&src.bytes, &mut dst.bytes, &map, &SRGB8_TO_LINEAR8),
    }
}

/// Generic per-pixel color blit; out of line so the common RGBA8 paths stay small.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_color_from_generic(
    src_plane: &ColorPlane,
    dst_plane: &mut ColorPlane,
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
    linear: bool,
) {
    let (src_width, src_height) = src_dims;
    let (dst_width, dst_height) = dst_dims;
    let sx = src_gl_rect[0] as f32;
    let sy = src_gl_rect[1] as f32;
    let sw = src_gl_rect[2] as f32;
    let sh = src_gl_rect[3] as f32;
    let dx = dst_gl_rect[0] as f32;
    let dy = dst_gl_rect[1] as f32;
    let dw = dst_gl_rect[2] as f32;
    let dh = dst_gl_rect[3] as f32;
    let row_stride = dst_width as usize;
    for py in region.y..region.y + region.h {
        let gl_y = dst_height as f32 - py as f32 - 0.5;
        let v = (gl_y - dy) / dh;
        let src_td_y = src_height as f32 - (sy + v * sh);
        for px in region.x..region.x + region.w {
            let gl_x = px as f32 + 0.5;
            let u = (gl_x - dx) / dw;
            let src_td_x = sx + u * sw;
            let rgba = if linear {
                sample_bilinear(src_plane, src_width, src_height, src_td_x, src_td_y)
            } else {
                sample_nearest(src_plane, src_width, src_height, src_td_x, src_td_y)
            };
            let idx = py as usize * row_stride + px as usize;
            dst_plane.write_rgba(idx, rgba, [true; 4]);
        }
    }
}

/// One destination column's linear source tap: left texel, right weight in `0..=256`.
#[derive(Clone, Copy)]
struct LinearTap {
    x0: i32,
    wx1: u16,
    interior: bool,
}

/// Exact per-column linear source tap matching `sample_bilinear`, quantized to `0..=256`.
fn blit_linear_x_taps(
    region_x: i32,
    width: i32,
    src_w: i32,
    sx: f32,
    dx: f32,
    sw: f32,
    dw: f32,
) -> Vec<LinearTap> {
    (0..width)
        .map(|i| {
            let gl_x = (region_x + i) as f32 + 0.5;
            let cx = sx + ((gl_x - dx) / dw) * sw - 0.5;
            let x0f = cx.floor();
            let x0 = x0f as i32;
            let fx = (cx - x0f).clamp(0.0, 1.0);
            let wx1 = (fx * 256.0 + 0.5) as u16;
            LinearTap {
                x0,
                wx1,
                interior: x0 >= 0 && x0 + 1 < src_w,
            }
        })
        .collect()
}

/// One destination column's nearest source texel, as a byte offset when in bounds.
#[derive(Clone, Copy)]
struct NearestTap {
    off: usize,
    valid: bool,
}

/// Exact per-column source texel matching `sample_nearest`.
fn blit_nearest_x_taps(
    region_x: i32,
    width: i32,
    src_w: i32,
    sx: f32,
    dx: f32,
    sw: f32,
    dw: f32,
) -> Vec<NearestTap> {
    (0..width)
        .map(|i| {
            let gl_x = (region_x + i) as f32 + 0.5;
            let xi = (sx + ((gl_x - dx) / dw) * sw).floor() as i32;
            let valid = xi >= 0 && xi < src_w;
            NearestTap {
                off: xi.max(0) as usize * 4,
                valid,
            }
        })
        .collect()
}

/// One top-down RGBA8 source row as bytes, or `None` when `y` is outside the plane.
fn rgba8_row(bytes: &[u8], width: i32, height: i32, y: i64, stride_bytes: usize) -> Option<&[u8]> {
    if width <= 0 || y < 0 || y >= i64::from(height) {
        return None;
    }
    let start = y as usize * stride_bytes;
    bytes.get(start..start + stride_bytes)
}

/// One source texel with `sample_texel`'s transparent-black out-of-bounds result.
#[inline(always)]
fn rgba8_texel(row: Option<&[u8]>, x: i64, width: i64) -> [u8; 4] {
    if x < 0 || x >= width {
        return [0; 4];
    }
    let Some(row) = row else { return [0; 4] };
    rgba8_pixel_at(row, x as usize * 4)
}

/// One 4-byte texel at a byte offset, or transparent black when the slice is short.
#[inline(always)]
fn rgba8_pixel_at(row: &[u8], at: usize) -> [u8; 4] {
    let Some(px) = row.get(at..at + 4) else {
        return [0; 4];
    };
    let Ok(px) = <&[u8; 4]>::try_from(px) else {
        return [0; 4];
    };
    *px
}

/// Loads two adjacent RGBA8 texels at byte offset `at` as one little-endian word.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn rgba8_pair_word(row: &[u8], at: usize) -> Option<u64> {
    let bytes = row.get(at..at + 8)?;
    let word = <&[u8; 8]>::try_from(bytes).ok()?;
    Some(u64::from_le_bytes(*word))
}

/// Fixed-point bilinear blend matching the SIMD pair kernel's rounding exactly.
#[inline(always)]
fn blend_fixed_rgba8(
    c00: [u8; 4],
    c10: [u8; 4],
    c01: [u8; 4],
    c11: [u8; 4],
    wx1: u16,
    wy1: u16,
) -> [u8; 4] {
    let wx1 = u32::from(wx1);
    let wy1 = u32::from(wy1);
    let (wx0, wy0) = (256 - wx1, 256 - wy1);
    let mut out = [0u8; 4];
    for ch in 0..4 {
        let top = (u32::from(c00[ch]) * wx0 + u32::from(c10[ch]) * wx1 + 128) >> 8;
        let bot = (u32::from(c01[ch]) * wx0 + u32::from(c11[ch]) * wx1 + 128) >> 8;
        out[ch] = ((top * wy0 + bot * wy1 + 128) >> 8) as u8;
    }
    out
}

/// One scalar linear output pixel, using `rgba8_texel`'s transparent-black edges.
#[cold]
#[inline(never)]
fn blit_linear_pixel(
    row0: Option<&[u8]>,
    row1: Option<&[u8]>,
    tap: LinearTap,
    wy1: u16,
    src_w_i: i64,
) -> [u8; 4] {
    if tap.interior {
        if let (Some(r0), Some(r1)) = (row0, row1) {
            let at = tap.x0 as usize * 4;
            let c00 = rgba8_pixel_at(r0, at);
            let c10 = rgba8_pixel_at(r0, at + 4);
            let c01 = rgba8_pixel_at(r1, at);
            let c11 = rgba8_pixel_at(r1, at + 4);
            return blend_fixed_rgba8(c00, c10, c01, c11, tap.wx1, wy1);
        }
    }
    let x0 = i64::from(tap.x0);
    let x1 = x0 + 1;
    let c00 = rgba8_texel(row0, x0, src_w_i);
    let c10 = rgba8_texel(row0, x1, src_w_i);
    let c01 = rgba8_texel(row1, x0, src_w_i);
    let c11 = rgba8_texel(row1, x1, src_w_i);
    blend_fixed_rgba8(c00, c10, c01, c11, tap.wx1, wy1)
}

/// Fixed-point bilinear blend of two destination pixels in one 128-bit step.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn blend_pair_rgba8(a0: u64, b0: u64, a1: u64, b1: u64, wx1_a: u16, wx1_b: u16, wy1: u16) -> u64 {
    let v0 = u64x2(a0, b0);
    let v1 = u64x2(a1, b1);
    let t0 = u16x8_extend_low_u8x16(i8x16_shuffle::<
        0,
        1,
        2,
        3,
        8,
        9,
        10,
        11,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    >(v0, v0));
    let t1 = u16x8_extend_low_u8x16(i8x16_shuffle::<
        4,
        5,
        6,
        7,
        12,
        13,
        14,
        15,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    >(v0, v0));
    let b0v = u16x8_extend_low_u8x16(i8x16_shuffle::<
        0,
        1,
        2,
        3,
        8,
        9,
        10,
        11,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    >(v1, v1));
    let b1v = u16x8_extend_low_u8x16(i8x16_shuffle::<
        4,
        5,
        6,
        7,
        12,
        13,
        14,
        15,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    >(v1, v1));
    let pair_w = u32::from(wx1_a) | (u32::from(wx1_b) << 16);
    let w = i32x4_splat(pair_w as i32);
    let wx1 = i16x8_shuffle::<0, 0, 0, 0, 1, 1, 1, 1>(w, w);
    let c256 = i16x8_splat(256);
    let wx0 = i16x8_sub(c256, wx1);
    let round = i16x8_splat(128);
    let top = u16x8_shr(
        i16x8_add(i16x8_add(i16x8_mul(t0, wx0), i16x8_mul(t1, wx1)), round),
        8,
    );
    let bot = u16x8_shr(
        i16x8_add(i16x8_add(i16x8_mul(b0v, wx0), i16x8_mul(b1v, wx1)), round),
        8,
    );
    let wy = i16x8_splat(wy1 as i16);
    let wy0 = i16x8_sub(c256, wy);
    let vert = u16x8_shr(
        i16x8_add(i16x8_add(i16x8_mul(top, wy0), i16x8_mul(bot, wy)), round),
        8,
    );
    let bytes = u8x16_narrow_i16x8(vert, vert);
    u64x2_extract_lane::<0>(bytes)
}

/// Scalar horizontal tap for the exact 2x path, matching the fixed-point blend.
#[inline(always)]
fn linear_2x_h_pixel(left: [u8; 4], right: [u8; 4], wx1: u32) -> [u8; 4] {
    let wx0 = 256 - wx1;
    let mut out = [0u8; 4];
    for ch in 0..4 {
        let sum = u32::from(left[ch]) * wx0 + u32::from(right[ch]) * wx1 + 128;
        out[ch] = (sum >> 8) as u8;
    }
    out
}

/// Scalar vertical tap for the exact 2x path, matching the fixed-point blend.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn linear_2x_v_pixel(top: [u8; 4], bot: [u8; 4], wy1: u32) -> [u8; 4] {
    let wy0 = 256 - wy1;
    let mut out = [0u8; 4];
    for ch in 0..4 {
        let sum = u32::from(top[ch]) * wy0 + u32::from(bot[ch]) * wy1 + 128;
        out[ch] = (sum >> 8) as u8;
    }
    out
}

/// Edge-row vertical tap for the exact 2x path: weight 192 with a black neighbour.
#[inline(always)]
fn linear_2x_single_pixel(horiz: [u8; 4]) -> [u8; 4] {
    let mut out = [0u8; 4];
    for ch in 0..4 {
        out[ch] = ((u32::from(horiz[ch]) * 192 + 128) >> 8) as u8;
    }
    out
}

/// Horizontal blend of two destination pixels in one u16x8 step for exact 2x.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn linear_2x_h_u16x8(prev: u32, cur: u32, next: u32, wx0: v128, wx1: v128, round: v128) -> v128 {
    let words = i32x4(prev as i32, cur as i32, cur as i32, next as i32);
    let left = u16x8_extend_low_u8x16(i8x16_shuffle::<
        0,
        1,
        2,
        3,
        8,
        9,
        10,
        11,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    >(words, words));
    let right = u16x8_extend_low_u8x16(i8x16_shuffle::<
        4,
        5,
        6,
        7,
        12,
        13,
        14,
        15,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
        0,
    >(words, words));
    let sum = i16x8_add(
        i16x8_add(i16x8_mul(left, wx0), i16x8_mul(right, wx1)),
        round,
    );
    u16x8_shr(sum, 8)
}

/// Vertical blend of two horizontal u16x8 rows into one u64 pixel pair.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn linear_2x_v_u64(top: v128, bot: v128, wy0: v128, wy1: v128, round: v128) -> u64 {
    let sum = i16x8_add(i16x8_add(i16x8_mul(top, wy0), i16x8_mul(bot, wy1)), round);
    let vert = u16x8_shr(sum, 8);
    u64x2_extract_lane::<0>(u8x16_narrow_i16x8(vert, vert))
}

/// Edge-row vertical tap in u16x8: weight 192 with a black neighbour.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn linear_2x_single_u64(top: v128, w192: v128, round: v128) -> u64 {
    let sum = i16x8_add(i16x8_mul(top, w192), round);
    let vert = u16x8_shr(sum, 8);
    u64x2_extract_lane::<0>(u8x16_narrow_i16x8(vert, vert))
}

/// Writes the horizontal pair for the last odd interior source pixel of an exact 2x row.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
fn linear_2x_odd_h_pair(row: &[u8], src_w: usize, out: &mut [u8; 16]) {
    let cur_idx = src_w - 2;
    let prev = linear_2x_row_word(row, cur_idx - 1);
    let cur = linear_2x_row_word(row, cur_idx);
    let next = linear_2x_row_word(row, cur_idx + 1);
    let wx1 = u64x2(0x00c0_00c0_00c0_00c0, 0x0040_0040_0040_0040);
    let wx0 = i16x8_sub(i16x8_splat(256), wx1);
    let round = i16x8_splat(128);
    linear_2x_store16(out, linear_2x_h_u16x8(prev, cur, next, wx0, wx1, round));
}

/// One RGBA8 texel from a source row, or transparent black when out of range.
#[inline(always)]
fn linear_2x_row_texel(row: &[u8], index: usize) -> [u8; 4] {
    let at = index * 4;
    let Some(px) = row.get(at..at + 4) else {
        return [0; 4];
    };
    let Ok(px) = <&[u8; 4]>::try_from(px) else {
        return [0; 4];
    };
    *px
}

/// One little-endian RGBA8 texel word from a source row, or zero when out of range.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn linear_2x_row_word(row: &[u8], index: usize) -> u32 {
    let at = index * 4;
    let Some(word) = row.get(at..at + 4) else {
        return 0;
    };
    let Ok(word) = <&[u8; 4]>::try_from(word) else {
        return 0;
    };
    u32::from_le_bytes(*word)
}

/// Horizontal blend of four destination pixels from four source texels in two u16x8 vectors.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn linear_2x_h4_row(v: v128, wx0: v128, wx1: v128, round: v128) -> (v128, v128) {
    let a = u16x8_extend_low_u8x16(v);
    let b = u16x8_extend_high_u8x16(v);
    let m = i16x8_shuffle::<4, 5, 6, 7, 8, 9, 10, 11>(a, b);
    let h0 = u16x8_shr(
        i16x8_add(i16x8_add(i16x8_mul(a, wx0), i16x8_mul(m, wx1)), round),
        8,
    );
    let h1 = u16x8_shr(
        i16x8_add(i16x8_add(i16x8_mul(m, wx0), i16x8_mul(b, wx1)), round),
        8,
    );
    (h0, h1)
}

/// Stores one 16-byte vector as two little-endian `u64` halves of a 16-byte chunk.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn linear_2x_store16(out: &mut [u8; 16], bytes: v128) {
    let (halves, _) = out.as_chunks_mut::<8>();
    halves[0] = u64x2_extract_lane::<0>(bytes).to_le_bytes();
    halves[1] = u64x2_extract_lane::<1>(bytes).to_le_bytes();
}

/// Writes the horizontal edge pixels of one source row for exact 2x: left, then right pair.
#[inline(never)]
fn linear_2x_row_h_edges(row: &[u8], src_w: usize, out: &mut [u8; 16]) {
    if src_w == 1 {
        linear_2x_row_h_edges_slow(row, src_w, out);
        return;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let right_at = (src_w - 2) * 4;
        let left = row.get(0..8).and_then(|s| <&[u8; 8]>::try_from(s).ok());
        let right = row
            .get(right_at..right_at + 8)
            .and_then(|s| <&[u8; 8]>::try_from(s).ok());
        if let (Some(left), Some(right)) = (left, right) {
            let v = u64x2(u64::from_le_bytes(*left), u64::from_le_bytes(*right));
            let l = u16x8_extend_low_u8x16(v);
            let r = u16x8_extend_high_u8x16(v);
            let zero = i16x8_splat(0);
            let round = i16x8_splat(128);
            let w192 = i16x8_splat(192);
            let w64 = i16x8_splat(64);
            let t0_dup = i16x8_shuffle::<0, 1, 2, 3, 0, 1, 2, 3>(l, l);
            let t1_hi = i16x8_shuffle::<0, 1, 2, 3, 12, 13, 14, 15>(zero, l);
            let left_pair = u16x8_shr(
                i16x8_add(
                    i16x8_add(i16x8_mul(t0_dup, w192), i16x8_mul(t1_hi, w64)),
                    round,
                ),
                8,
            );
            let last_dup = i16x8_shuffle::<4, 5, 6, 7, 4, 5, 6, 7>(r, r);
            let prev_lo = i16x8_shuffle::<0, 1, 2, 3, 8, 9, 10, 11>(r, zero);
            let right_pair = u16x8_shr(
                i16x8_add(
                    i16x8_add(i16x8_mul(last_dup, w192), i16x8_mul(prev_lo, w64)),
                    round,
                ),
                8,
            );
            linear_2x_store16(out, u8x16_narrow_i16x8(left_pair, right_pair));
            return;
        }
    }
    linear_2x_row_h_edges_slow(row, src_w, out);
}

/// Scalar horizontal edge pixels for exact 2x: single width and short-row fallback.
#[cfg_attr(all(target_arch = "wasm32", target_feature = "simd128"), cold)]
#[inline(never)]
fn linear_2x_row_h_edges_slow(row: &[u8], src_w: usize, out: &mut [u8; 16]) {
    if src_w == 1 {
        let p = linear_2x_single_pixel(linear_2x_row_texel(row, 0));
        *out = [
            p[0], p[1], p[2], p[3], p[0], p[1], p[2], p[3], p[0], p[1], p[2], p[3], p[0], p[1],
            p[2], p[3],
        ];
        return;
    }
    let black = [0u8; 4];
    let first = linear_2x_row_texel(row, 0);
    let second = linear_2x_row_texel(row, 1);
    let before_last = linear_2x_row_texel(row, src_w - 2);
    let last = linear_2x_row_texel(row, src_w - 1);
    let p0 = linear_2x_h_pixel(black, first, 192);
    let p1 = linear_2x_h_pixel(first, second, 64);
    let p2 = linear_2x_h_pixel(before_last, last, 192);
    let p3 = linear_2x_h_pixel(last, black, 64);
    *out = [
        p0[0], p0[1], p0[2], p0[3], p1[0], p1[1], p1[2], p1[3], p2[0], p2[1], p2[2], p2[3], p3[0],
        p3[1], p3[2], p3[3],
    ];
}

/// Splits a 16-byte edge block into its two little-endian pixel-pair words.
#[inline(always)]
fn linear_2x_edge_words(edges: &[u8; 16]) -> (u64, u64) {
    let (halves, _) = edges.as_chunks::<8>();
    (u64::from_le_bytes(halves[0]), u64::from_le_bytes(halves[1]))
}

/// Writes the left and right 8-byte edge pixel pairs into one destination row.
#[inline(always)]
fn linear_2x_store_edge_words(dst: &mut [u8], left: u64, right: u64) {
    let (chunks, _) = dst.as_chunks_mut::<8>();
    if let Some(first) = chunks.first_mut() {
        *first = left.to_le_bytes();
    }
    if let Some(last) = chunks.last_mut() {
        *last = right.to_le_bytes();
    }
}

/// Horizontal and edge-row vertical blend of one source row for exact 2x.
fn linear_2x_row_single(row: &[u8], dst_row: &mut [u8], src_w: usize) {
    let mut edges = [0u8; 16];
    linear_2x_row_h_edges(row, src_w, &mut edges);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let (lo_word, hi_word) = linear_2x_edge_words(&edges);
        let v = u64x2(lo_word, hi_word);
        let lo = u16x8_extend_low_u8x16(v);
        let hi = u16x8_extend_high_u8x16(v);
        let round = i16x8_splat(128);
        let w192 = i16x8_splat(192);
        let vlo = u16x8_shr(i16x8_add(i16x8_mul(lo, w192), round), 8);
        let vhi = u16x8_shr(i16x8_add(i16x8_mul(hi, w192), round), 8);
        let bytes = u8x16_narrow_i16x8(vlo, vhi);
        linear_2x_store_edge_words(
            dst_row,
            u64x2_extract_lane::<0>(bytes),
            u64x2_extract_lane::<1>(bytes),
        );
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut out = [0u8; 16];
        for (slot, &value) in out.iter_mut().zip(edges.iter()) {
            *slot = ((u32::from(value) * 192 + 128) >> 8) as u8;
        }
        let (lo_word, hi_word) = linear_2x_edge_words(&out);
        linear_2x_store_edge_words(dst_row, lo_word, hi_word);
    }
    let interior = src_w.saturating_sub(2);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let wx1 = u64x2(0x00c0_00c0_00c0_00c0, 0x0040_0040_0040_0040);
        let wx0 = i16x8_sub(i16x8_splat(256), wx1);
        let round = i16x8_splat(128);
        let w192 = i16x8_splat(192);
        let pairs = interior / 2;
        if pairs > 0 {
            let (src_chunks, _) = row.as_chunks::<8>();
            let Some(src_chunks) = src_chunks.get(..pairs + 1) else {
                return;
            };
            let Some(tail) = dst_row.get_mut(8..) else {
                return;
            };
            let (dst_chunks, _) = tail.as_chunks_mut::<16>();
            let Some(dst_slice) = dst_chunks.get_mut(..pairs) else {
                return;
            };
            let src_windows = src_chunks.windows(2);
            for (pair, out) in src_windows.zip(dst_slice.iter_mut()) {
                let v = u64x2(u64::from_le_bytes(pair[0]), u64::from_le_bytes(pair[1]));
                let (h0, h1) = linear_2x_h4_row(v, wx0, wx1, round);
                let v0 = u16x8_shr(i16x8_add(i16x8_mul(h0, w192), round), 8);
                let v1 = u16x8_shr(i16x8_add(i16x8_mul(h1, w192), round), 8);
                linear_2x_store16(out, u8x16_narrow_i16x8(v0, v1));
            }
        }
        if interior & 1 != 0 {
            let mut h_bytes = [0u8; 16];
            linear_2x_odd_h_pair(row, src_w, &mut h_bytes);
            let (h_lo, h_hi) = linear_2x_edge_words(&h_bytes);
            let h = u64x2(h_lo, h_hi);
            let at = 8 + 16 * pairs;
            if let Some(slot) = dst_row.get_mut(at..at + 8) {
                slot.copy_from_slice(&linear_2x_single_u64(h, w192, round).to_le_bytes());
            }
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        if interior > 0 {
            let mut prev = linear_2x_row_texel(row, 0);
            let mut cur = linear_2x_row_texel(row, 1);
            let (interior_chunks, _) = dst_row[8..].as_chunks_mut::<8>();
            for (i, out) in interior_chunks.iter_mut().take(interior).enumerate() {
                let next = linear_2x_row_texel(row, i + 2);
                let even = linear_2x_single_pixel(linear_2x_h_pixel(prev, cur, 192));
                let odd = linear_2x_single_pixel(linear_2x_h_pixel(cur, next, 64));
                *out = [
                    even[0], even[1], even[2], even[3], odd[0], odd[1], odd[2], odd[3],
                ];
                prev = cur;
                cur = next;
            }
        }
    }
}

/// Horizontal and vertical blend of two adjacent source rows for exact 2x.
fn linear_2x_row_pair(top: &[u8], bot: &[u8], dst_a: &mut [u8], dst_b: &mut [u8], src_w: usize) {
    let mut top_edges = [0u8; 16];
    let mut bot_edges = [0u8; 16];
    linear_2x_row_h_edges(top, src_w, &mut top_edges);
    linear_2x_row_h_edges(bot, src_w, &mut bot_edges);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let (top_lo, top_hi) = linear_2x_edge_words(&top_edges);
        let (bot_lo, bot_hi) = linear_2x_edge_words(&bot_edges);
        let top_v = u64x2(top_lo, top_hi);
        let bot_v = u64x2(bot_lo, bot_hi);
        let round = i16x8_splat(128);
        let w192 = i16x8_splat(192);
        let w64 = i16x8_splat(64);
        let tl = u16x8_extend_low_u8x16(top_v);
        let th = u16x8_extend_high_u8x16(top_v);
        let bl = u16x8_extend_low_u8x16(bot_v);
        let bh = u16x8_extend_high_u8x16(bot_v);
        let al = u16x8_shr(
            i16x8_add(i16x8_add(i16x8_mul(tl, w192), i16x8_mul(bl, w64)), round),
            8,
        );
        let ah = u16x8_shr(
            i16x8_add(i16x8_add(i16x8_mul(th, w192), i16x8_mul(bh, w64)), round),
            8,
        );
        let bl_out = u16x8_shr(
            i16x8_add(i16x8_add(i16x8_mul(tl, w64), i16x8_mul(bl, w192)), round),
            8,
        );
        let bh_out = u16x8_shr(
            i16x8_add(i16x8_add(i16x8_mul(th, w64), i16x8_mul(bh, w192)), round),
            8,
        );
        let a_bytes = u8x16_narrow_i16x8(al, ah);
        let b_bytes = u8x16_narrow_i16x8(bl_out, bh_out);
        linear_2x_store_edge_words(
            dst_a,
            u64x2_extract_lane::<0>(a_bytes),
            u64x2_extract_lane::<1>(a_bytes),
        );
        linear_2x_store_edge_words(
            dst_b,
            u64x2_extract_lane::<0>(b_bytes),
            u64x2_extract_lane::<1>(b_bytes),
        );
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut a_edges = [0u8; 16];
        let mut b_edges = [0u8; 16];
        for i in 0..16 {
            let t = u32::from(top_edges[i]);
            let b = u32::from(bot_edges[i]);
            a_edges[i] = ((t * 192 + b * 64 + 128) >> 8) as u8;
            b_edges[i] = ((t * 64 + b * 192 + 128) >> 8) as u8;
        }
        let (a_lo, a_hi) = linear_2x_edge_words(&a_edges);
        let (b_lo, b_hi) = linear_2x_edge_words(&b_edges);
        linear_2x_store_edge_words(dst_a, a_lo, a_hi);
        linear_2x_store_edge_words(dst_b, b_lo, b_hi);
    }
    let interior = src_w.saturating_sub(2);
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let wx1 = u64x2(0x00c0_00c0_00c0_00c0, 0x0040_0040_0040_0040);
        let wx0 = i16x8_sub(i16x8_splat(256), wx1);
        let round = i16x8_splat(128);
        let w192 = i16x8_splat(192);
        let pairs = interior / 2;
        if pairs > 0 {
            let (top_chunks, _) = top.as_chunks::<8>();
            let (bot_chunks, _) = bot.as_chunks::<8>();
            let Some(top_chunks) = top_chunks.get(..pairs + 1) else {
                return;
            };
            let Some(bot_chunks) = bot_chunks.get(..pairs + 1) else {
                return;
            };
            let Some(tail_a) = dst_a.get_mut(8..) else {
                return;
            };
            let Some(tail_b) = dst_b.get_mut(8..) else {
                return;
            };
            let (a_chunks, _) = tail_a.as_chunks_mut::<16>();
            let (b_chunks, _) = tail_b.as_chunks_mut::<16>();
            let Some(a_slice) = a_chunks.get_mut(..pairs) else {
                return;
            };
            let Some(b_slice) = b_chunks.get_mut(..pairs) else {
                return;
            };
            let top_windows = top_chunks.windows(2);
            let bot_windows = bot_chunks.windows(2);
            for (((tp, bp), out_a), out_b) in top_windows
                .zip(bot_windows)
                .zip(a_slice.iter_mut())
                .zip(b_slice.iter_mut())
            {
                let vt = u64x2(u64::from_le_bytes(tp[0]), u64::from_le_bytes(tp[1]));
                let vb = u64x2(u64::from_le_bytes(bp[0]), u64::from_le_bytes(bp[1]));
                let (top0, top1) = linear_2x_h4_row(vt, wx0, wx1, round);
                let (bot0, bot1) = linear_2x_h4_row(vb, wx0, wx1, round);
                let row_a0 = u16x8_shr(
                    i16x8_add(i16x8_add(i16x8_mul(top0, w192), i16x8_shl(bot0, 6)), round),
                    8,
                );
                let row_a1 = u16x8_shr(
                    i16x8_add(i16x8_add(i16x8_mul(top1, w192), i16x8_shl(bot1, 6)), round),
                    8,
                );
                linear_2x_store16(out_a, u8x16_narrow_i16x8(row_a0, row_a1));
                let row_b0 = u16x8_shr(
                    i16x8_add(i16x8_add(i16x8_shl(top0, 6), i16x8_mul(bot0, w192)), round),
                    8,
                );
                let row_b1 = u16x8_shr(
                    i16x8_add(i16x8_add(i16x8_shl(top1, 6), i16x8_mul(bot1, w192)), round),
                    8,
                );
                linear_2x_store16(out_b, u8x16_narrow_i16x8(row_b0, row_b1));
            }
        }
        if interior & 1 != 0 {
            let mut top_h = [0u8; 16];
            let mut bot_h = [0u8; 16];
            linear_2x_odd_h_pair(top, src_w, &mut top_h);
            linear_2x_odd_h_pair(bot, src_w, &mut bot_h);
            let (top_lo, top_hi) = linear_2x_edge_words(&top_h);
            let (bot_lo, bot_hi) = linear_2x_edge_words(&bot_h);
            let h_top = u64x2(top_lo, top_hi);
            let h_bot = u64x2(bot_lo, bot_hi);
            let w64 = i16x8_splat(64);
            let at = 8 + 16 * pairs;
            if let (Some(slot_a), Some(slot_b)) =
                (dst_a.get_mut(at..at + 8), dst_b.get_mut(at..at + 8))
            {
                slot_a.copy_from_slice(
                    &linear_2x_v_u64(h_top, h_bot, w192, w64, round).to_le_bytes(),
                );
                slot_b.copy_from_slice(
                    &linear_2x_v_u64(h_top, h_bot, w64, w192, round).to_le_bytes(),
                );
            }
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        if interior > 0 {
            let mut top_prev = linear_2x_row_texel(top, 0);
            let mut top_cur = linear_2x_row_texel(top, 1);
            let mut bot_prev = linear_2x_row_texel(bot, 0);
            let mut bot_cur = linear_2x_row_texel(bot, 1);
            let (interior_a, _) = dst_a[8..].as_chunks_mut::<8>();
            let (interior_b, _) = dst_b[8..].as_chunks_mut::<8>();
            for (i, (out_a, out_b)) in interior_a
                .iter_mut()
                .zip(interior_b.iter_mut())
                .take(interior)
                .enumerate()
            {
                let top_next = linear_2x_row_texel(top, i + 2);
                let bot_next = linear_2x_row_texel(bot, i + 2);
                let h_top_even = linear_2x_h_pixel(top_prev, top_cur, 192);
                let h_top_odd = linear_2x_h_pixel(top_cur, top_next, 64);
                let h_bot_even = linear_2x_h_pixel(bot_prev, bot_cur, 192);
                let h_bot_odd = linear_2x_h_pixel(bot_cur, bot_next, 64);
                let a_even = linear_2x_v_pixel(h_top_even, h_bot_even, 64);
                let a_odd = linear_2x_v_pixel(h_top_odd, h_bot_odd, 64);
                let b_even = linear_2x_v_pixel(h_top_even, h_bot_even, 192);
                let b_odd = linear_2x_v_pixel(h_top_odd, h_bot_odd, 192);
                *out_a = [
                    a_even[0], a_even[1], a_even[2], a_even[3], a_odd[0], a_odd[1], a_odd[2],
                    a_odd[3],
                ];
                *out_b = [
                    b_even[0], b_even[1], b_even[2], b_even[3], b_odd[0], b_odd[1], b_odd[2],
                    b_odd[3],
                ];
                top_prev = top_cur;
                top_cur = top_next;
                bot_prev = bot_cur;
                bot_cur = bot_next;
            }
        }
    }
}

/// Runs the full-plane exact 2x bilinear RGBA8 path when the blit matches it exactly.
#[inline(never)]
fn blit_linear_2x_if_exact(
    src: &[u8],
    dst: &mut [u8],
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) -> bool {
    let (src_w, src_h) = (src_dims.0 as i32, src_dims.1 as i32);
    let (dst_w, dst_h) = (dst_dims.0 as i32, dst_dims.1 as i32);
    let exact_2x = src_w > 0
        && src_h > 0
        && dst_w == src_w * 2
        && dst_h == src_h * 2
        && src_gl_rect == [0, 0, src_w, src_h]
        && dst_gl_rect == [0, 0, dst_w, dst_h]
        && region
            == Rect {
                x: 0,
                y: 0,
                w: dst_w,
                h: dst_h,
            };
    if !exact_2x {
        return false;
    }
    let src_len = src_w as usize * src_h as usize * 4;
    let dst_len = dst_w as usize * dst_h as usize * 4;
    if src.len() != src_len || dst.len() != dst_len {
        return false;
    }
    blit_linear_2x_plane(src, dst, src_w as usize, src_h as usize);
    true
}

/// Full-plane exact 2x bilinear RGBA8 upscale with constant 64/192 weights.
#[inline(never)]
fn blit_linear_2x_plane(src: &[u8], dst: &mut [u8], src_w: usize, src_h: usize) {
    if src_w == 0 || src_h == 0 {
        return;
    }
    let src_row_bytes = src_w * 4;
    let dst_row_bytes = src_w * 8;
    let middle_bytes = dst_row_bytes * 2 * (src_h - 1);
    let Some((first_src, rest_src)) = src.split_at_checked(src_row_bytes) else {
        return;
    };
    let Some((first_dst, rest_dst)) = dst.split_at_mut_checked(dst_row_bytes) else {
        return;
    };
    let Some((middle_dst, last_dst)) = rest_dst.split_at_mut_checked(middle_bytes) else {
        return;
    };
    linear_2x_row_single(first_src, first_dst, src_w);
    let mut prev_src = first_src;
    let mut src_rest = rest_src;
    let mut dst_rest = middle_dst;
    let pair_bytes = dst_row_bytes * 2;
    for _ in 1..src_h {
        let Some((next_src, src_tail)) = src_rest.split_at_checked(src_row_bytes) else {
            return;
        };
        let Some((pair, dst_tail)) = dst_rest.split_at_mut_checked(pair_bytes) else {
            return;
        };
        let Some((row_a, row_b)) = pair.split_at_mut_checked(dst_row_bytes) else {
            return;
        };
        linear_2x_row_pair(prev_src, next_src, row_a, row_b, src_w);
        prev_src = next_src;
        src_rest = src_tail;
        dst_rest = dst_tail;
    }
    linear_2x_row_single(prev_src, last_dst, src_w);
}

/// Bilinear RGBA8 blit for non-sRGB planes, fixed-point and two pixels per SIMD step.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_scaled_rgba8_linear(
    src: &[u8],
    dst: &mut [u8],
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) {
    let (src_w, src_h) = (src_dims.0 as i32, src_dims.1 as i32);
    let (dst_w, dst_h) = (dst_dims.0 as i32, dst_dims.1 as i32);
    let (sx, sy, sw, sh) = (
        src_gl_rect[0] as f32,
        src_gl_rect[1] as f32,
        src_gl_rect[2] as f32,
        src_gl_rect[3] as f32,
    );
    let (dx, dy, dw, dh) = (
        dst_gl_rect[0] as f32,
        dst_gl_rect[1] as f32,
        dst_gl_rect[2] as f32,
        dst_gl_rect[3] as f32,
    );
    let x_taps = blit_linear_x_taps(region.x, region.w, src_w, sx, dx, sw, dw);
    let src_stride = src_w as usize * 4;
    let dst_stride = dst_w as usize * 4;
    let src_w_i = i64::from(src_w);
    let row_bytes = region.w as usize * 4;
    let (tap_pairs, tail_tap) = x_taps.as_chunks::<2>();
    for py in region.y..region.y + region.h {
        let gl_y = dst_h as f32 - py as f32 - 0.5;
        let cy = src_h as f32 - (sy + ((gl_y - dy) / dh) * sh) - 0.5;
        let y0f = cy.floor();
        let fy = (cy - y0f).clamp(0.0, 1.0);
        let wy1 = (fy * 256.0 + 0.5) as u16;
        let y0 = y0f as i64;
        let row0 = rgba8_row(src, src_w, src_h, y0, src_stride);
        let row1 = rgba8_row(src, src_w, src_h, y0.saturating_add(1), src_stride);
        let dst_start = py as usize * dst_stride + region.x as usize * 4;
        let Some(dst_row) = dst.get_mut(dst_start..dst_start + row_bytes) else {
            continue;
        };
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let rows = row0.zip(row1);
        let (dst_pairs, tail) = dst_row.as_chunks_mut::<8>();
        for (out, pair) in dst_pairs.iter_mut().zip(tap_pairs.iter()) {
            let [ta, tb] = *pair;
            #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
            if ta.interior & tb.interior {
                if let Some((r0, r1)) = rows {
                    let (off_a, off_b) = (ta.x0 as usize * 4, tb.x0 as usize * 4);
                    if let (Some(a0), Some(b0), Some(a1), Some(b1)) = (
                        rgba8_pair_word(r0, off_a),
                        rgba8_pair_word(r0, off_b),
                        rgba8_pair_word(r1, off_a),
                        rgba8_pair_word(r1, off_b),
                    ) {
                        let word = blend_pair_rgba8(a0, b0, a1, b1, ta.wx1, tb.wx1, wy1);
                        *out = word.to_le_bytes();
                        continue;
                    }
                }
            }
            let pa = blit_linear_pixel(row0, row1, ta, wy1, src_w_i);
            let pb = blit_linear_pixel(row0, row1, tb, wy1, src_w_i);
            *out = [pa[0], pa[1], pa[2], pa[3], pb[0], pb[1], pb[2], pb[3]];
        }
        let (tail_slots, _) = tail.as_chunks_mut::<4>();
        if let (Some(tap), Some(slot)) = (tail_tap.first(), tail_slots.first_mut()) {
            *slot = blit_linear_pixel(row0, row1, *tap, wy1, src_w_i);
        }
    }
}

/// Nearest RGBA8 blit for any encoding pair, precomputing each column's source offset.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_scaled_rgba8_nearest(
    src: &[u8],
    dst: &mut [u8],
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
    lut: Option<&[u8; 256]>,
) {
    let (src_w, src_h) = (src_dims.0 as i32, src_dims.1 as i32);
    let (dst_w, dst_h) = (dst_dims.0 as i32, dst_dims.1 as i32);
    let (sx, sy, sw, sh) = (
        src_gl_rect[0] as f32,
        src_gl_rect[1] as f32,
        src_gl_rect[2] as f32,
        src_gl_rect[3] as f32,
    );
    let (dx, dy, dw, dh) = (
        dst_gl_rect[0] as f32,
        dst_gl_rect[1] as f32,
        dst_gl_rect[2] as f32,
        dst_gl_rect[3] as f32,
    );
    let x_taps = blit_nearest_x_taps(region.x, region.w, src_w, sx, dx, sw, dw);
    let src_stride = src_w as usize * 4;
    let dst_stride = dst_w as usize * 4;
    let row_bytes = region.w as usize * 4;
    let (tap_pairs, tail_tap) = x_taps.as_chunks::<2>();
    for py in region.y..region.y + region.h {
        let gl_y = dst_h as f32 - py as f32 - 0.5;
        let ty = (src_h as f32 - (sy + ((gl_y - dy) / dh) * sh)).floor() as i64;
        let row = rgba8_row(src, src_w, src_h, ty, src_stride);
        let dst_start = py as usize * dst_stride + region.x as usize * 4;
        let Some(dst_row) = dst.get_mut(dst_start..dst_start + row_bytes) else {
            continue;
        };
        let Some(row) = row else {
            dst_row.fill(0);
            continue;
        };
        let (dst_pairs, tail) = dst_row.as_chunks_mut::<8>();
        for (out, pair) in dst_pairs.iter_mut().zip(tap_pairs.iter()) {
            let [ta, tb] = *pair;
            let a = if ta.valid {
                rgba8_pixel_at(row, ta.off)
            } else {
                [0; 4]
            };
            let b = if tb.valid {
                rgba8_pixel_at(row, tb.off)
            } else {
                [0; 4]
            };
            let a = convert_nearest_pixel(a, lut);
            let b = convert_nearest_pixel(b, lut);
            *out = [a[0], a[1], a[2], a[3], b[0], b[1], b[2], b[3]];
        }
        let (tail_slots, _) = tail.as_chunks_mut::<4>();
        if let (Some(tap), Some(slot)) = (tail_tap.first(), tail_slots.first_mut()) {
            let px = if tap.valid {
                rgba8_pixel_at(row, tap.off)
            } else {
                [0; 4]
            };
            *slot = convert_nearest_pixel(px, lut);
        }
    }
}

/// Applies a byte LUT to RGB channels when a nearest blit crosses encodings.
#[inline(always)]
fn convert_nearest_pixel(px: [u8; 4], lut: Option<&[u8; 256]>) -> [u8; 4] {
    let Some(lut) = lut else {
        return px;
    };
    [
        lut[usize::from(px[0])],
        lut[usize::from(px[1])],
        lut[usize::from(px[2])],
        px[3],
    ]
}

/// One destination column's float bilinear tap, matching `sample_bilinear` exactly.
#[derive(Clone, Copy)]
struct LinearFloatTap {
    x0: i64,
    fx: f32,
}

/// Decodes one RGBA8 texel to linear float lanes, honoring sRGB RGB.
#[inline(always)]
fn decode_rgba8_linear(px: [u8; 4], srgb: bool) -> [f32; 4] {
    if srgb {
        [
            srgb_to_linear_u8(px[0]),
            srgb_to_linear_u8(px[1]),
            srgb_to_linear_u8(px[2]),
            px[3] as f32 / 255.0,
        ]
    } else {
        [
            px[0] as f32 / 255.0,
            px[1] as f32 / 255.0,
            px[2] as f32 / 255.0,
            px[3] as f32 / 255.0,
        ]
    }
}

/// Encodes linear RGBA lanes to RGBA8 bytes, honoring sRGB RGB and linear alpha.
#[inline(always)]
fn encode_rgba8_linear(rgba: [f32; 4], srgb: bool) -> [u8; 4] {
    if srgb {
        [
            linear_to_srgb_u8(rgba[0]),
            linear_to_srgb_u8(rgba[1]),
            linear_to_srgb_u8(rgba[2]),
            to_u8(rgba[3]),
        ]
    } else {
        [
            to_u8(rgba[0]),
            to_u8(rgba[1]),
            to_u8(rgba[2]),
            to_u8(rgba[3]),
        ]
    }
}

/// One decoded linear RGBA texel at (`x`, `y`) for the linear-space sRGB blit.
#[inline(always)]
fn sample_rgba8_linear_texel(row: Option<&[u8]>, x: i64, width: i64, srgb: bool) -> [f32; 4] {
    if x < 0 || x >= width {
        return [0.0; 4];
    }
    let Some(row) = row else {
        return [0.0; 4];
    };
    decode_rgba8_linear(rgba8_pixel_at(row, x as usize * 4), srgb)
}

/// Bilinear RGBA8 blit with linear-space filtering for sRGB planes.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_scaled_rgba8_linear_srgb(
    src: &[u8],
    dst: &mut [u8],
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
    src_srgb: bool,
    dst_srgb: bool,
) {
    let (src_w, src_h) = (src_dims.0 as i32, src_dims.1 as i32);
    let (dst_w, dst_h) = (dst_dims.0 as i32, dst_dims.1 as i32);
    let (sx, sy, sw, sh) = (
        src_gl_rect[0] as f32,
        src_gl_rect[1] as f32,
        src_gl_rect[2] as f32,
        src_gl_rect[3] as f32,
    );
    let (dx, dy, dw, dh) = (
        dst_gl_rect[0] as f32,
        dst_gl_rect[1] as f32,
        dst_gl_rect[2] as f32,
        dst_gl_rect[3] as f32,
    );
    let x_taps: Vec<LinearFloatTap> = (region.x..region.x + region.w)
        .map(|px| {
            let gl_x = px as f32 + 0.5;
            let u = (gl_x - dx) / dw;
            let src_td_x = sx + u * sw;
            let cx = src_td_x - 0.5;
            let x0f = cx.floor();
            LinearFloatTap {
                x0: x0f as i64,
                fx: cx - x0f,
            }
        })
        .collect();
    let src_stride = src_w as usize * 4;
    let dst_stride = dst_w as usize * 4;
    let row_bytes = region.w as usize * 4;
    let src_w_i = i64::from(src_w);
    for py in region.y..region.y + region.h {
        let gl_y = dst_h as f32 - py as f32 - 0.5;
        let v = (gl_y - dy) / dh;
        let src_td_y = src_h as f32 - (sy + v * sh);
        let cy = src_td_y - 0.5;
        let y0f = cy.floor();
        let fy = cy - y0f;
        let y0 = y0f as i64;
        let row0 = rgba8_row(src, src_w, src_h, y0, src_stride);
        let row1 = rgba8_row(src, src_w, src_h, y0.saturating_add(1), src_stride);
        let dst_start = py as usize * dst_stride + region.x as usize * 4;
        let Some(dst_row) = dst.get_mut(dst_start..dst_start + row_bytes) else {
            continue;
        };
        let (dst_px, _) = dst_row.as_chunks_mut::<4>();
        for (out, tap) in dst_px.iter_mut().zip(x_taps.iter()) {
            let x0 = tap.x0;
            let x1 = x0 + 1;
            let c00 = sample_rgba8_linear_texel(row0, x0, src_w_i, src_srgb);
            let c10 = sample_rgba8_linear_texel(row0, x1, src_w_i, src_srgb);
            let c01 = sample_rgba8_linear_texel(row1, x0, src_w_i, src_srgb);
            let c11 = sample_rgba8_linear_texel(row1, x1, src_w_i, src_srgb);
            let fx = tap.fx;
            let top = [
                c00[0] + (c10[0] - c00[0]) * fx,
                c00[1] + (c10[1] - c00[1]) * fx,
                c00[2] + (c10[2] - c00[2]) * fx,
                c00[3] + (c10[3] - c00[3]) * fx,
            ];
            let bottom = [
                c01[0] + (c11[0] - c01[0]) * fx,
                c01[1] + (c11[1] - c01[1]) * fx,
                c01[2] + (c11[2] - c01[2]) * fx,
                c01[3] + (c11[3] - c01[3]) * fx,
            ];
            let rgba = [
                top[0] + (bottom[0] - top[0]) * fy,
                top[1] + (bottom[1] - top[1]) * fy,
                top[2] + (bottom[2] - top[2]) * fy,
                top[3] + (bottom[3] - top[3]) * fy,
            ];
            *out = encode_rgba8_linear(rgba, dst_srgb);
        }
    }
}

/// Clamped top-down destination region of a plane blit; `None` when nothing is copied.
fn blit_region(width: u32, height: u32, dst_gl_rect: [i32; 4], scissor: Rect) -> Option<Rect> {
    if dst_gl_rect[2] == 0 || dst_gl_rect[3] == 0 {
        return None;
    }
    let region = dst_topdown_region(width, height, dst_gl_rect).intersect(scissor);
    if region.is_empty() {
        None
    } else {
        Some(region)
    }
}

/// Nearest-sampled copy of one scalar plane, sharing the color blit's coordinate mapping.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_scalar_plane<T: Copy>(
    src: &[T],
    src_dims: (u32, u32),
    dst: &mut [T],
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) {
    let (sw, sh) = (src_gl_rect[2], src_gl_rect[3]);
    let (dw, dh) = (dst_gl_rect[2], dst_gl_rect[3]);
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src_dims.0 == 0 || src_dims.1 == 0 {
        return;
    }
    let sx = src_gl_rect[0] as f32;
    let sy = src_gl_rect[1] as f32;
    let dx = dst_gl_rect[0] as f32;
    let dy = dst_gl_rect[1] as f32;
    let (sw_f, sh_f) = (sw as f32, sh as f32);
    let (dw_f, dh_f) = (dw as f32, dh as f32);
    let max_x = src_dims.0 as f32 - 1.0;
    let max_y = src_dims.1 as f32 - 1.0;
    let src_stride = src_dims.0 as usize;
    let dst_stride = dst_dims.0 as usize;
    for py in region.y..region.y + region.h {
        let gl_y = dst_dims.1 as f32 - py as f32 - 0.5;
        let src_td_y = src_dims.1 as f32 - (sy + (gl_y - dy) / dh_f * sh_f);
        let fy = src_td_y.floor();
        if !fy.is_finite() {
            continue;
        }
        let ty = if fy < 0.0 {
            0.0
        } else if fy > max_y {
            max_y
        } else {
            fy
        } as usize;
        let row_base = ty * src_stride;
        for px in region.x..region.x + region.w {
            let gl_x = px as f32 + 0.5;
            let src_td_x = sx + (gl_x - dx) / dw_f * sw_f;
            let fx = src_td_x.floor();
            if !fx.is_finite() {
                continue;
            }
            let tx = if fx < 0.0 {
                0.0
            } else if fx > max_x {
                max_x
            } else {
                fx
            } as usize;
            let dst_at = py as usize * dst_stride + px as usize;
            let (Some(&texel), Some(slot)) = (src.get(row_base + tx), dst.get_mut(dst_at)) else {
                continue;
            };
            *slot = texel;
        }
    }
}

#[inline(always)]
fn sample_texel(plane: &ColorPlane, width: u32, height: u32, x: i64, y: i64) -> [f32; 4] {
    if !(0..width as i64).contains(&x) || !(0..height as i64).contains(&y) {
        return [0.0; 4];
    }
    plane.read_rgba(y as usize * width as usize + x as usize)
}

#[inline(always)]
pub(super) fn sample_nearest(
    plane: &ColorPlane,
    width: u32,
    height: u32,
    x: f32,
    y: f32,
) -> [f32; 4] {
    sample_texel(plane, width, height, x.floor() as i64, y.floor() as i64)
}

#[inline(always)]
pub(super) fn sample_bilinear(
    plane: &ColorPlane,
    width: u32,
    height: u32,
    x: f32,
    y: f32,
) -> [f32; 4] {
    let cx = x - 0.5;
    let cy = y - 0.5;
    let x0f = cx.floor();
    let y0f = cy.floor();
    let fx = cx - x0f;
    let fy = cy - y0f;
    let x0 = x0f as i64;
    let y0 = y0f as i64;
    let c00 = sample_texel(plane, width, height, x0, y0);
    let c10 = sample_texel(plane, width, height, x0 + 1, y0);
    let c01 = sample_texel(plane, width, height, x0, y0 + 1);
    let c11 = sample_texel(plane, width, height, x0 + 1, y0 + 1);
    let top = [
        c00[0] + (c10[0] - c00[0]) * fx,
        c00[1] + (c10[1] - c00[1]) * fx,
        c00[2] + (c10[2] - c00[2]) * fx,
        c00[3] + (c10[3] - c00[3]) * fx,
    ];
    let bottom = [
        c01[0] + (c11[0] - c01[0]) * fx,
        c01[1] + (c11[1] - c01[1]) * fx,
        c01[2] + (c11[2] - c01[2]) * fx,
        c01[3] + (c11[3] - c01[3]) * fx,
    ];
    [
        top[0] + (bottom[0] - top[0]) * fy,
        top[1] + (bottom[1] - top[1]) * fy,
        top[2] + (bottom[2] - top[2]) * fy,
        top[3] + (bottom[3] - top[3]) * fy,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::target::{ColorFormat, RenderTarget};

    fn reference_decode_byte(b: u8) -> f32 {
        let c = b as f32 / 255.0;
        if c <= 0.04045 {
            c / 12.92
        } else {
            ((c + 0.055) / 1.055).powf(2.4)
        }
    }

    fn reference_encode_byte(v: f32) -> u8 {
        let encoded = if v <= 0.0031308 {
            12.92 * v
        } else {
            1.055 * v.powf(1.0 / 2.4) - 0.055
        };
        (encoded.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
    }

    fn reference_decode(px: [u8; 4], srgb: bool) -> [f32; 4] {
        if srgb {
            [
                reference_decode_byte(px[0]),
                reference_decode_byte(px[1]),
                reference_decode_byte(px[2]),
                px[3] as f32 / 255.0,
            ]
        } else {
            [
                px[0] as f32 / 255.0,
                px[1] as f32 / 255.0,
                px[2] as f32 / 255.0,
                px[3] as f32 / 255.0,
            ]
        }
    }

    fn reference_encode(rgba: [f32; 4], srgb: bool) -> [u8; 4] {
        if srgb {
            [
                reference_encode_byte(rgba[0]),
                reference_encode_byte(rgba[1]),
                reference_encode_byte(rgba[2]),
                to_u8(rgba[3]),
            ]
        } else {
            [
                to_u8(rgba[0]),
                to_u8(rgba[1]),
                to_u8(rgba[2]),
                to_u8(rgba[3]),
            ]
        }
    }

    fn reference_texel_rgba8(
        src: &[u8],
        width: u32,
        height: u32,
        x: i64,
        y: i64,
        srgb: bool,
    ) -> [f32; 4] {
        if x < 0 || y < 0 || x >= i64::from(width) || y >= i64::from(height) {
            return [0.0; 4];
        }
        let at = (y as usize * width as usize + x as usize) * 4;
        let Some(px) = src.get(at..at + 4) else {
            return [0.0; 4];
        };
        let Ok(px) = <&[u8; 4]>::try_from(px) else {
            return [0.0; 4];
        };
        reference_decode(*px, srgb)
    }

    fn reference_bilinear_rgba8(
        src: &[u8],
        width: u32,
        height: u32,
        x: f32,
        y: f32,
        srgb: bool,
    ) -> [f32; 4] {
        let cx = x - 0.5;
        let cy = y - 0.5;
        let x0f = cx.floor();
        let y0f = cy.floor();
        let fx = cx - x0f;
        let fy = cy - y0f;
        let x0 = x0f as i64;
        let y0 = y0f as i64;
        let c00 = reference_texel_rgba8(src, width, height, x0, y0, srgb);
        let c10 = reference_texel_rgba8(src, width, height, x0 + 1, y0, srgb);
        let c01 = reference_texel_rgba8(src, width, height, x0, y0 + 1, srgb);
        let c11 = reference_texel_rgba8(src, width, height, x0 + 1, y0 + 1, srgb);
        let top = [
            c00[0] + (c10[0] - c00[0]) * fx,
            c00[1] + (c10[1] - c00[1]) * fx,
            c00[2] + (c10[2] - c00[2]) * fx,
            c00[3] + (c10[3] - c00[3]) * fx,
        ];
        let bottom = [
            c01[0] + (c11[0] - c01[0]) * fx,
            c01[1] + (c11[1] - c01[1]) * fx,
            c01[2] + (c11[2] - c01[2]) * fx,
            c01[3] + (c11[3] - c01[3]) * fx,
        ];
        [
            top[0] + (bottom[0] - top[0]) * fy,
            top[1] + (bottom[1] - top[1]) * fy,
            top[2] + (bottom[2] - top[2]) * fy,
            top[3] + (bottom[3] - top[3]) * fy,
        ]
    }

    #[allow(clippy::too_many_arguments)]
    fn reference_rgba8_blit(
        src: &[u8],
        src_srgb: bool,
        src_w: u32,
        src_h: u32,
        dst: &mut [u8],
        dst_srgb: bool,
        dst_w: u32,
        dst_h: u32,
        src_gl_rect: [i32; 4],
        dst_gl_rect: [i32; 4],
        linear: bool,
    ) {
        let region = dst_topdown_region(dst_w, dst_h, dst_gl_rect);
        if region.is_empty() {
            return;
        }
        let (sx, sy, sw, sh) = (
            src_gl_rect[0] as f32,
            src_gl_rect[1] as f32,
            src_gl_rect[2] as f32,
            src_gl_rect[3] as f32,
        );
        let (dx, dy, dw, dh) = (
            dst_gl_rect[0] as f32,
            dst_gl_rect[1] as f32,
            dst_gl_rect[2] as f32,
            dst_gl_rect[3] as f32,
        );
        for py in region.y..region.y + region.h {
            let gl_y = dst_h as f32 - py as f32 - 0.5;
            let v = (gl_y - dy) / dh;
            let src_td_y = src_h as f32 - (sy + v * sh);
            for px in region.x..region.x + region.w {
                let gl_x = px as f32 + 0.5;
                let u = (gl_x - dx) / dw;
                let src_td_x = sx + u * sw;
                let rgba = if linear {
                    reference_bilinear_rgba8(src, src_w, src_h, src_td_x, src_td_y, src_srgb)
                } else {
                    reference_texel_rgba8(
                        src,
                        src_w,
                        src_h,
                        src_td_x.floor() as i64,
                        src_td_y.floor() as i64,
                        src_srgb,
                    )
                };
                let idx = (py as usize * dst_w as usize + px as usize) * 4;
                let out = reference_encode(rgba, dst_srgb);
                if let Some(slot) = dst.get_mut(idx..idx + 4) {
                    slot.copy_from_slice(&out);
                }
            }
        }
    }

    fn reference_texel_f32(src: &[f32], width: u32, height: u32, x: i64, y: i64) -> [f32; 4] {
        if x < 0 || y < 0 || x >= i64::from(width) || y >= i64::from(height) {
            return [0.0; 4];
        }
        let at = (y as usize * width as usize + x as usize) * 4;
        let Some(px) = src.get(at..at + 4) else {
            return [0.0; 4];
        };
        let Ok(px) = <&[f32; 4]>::try_from(px) else {
            return [0.0; 4];
        };
        *px
    }

    fn reference_bilinear_f32(src: &[f32], width: u32, height: u32, x: f32, y: f32) -> [f32; 4] {
        let cx = x - 0.5;
        let cy = y - 0.5;
        let x0f = cx.floor();
        let y0f = cy.floor();
        let fx = cx - x0f;
        let fy = cy - y0f;
        let x0 = x0f as i64;
        let y0 = y0f as i64;
        let c00 = reference_texel_f32(src, width, height, x0, y0);
        let c10 = reference_texel_f32(src, width, height, x0 + 1, y0);
        let c01 = reference_texel_f32(src, width, height, x0, y0 + 1);
        let c11 = reference_texel_f32(src, width, height, x0 + 1, y0 + 1);
        let top = [
            c00[0] + (c10[0] - c00[0]) * fx,
            c00[1] + (c10[1] - c00[1]) * fx,
            c00[2] + (c10[2] - c00[2]) * fx,
            c00[3] + (c10[3] - c00[3]) * fx,
        ];
        let bottom = [
            c01[0] + (c11[0] - c01[0]) * fx,
            c01[1] + (c11[1] - c01[1]) * fx,
            c01[2] + (c11[2] - c01[2]) * fx,
            c01[3] + (c11[3] - c01[3]) * fx,
        ];
        [
            top[0] + (bottom[0] - top[0]) * fy,
            top[1] + (bottom[1] - top[1]) * fy,
            top[2] + (bottom[2] - top[2]) * fy,
            top[3] + (bottom[3] - top[3]) * fy,
        ]
    }

    #[allow(clippy::too_many_arguments)]
    fn reference_f32_to_rgba8_blit(
        src: &[f32],
        src_w: u32,
        src_h: u32,
        dst: &mut [u8],
        dst_w: u32,
        dst_h: u32,
        src_gl_rect: [i32; 4],
        dst_gl_rect: [i32; 4],
        srgb: bool,
        linear: bool,
    ) {
        let region = dst_topdown_region(dst_w, dst_h, dst_gl_rect);
        if region.is_empty() {
            return;
        }
        let (sx, sy, sw, sh) = (
            src_gl_rect[0] as f32,
            src_gl_rect[1] as f32,
            src_gl_rect[2] as f32,
            src_gl_rect[3] as f32,
        );
        let (dx, dy, dw, dh) = (
            dst_gl_rect[0] as f32,
            dst_gl_rect[1] as f32,
            dst_gl_rect[2] as f32,
            dst_gl_rect[3] as f32,
        );
        for py in region.y..region.y + region.h {
            let gl_y = dst_h as f32 - py as f32 - 0.5;
            let v = (gl_y - dy) / dh;
            let src_td_y = src_h as f32 - (sy + v * sh);
            for px in region.x..region.x + region.w {
                let gl_x = px as f32 + 0.5;
                let u = (gl_x - dx) / dw;
                let src_td_x = sx + u * sw;
                let rgba = if linear {
                    reference_bilinear_f32(src, src_w, src_h, src_td_x, src_td_y)
                } else {
                    reference_texel_f32(
                        src,
                        src_w,
                        src_h,
                        src_td_x.floor() as i64,
                        src_td_y.floor() as i64,
                    )
                };
                let idx = (py as usize * dst_w as usize + px as usize) * 4;
                let out = reference_encode(rgba, srgb);
                if let Some(slot) = dst.get_mut(idx..idx + 4) {
                    slot.copy_from_slice(&out);
                }
            }
        }
    }

    fn rgba8_target(width: u32, height: u32, srgb: bool) -> RenderTarget {
        let format = if srgb {
            ColorFormat::Srgb8Alpha8
        } else {
            ColorFormat::Rgba8
        };
        let mut target =
            RenderTarget::with_colors(width, height, &[format], false, false).expect("target");
        if let Some(ColorPlane::Rgba8(px)) = target.colors[0].as_mut() {
            let (pixels, _) = px.bytes.as_chunks_mut::<4>();
            for (i, pixel) in pixels.iter_mut().enumerate() {
                let k = i as u32;
                pixel[0] = (k.wrapping_mul(37).wrapping_add(3) % 256) as u8;
                pixel[1] = (k.wrapping_mul(73).wrapping_add(29) % 256) as u8;
                pixel[2] = (k.wrapping_mul(131).wrapping_add(101) % 256) as u8;
                pixel[3] = (k.wrapping_mul(17).wrapping_add(200) % 256) as u8;
            }
        }
        target
    }

    fn f32_target(width: u32, height: u32) -> RenderTarget {
        let mut target =
            RenderTarget::with_colors(width, height, &[ColorFormat::Rgba32F], false, false)
                .expect("target");
        if let Some(ColorPlane::Rgba32F(buf)) = target.colors[0].as_mut() {
            let special = [
                f32::NAN,
                f32::INFINITY,
                f32::NEG_INFINITY,
                -0.0,
                0.0,
                0.0031308,
                1.0,
                2.0,
                -1.0,
                0.5 / 255.0,
                1.5 / 255.0,
                254.5 / 255.0,
                0.5,
                1e30,
                -1e30,
                f32::MIN_POSITIVE,
            ];
            for (i, slot) in Rc::make_mut(buf).iter_mut().enumerate() {
                let k = i as u32;
                *slot = if k.is_multiple_of(5) {
                    special[(k as usize / 5) % special.len()]
                } else {
                    f32::from_bits(k.wrapping_mul(0x9E37_79B9).wrapping_add(0x1234_5678))
                };
            }
        }
        target
    }

    #[test]
    fn byte_luts_match_reference_decode_encode() {
        for b in 0..=255u8 {
            let linear = b as f32 / 255.0;
            assert_eq!(
                LINEAR8_TO_SRGB8[usize::from(b)],
                reference_encode_byte(linear),
                "linear byte {b}"
            );
            assert_eq!(
                SRGB8_TO_LINEAR8[usize::from(b)],
                to_u8(reference_decode_byte(b)),
                "srgb byte {b}"
            );
            assert_eq!(
                reference_encode_byte(reference_decode_byte(b)),
                b,
                "srgb roundtrip {b}"
            );
        }
    }

    #[test]
    fn srgb_to_srgb_blits_match_reference() {
        let cases = [
            (5u32, 4u32, 5, 4, [0, 0, 5, 4], [0, 0, 5, 4], false),
            (5, 4, 5, 4, [0, 0, 5, 4], [0, 0, 5, 4], true),
            (5, 4, 5, 4, [0, 4, 5, -4], [0, 0, 5, 4], false),
            (5, 4, 5, 4, [0, 4, 5, -4], [0, 0, 5, 4], true),
            (5, 4, 5, 4, [5, 0, -5, 4], [0, 0, 5, 4], false),
            (5, 4, 5, 4, [5, 4, -5, -4], [0, 0, 5, 4], true),
            (5, 4, 5, 4, [0, 0, 5, 4], [0, 4, 5, -4], true),
            (5, 4, 9, 7, [0, 0, 5, 4], [0, 0, 9, 7], false),
            (5, 4, 9, 7, [0, 0, 5, 4], [0, 0, 9, 7], true),
            (4, 4, 2, 2, [0, 0, 4, 4], [0, 0, 2, 2], true),
        ];
        for (sw, sh, dw, dh, src_rect, dst_rect, linear) in cases {
            let src = rgba8_target(sw, sh, true);
            let mut dst = rgba8_target(dw, dh, true);
            let src_bytes = src.primary_rgba8().unwrap().to_vec();
            let mut expected = dst.primary_rgba8().unwrap().to_vec();
            reference_rgba8_blit(
                &src_bytes,
                true,
                sw,
                sh,
                &mut expected,
                true,
                dw,
                dh,
                src_rect,
                dst_rect,
                linear,
            );
            dst.blit_color_from(&src, 0, 0, src_rect, dst_rect, linear, None);
            assert_eq!(
                dst.primary_rgba8().unwrap(),
                expected.as_slice(),
                "{sw}x{sh}->{dw}x{dh} {src_rect:?}->{dst_rect:?} linear {linear}"
            );
        }
    }

    #[test]
    fn linear_srgb_rgba8_blits_match_reference() {
        let cases = [
            (5u32, 4u32, 5, 4, [0, 0, 5, 4], [0, 0, 5, 4], false),
            (5, 4, 5, 4, [0, 4, 5, -4], [0, 0, 5, 4], false),
            (5, 4, 5, 4, [5, 4, -5, -4], [0, 0, 5, 4], true),
            (5, 4, 9, 7, [0, 0, 5, 4], [0, 0, 9, 7], false),
            (5, 4, 9, 7, [0, 0, 5, 4], [0, 0, 9, 7], true),
            (4, 4, 2, 2, [0, 0, 4, 4], [0, 0, 2, 2], true),
        ];
        for (src_srgb, dst_srgb) in [(false, true), (true, false)] {
            for (sw, sh, dw, dh, src_rect, dst_rect, linear) in cases {
                let src = rgba8_target(sw, sh, src_srgb);
                let mut dst = rgba8_target(dw, dh, dst_srgb);
                let src_bytes = src.primary_rgba8().unwrap().to_vec();
                let mut expected = dst.primary_rgba8().unwrap().to_vec();
                reference_rgba8_blit(
                    &src_bytes,
                    src_srgb,
                    sw,
                    sh,
                    &mut expected,
                    dst_srgb,
                    dw,
                    dh,
                    src_rect,
                    dst_rect,
                    linear,
                );
                dst.blit_color_from(&src, 0, 0, src_rect, dst_rect, linear, None);
                assert_eq!(
                    dst.primary_rgba8().unwrap(),
                    expected.as_slice(),
                    "src {src_srgb} dst {dst_srgb} {sw}x{sh}->{dw}x{dh} linear {linear}"
                );
            }
        }
    }

    #[test]
    fn rgba32f_to_srgb_blits_match_reference() {
        let cases = [
            (7u32, 5u32, 7, 5, [0, 0, 7, 5], [0, 0, 7, 5], false),
            (7, 5, 7, 5, [1, 1, 4, 3], [0, 0, 4, 3], false),
            (6, 4, 6, 4, [0, 4, 6, -4], [0, 0, 6, 4], false),
            (6, 4, 6, 4, [6, 4, -6, -4], [0, 0, 6, 4], false),
            (4, 3, 7, 5, [0, 0, 4, 3], [0, 0, 7, 5], false),
            (4, 3, 7, 5, [0, 0, 4, 3], [0, 0, 7, 5], true),
        ];
        for (sw, sh, dw, dh, src_rect, dst_rect, linear) in cases {
            let src = f32_target(sw, sh);
            let mut dst = rgba8_target(dw, dh, true);
            let src_floats = match src.colors[0].as_ref().unwrap() {
                ColorPlane::Rgba32F(v) => v.as_ref().clone(),
                ColorPlane::Rgba8(_) => panic!("expected float plane"),
            };
            let mut expected = dst.primary_rgba8().unwrap().to_vec();
            reference_f32_to_rgba8_blit(
                &src_floats,
                sw,
                sh,
                &mut expected,
                dw,
                dh,
                src_rect,
                dst_rect,
                true,
                linear,
            );
            dst.blit_color_from(&src, 0, 0, src_rect, dst_rect, linear, None);
            assert_eq!(
                dst.primary_rgba8().unwrap(),
                expected.as_slice(),
                "{sw}x{sh}->{dw}x{dh} {src_rect:?}->{dst_rect:?} linear {linear}"
            );
        }
    }

    #[test]
    fn srgb_linear_downscale_averages_in_linear_space() {
        let mut src = rgba8_target(2, 1, true);
        if let Some(ColorPlane::Rgba8(px)) = src.colors[0].as_mut() {
            px.bytes[0..4].copy_from_slice(&[0, 0, 0, 255]);
            px.bytes[4..8].copy_from_slice(&[255, 255, 255, 255]);
        }
        let mut dst = rgba8_target(1, 1, true);
        dst.blit_color_from(&src, 0, 0, [0, 0, 2, 1], [0, 0, 1, 1], true, None);
        let out = dst.primary_rgba8().unwrap();
        let expected = reference_encode_byte(0.5);
        assert_eq!(out[0], expected, "linear average encodes to {expected}");
        assert_ne!(out[0], 128, "byte-space average would be 128");
        assert_eq!(out[3], 255);
    }

    #[test]
    fn deferred_clear_blit_materializes_outside_partial_region_and_discards_whole() {
        let (w, h) = (4u32, 4u32);
        let clear = [-0.0f32, 0.25, 0.5, 1.0];
        let src_color = [2.0f32, 3.0, 4.0, 5.0];
        let mut src =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], false, false).expect("src");
        src.clear_color_attachment(0, src_color, [true; 4], None);
        let mut dst =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], false, false).expect("dst");
        dst.enable_color0_f32_deferral();
        dst.clear_color_attachment(0, clear, [true; 4], None);
        assert!(dst.is_color0_f32_deferred());
        // A partial blit must materialize the deferred clear for untouched pixels.
        dst.blit_color_from(&src, 0, 0, [0, 0, 2, 2], [0, 0, 2, 2], false, None);
        assert!(!dst.is_color0_f32_deferred());
        let plane = dst.colors[0].as_ref().unwrap();
        for y in 0..h {
            for x in 0..w {
                let inside = x < 2 && y >= 2;
                let want = if inside { src_color } else { clear };
                let got = plane.read_rgba((y * w + x) as usize);
                for (ch, want) in want.iter().enumerate() {
                    assert_eq!(
                        got[ch].to_bits(),
                        want.to_bits(),
                        "partial ({x},{y}) channel {ch}"
                    );
                }
            }
        }
        // A whole-target blit drops the deferred clear without writing it first.
        dst.clear_color_attachment(0, clear, [true; 4], None);
        assert!(dst.is_color0_f32_deferred());
        let before_ptr = match dst.colors[0].as_ref().unwrap() {
            ColorPlane::Rgba32F(buf) => buf.as_ptr() as usize,
            ColorPlane::Rgba8(_) => panic!("expected float plane"),
        };
        dst.blit_color_from(&src, 0, 0, [0, 0, 4, 4], [0, 0, 4, 4], false, None);
        assert!(!dst.is_color0_f32_deferred());
        match dst.colors[0].as_ref().unwrap() {
            ColorPlane::Rgba32F(buf) => {
                assert_eq!(
                    buf.as_ptr() as usize,
                    before_ptr,
                    "whole blit copied the plane"
                );
                for px in buf.chunks_exact(4) {
                    for (ch, want) in src_color.iter().enumerate() {
                        assert_eq!(px[ch].to_bits(), want.to_bits(), "whole blit channel {ch}");
                    }
                }
            }
            ColorPlane::Rgba8(_) => panic!("expected float plane"),
        }
    }
}
