// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::geometry::{dst_topdown_region, rect_fits_plane, rect_in_bounds};
use super::lifecycle::{depth_plane_mut, RenderTarget};
use super::plane::{linear_to_srgb_u8, srgb_to_linear_u8, ColorPlane};
use super::state::Rect;
use std::rc::Rc;

/// Direct linear RGBA8 byte -> sRGB RGBA8 byte LUT for the RGB channels.
#[rustfmt::skip]
static LINEAR8_TO_SRGB8: [u8; 256] = [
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
static SRGB8_TO_LINEAR8: [u8; 256] = [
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

/// Source window and coordinate mapping for one blit, clipped to the read buffer.
#[derive(Clone, Copy)]
pub(super) struct BlitMapping {
    src_w: u32,
    src_h: u32,
    src_x0: f32,
    src_y0: f32,
    src_sw: f32,
    src_sh: f32,
    dst_x0: f32,
    dst_y0: f32,
    dst_dw: f32,
    dst_dh: f32,
    clip_x0: i32,
    clip_x1: i32,
    clip_y0: i32,
    clip_y1: i32,
    col_min: i32,
    col_max: i32,
    row_min: i32,
    row_max: i32,
}

impl BlitMapping {
    /// Builds the clipped source sampling window, or `None` when either rect is empty.
    pub(super) fn new(
        src_dims: (u32, u32),
        src_gl_rect: [i32; 4],
        dst_gl_rect: [i32; 4],
    ) -> Option<Self> {
        if dst_gl_rect[2] == 0 || dst_gl_rect[3] == 0 {
            return None;
        }
        let x0 = i64::from(src_gl_rect[0]);
        let y0 = i64::from(src_gl_rect[1]);
        let sw = i64::from(src_gl_rect[2]);
        let sh = i64::from(src_gl_rect[3]);
        let (nx0, nx1) = (x0.min(x0 + sw), x0.max(x0 + sw));
        let (ny0, ny1) = (y0.min(y0 + sh), y0.max(y0 + sh));
        let clip_x0 = nx0.max(0);
        let clip_x1 = nx1.min(i64::from(src_dims.0));
        let clip_y0 = ny0.max(0);
        let clip_y1 = ny1.min(i64::from(src_dims.1));
        if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
            return None;
        }
        let clip_x0 = clip_x0 as i32;
        let clip_x1 = clip_x1 as i32;
        let clip_y0 = clip_y0 as i32;
        let clip_y1 = clip_y1 as i32;
        let src_h = src_dims.1 as i32;
        Some(Self {
            src_w: src_dims.0,
            src_h: src_dims.1,
            src_x0: src_gl_rect[0] as f32,
            src_y0: src_gl_rect[1] as f32,
            src_sw: src_gl_rect[2] as f32,
            src_sh: src_gl_rect[3] as f32,
            dst_x0: dst_gl_rect[0] as f32,
            dst_y0: dst_gl_rect[1] as f32,
            dst_dw: dst_gl_rect[2] as f32,
            dst_dh: dst_gl_rect[3] as f32,
            clip_x0,
            clip_x1,
            clip_y0,
            clip_y1,
            col_min: clip_x0,
            col_max: clip_x1 - 1,
            row_min: src_h - clip_y1,
            row_max: src_h - clip_y0 - 1,
        })
    }

    /// Source GL x coordinate for one destination pixel center.
    #[inline(always)]
    fn source_gl_x(&self, gl_x: f32) -> f32 {
        self.src_x0 + ((gl_x - self.dst_x0) / self.dst_dw) * self.src_sw
    }

    /// Source GL y coordinate (bottom-up) for one destination pixel center.
    #[inline(always)]
    fn source_gl_y(&self, gl_y: f32) -> f32 {
        self.src_y0 + ((gl_y - self.dst_y0) / self.dst_dh) * self.src_sh
    }

    #[inline(always)]
    fn contains_x(&self, sx: f32) -> bool {
        sx >= self.clip_x0 as f32 && sx < self.clip_x1 as f32
    }

    #[inline(always)]
    fn contains_y(&self, sy: f32) -> bool {
        sy >= self.clip_y0 as f32 && sy < self.clip_y1 as f32
    }

    /// Top-down column and row of the NEAREST source texel for a valid source coordinate.
    #[inline(always)]
    fn nearest_texel(&self, sx: f32, sy: f32) -> (usize, usize) {
        let col = sx.floor() as usize;
        let gl_row = sy.floor() as i32;
        let row = (self.src_h as i32 - 1 - gl_row) as usize;
        (col, row)
    }

    /// Clamped bilinear tap indices and weights for a valid source coordinate.
    #[inline(always)]
    fn bilinear_indices(&self, sx: f32, sy: f32) -> (usize, usize, f32, usize, usize, f32) {
        let cx = sx - 0.5;
        let x0f = cx.floor();
        let fx = (cx - x0f).clamp(0.0, 1.0);
        let raw_x0 = x0f as i32;
        let x0 = raw_x0.clamp(self.col_min, self.col_max) as usize;
        let x1 = (raw_x0 + 1).clamp(self.col_min, self.col_max) as usize;
        let td_y = self.src_h as f32 - sy;
        let cy = td_y - 0.5;
        let y0f = cy.floor();
        let fy = (cy - y0f).clamp(0.0, 1.0);
        let raw_y0 = y0f as i32;
        let y0 = raw_y0.clamp(self.row_min, self.row_max) as usize;
        let y1 = (raw_y0 + 1).clamp(self.row_min, self.row_max) as usize;
        (x0, x1, fx, y0, y1, fy)
    }

    fn sample_nearest(&self, plane: &ColorPlane, sx: f32, sy: f32) -> [f32; 4] {
        let (col, row) = self.nearest_texel(sx, sy);
        plane.read_rgba(row * self.src_w as usize + col)
    }

    fn sample_bilinear(&self, plane: &ColorPlane, sx: f32, sy: f32) -> [f32; 4] {
        let (x0, x1, fx, y0, y1, fy) = self.bilinear_indices(sx, sy);
        let width = self.src_w as usize;
        let c00 = plane.read_rgba(y0 * width + x0);
        let c10 = plane.read_rgba(y0 * width + x1);
        let c01 = plane.read_rgba(y1 * width + x0);
        let c11 = plane.read_rgba(y1 * width + x1);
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
}

/// Source sampling window and coordinate mapping for one MSAA resolve.
#[derive(Clone, Copy)]
struct ResolveMap {
    src_x0: f32,
    src_y0: f32,
    src_sw: f32,
    src_sh: f32,
    dst_x0: f32,
    dst_y0: f32,
    dst_dw: f32,
    dst_dh: f32,
    dst_h: f32,
    src_w: u32,
    src_h_px: u32,
    clip_x0: f32,
    clip_x1: f32,
    clip_y0: f32,
    clip_y1: f32,
}

impl ResolveMap {
    /// Builds the clipped source sampling window, or `None` when either rect is empty.
    fn new(
        src_dims: (u32, u32),
        src_gl_rect: [i32; 4],
        dst_gl_rect: [i32; 4],
        dst_height: u32,
    ) -> Option<Self> {
        if src_gl_rect[2] == 0 || src_gl_rect[3] == 0 || dst_gl_rect[2] == 0 || dst_gl_rect[3] == 0
        {
            return None;
        }
        let sx0 = i64::from(src_gl_rect[0]);
        let sy0 = i64::from(src_gl_rect[1]);
        let sx1 = sx0 + i64::from(src_gl_rect[2]);
        let sy1 = sy0 + i64::from(src_gl_rect[3]);
        let clip_x0 = sx0.min(sx1).clamp(0, i64::from(src_dims.0));
        let clip_x1 = sx0.max(sx1).clamp(0, i64::from(src_dims.0));
        let clip_y0 = sy0.min(sy1).clamp(0, i64::from(src_dims.1));
        let clip_y1 = sy0.max(sy1).clamp(0, i64::from(src_dims.1));
        if clip_x0 >= clip_x1 || clip_y0 >= clip_y1 {
            return None;
        }
        Some(Self {
            src_x0: src_gl_rect[0] as f32,
            src_y0: src_gl_rect[1] as f32,
            src_sw: src_gl_rect[2] as f32,
            src_sh: src_gl_rect[3] as f32,
            dst_x0: dst_gl_rect[0] as f32,
            dst_y0: dst_gl_rect[1] as f32,
            dst_dw: dst_gl_rect[2] as f32,
            dst_dh: dst_gl_rect[3] as f32,
            dst_h: dst_height as f32,
            src_w: src_dims.0,
            src_h_px: src_dims.1,
            clip_x0: clip_x0 as f32,
            clip_x1: clip_x1 as f32,
            clip_y0: clip_y0 as f32,
            clip_y1: clip_y1 as f32,
        })
    }

    /// Source top-down `(col, row)` for one destination pixel, or `None` when clipped.
    #[inline(always)]
    fn source_pixel(&self, px: i32, py: i32) -> Option<(usize, usize)> {
        let gl_x = px as f32 + 0.5;
        let gl_y = self.dst_h - py as f32 - 0.5;
        let sx = self.src_x0 + ((gl_x - self.dst_x0) / self.dst_dw) * self.src_sw;
        let sy = self.src_y0 + ((gl_y - self.dst_y0) / self.dst_dh) * self.src_sh;
        if !(sx >= self.clip_x0 && sx < self.clip_x1 && sy >= self.clip_y0 && sy < self.clip_y1) {
            return None;
        }
        let col = sx.floor() as i64;
        let gl_row = sy.floor() as i64;
        let row = i64::from(self.src_h_px) - 1 - gl_row;
        if col < 0 || col >= i64::from(self.src_w) || row < 0 || row >= i64::from(self.src_h_px) {
            return None;
        }
        Some((col as usize, row as usize))
    }
}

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
        let Some(src_plane) = src.colors.get(src_att).and_then(Option::as_ref) else {
            return;
        };
        let scissor = self.gl_scissor_to_topdown(gl_scissor);
        let region = dst_topdown_region(self.width, self.height, dst_gl_rect).intersect(scissor);
        if region.is_empty() {
            return;
        }
        let src_dims = (src.width, src.height);
        let dst_dims = (self.width, self.height);
        let Some(mapping) = BlitMapping::new(src_dims, src_gl_rect, dst_gl_rect) else {
            return;
        };
        self.clean.invalidate_color0();
        self.mark_frame_dirty(region);
        let Some(Some(dst_plane)) = self.colors.get_mut(dst_att).map(Option::as_mut) else {
            return;
        };
        // Equal-size rects sample exact texel centres, flipped or not, so row copies apply.
        let same_size = src_gl_rect[2] != 0
            && src_gl_rect[3] != 0
            && i64::from(src_gl_rect[2]).abs() == i64::from(dst_gl_rect[2]).abs()
            && i64::from(src_gl_rect[3]).abs() == i64::from(dst_gl_rect[3]).abs();
        if (!linear || same_size)
            && blit_1to1_copy(
                src_plane,
                dst_plane,
                src_dims,
                dst_dims,
                src_gl_rect,
                dst_gl_rect,
                region,
            )
        {
            return;
        }
        if linear
            && blit_linear_2x_if_exact(
                src_plane,
                dst_plane,
                src_dims,
                dst_dims,
                src_gl_rect,
                dst_gl_rect,
                region,
            )
        {
            return;
        }
        blit_color_from_generic(src_plane, dst_plane, dst_dims, region, linear, &mapping);
    }

    /// Resolves color samples from `slices` into this target's `dst_att`.
    #[allow(clippy::too_many_arguments)]
    pub fn resolve_color_from(
        &mut self,
        slices: &[&RenderTarget],
        src_att: usize,
        dst_att: usize,
        src_gl_rect: [i32; 4],
        dst_gl_rect: [i32; 4],
        gl_scissor: Option<Rect>,
        force_opaque_alpha: bool,
        is_integer: bool,
    ) {
        let Some(src0) = slices.first() else {
            return;
        };
        if slices.len() == 1 || is_integer {
            self.blit_color_from(
                src0,
                src_att,
                dst_att,
                src_gl_rect,
                dst_gl_rect,
                false,
                gl_scissor,
            );
            if force_opaque_alpha {
                let scissor = self.gl_scissor_to_topdown(gl_scissor);
                let region =
                    dst_topdown_region(self.width, self.height, dst_gl_rect).intersect(scissor);
                self.force_opaque_alpha_rect(region);
            }
            return;
        }
        if src0.colors.get(src_att).and_then(Option::as_ref).is_none() {
            return;
        }
        let scissor = self.gl_scissor_to_topdown(gl_scissor);
        let dst_region =
            dst_topdown_region(self.width, self.height, dst_gl_rect).intersect(scissor);
        if dst_region.is_empty() {
            return;
        }
        let Some(mapping) = ResolveMap::new(
            (src0.width, src0.height),
            src_gl_rect,
            dst_gl_rect,
            self.height,
        ) else {
            return;
        };
        let Some(dst_plane_meta) = self.colors.get(dst_att).and_then(Option::as_ref) else {
            return;
        };
        let dst_is_rgba8 = matches!(dst_plane_meta, ColorPlane::Rgba8(_));
        let dst_srgb = matches!(dst_plane_meta, ColorPlane::Rgba8(px) if px.srgb);
        let same_dims = slices
            .iter()
            .all(|s| s.width == src0.width && s.height == src0.height);
        let all_rgba8 = dst_is_rgba8
            && same_dims
            && slices.iter().all(|s| {
                matches!(
                    s.colors.get(src_att).and_then(Option::as_ref),
                    Some(ColorPlane::Rgba8(px)) if px.srgb == dst_srgb
                )
            });
        self.clean.invalidate_color0();
        self.mark_frame_dirty(dst_region);
        let dst_stride = self.width as usize;
        let src_stride = src0.width as usize;
        let Some(Some(dst_plane)) = self.colors.get_mut(dst_att).map(Option::as_mut) else {
            return;
        };
        if all_rgba8 {
            let ColorPlane::Rgba8(dst) = dst_plane else {
                return;
            };
            let mut src_bytes: Vec<&[u8]> = Vec::with_capacity(slices.len());
            for slice in slices {
                if let Some(ColorPlane::Rgba8(px)) =
                    slice.colors.get(src_att).and_then(Option::as_ref)
                {
                    src_bytes.push(px.as_bytes());
                }
            }
            for py in dst_region.y..dst_region.y + dst_region.h {
                for px in dst_region.x..dst_region.x + dst_region.w {
                    let Some((col, row)) = mapping.source_pixel(px, py) else {
                        continue;
                    };
                    let src_at = (row * src_stride + col) * 4;
                    let dst_at = (py as usize * dst_stride + px as usize) * 4;
                    let Some(out) = avg_rgba8(&src_bytes, src_at, dst_srgb, force_opaque_alpha)
                    else {
                        continue;
                    };
                    if let Some(slot) = dst.bytes.get_mut(dst_at..dst_at + 4) {
                        slot.copy_from_slice(&out);
                    }
                }
            }
            return;
        }
        for py in dst_region.y..dst_region.y + dst_region.h {
            for px in dst_region.x..dst_region.x + dst_region.w {
                let Some((col, row)) = mapping.source_pixel(px, py) else {
                    continue;
                };
                let dst_idx = py as usize * dst_stride + px as usize;
                let mut sum = [0.0f32; 4];
                let mut count = 0u32;
                for slice in slices {
                    let Some(plane) = slice.colors.get(src_att).and_then(Option::as_ref) else {
                        continue;
                    };
                    let idx = row * slice.width as usize + col;
                    let rgba = plane.read_rgba(idx);
                    for (c, slot) in sum.iter_mut().enumerate() {
                        *slot += rgba[c];
                    }
                    count += 1;
                }
                if count == 0 {
                    continue;
                }
                let n_f = count as f32;
                let avg = [
                    sum[0] / n_f,
                    sum[1] / n_f,
                    sum[2] / n_f,
                    if force_opaque_alpha {
                        1.0
                    } else {
                        sum[3] / n_f
                    },
                ];
                dst_plane.write_rgba(dst_idx, avg, [true; 4]);
            }
        }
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
        let Some(mapping) = BlitMapping::new((src.width, src.height), src_gl_rect, dst_gl_rect)
        else {
            return;
        };
        self.materialize_depth();
        self.clean.invalidate_depth();
        self.invalidate_hiz();
        let Some(dst_depth) = depth_plane_mut(&mut self.depth) else {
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
            &mapping,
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
        let Some(mapping) = BlitMapping::new((src.width, src.height), src_gl_rect, dst_gl_rect)
        else {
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
            &mapping,
        );
    }
}

/// Averages RGBA8 samples at `at`: linear light re-encoded to sRGB, or rounded bytes.
fn avg_rgba8(src: &[&[u8]], at: usize, srgb: bool, force_opaque: bool) -> Option<[u8; 4]> {
    let (mut rgb, mut alpha, mut count) = ([0.0f32; 3], 0u32, 0u32);
    for bytes in src {
        let Some(p) = bytes.get(at..at + 4) else {
            continue;
        };
        for (c, slot) in rgb.iter_mut().enumerate() {
            let v = if srgb {
                srgb_to_linear_u8(p[c])
            } else {
                f32::from(p[c])
            };
            *slot += v;
        }
        alpha += u32::from(p[3]);
        count += 1;
    }
    if count == 0 {
        return None;
    }
    let half = count / 2;
    let a = if force_opaque {
        255
    } else {
        ((alpha + half) / count) as u8
    };
    if srgb {
        let n = count as f32;
        let enc = |v: f32| linear_to_srgb_u8(v / n);
        return Some([enc(rgb[0]), enc(rgb[1]), enc(rgb[2]), a]);
    }
    let avg = |v: f32| ((v as u32 + half) / count) as u8;
    Some([avg(rgb[0]), avg(rgb[1]), avg(rgb[2]), a])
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

/// Walks every mapped row span, calling `f` with its source and destination spans.
fn for_each_row<T: Copy, U>(
    src: &[T],
    dst: &mut [U],
    map: &Blit1To1,
    mut f: impl FnMut(&[T], &mut [U]),
) -> bool {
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
        f(src_row, dst_row);
    }
    true
}

/// Copies RGBA rows through `Blit1To1`, reversing each row when `flip_x` is set.
fn copy_rows<T: Copy>(src: &[T], dst: &mut [T], map: &Blit1To1) -> bool {
    for_each_row(src, dst, map, |src_row, dst_row| {
        if map.flip_x {
            let (src_px, _) = src_row.as_chunks::<4>();
            let (dst_px, _) = dst_row.as_chunks_mut::<4>();
            for (dst_px, src_px) in dst_px.iter_mut().zip(src_px.iter().rev()) {
                *dst_px = *src_px;
            }
        } else {
            dst_row.copy_from_slice(src_row);
        }
    })
}

/// Converts RGBA8 rows through one byte LUT, leaving alpha verbatim.
fn convert_rgba8_rows(src: &[u8], dst: &mut [u8], map: &Blit1To1, lut: &[u8; 256]) -> bool {
    for_each_row(src, dst, map, |src_row, dst_row| {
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
    })
}

/// Maps one RGB pixel through `lut`, copying alpha unchanged.
#[inline(always)]
fn write_lut_pixel(dst: &mut [u8; 4], src: &[u8; 4], lut: &[u8; 256]) {
    dst[0] = lut[usize::from(src[0])];
    dst[1] = lut[usize::from(src[1])];
    dst[2] = lut[usize::from(src[2])];
    dst[3] = src[3];
}

/// Copies an exact 1:1 rect when both planes share storage, converting RGBA8 encoding
/// with a byte LUT; `false` when the pair needs the generic per-pixel loop.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_1to1_copy(
    src_plane: &ColorPlane,
    dst_plane: &mut ColorPlane,
    src_dims: (u32, u32),
    dst_dims: (u32, u32),
    src_gl_rect: [i32; 4],
    dst_gl_rect: [i32; 4],
    region: Rect,
) -> bool {
    let Some(map) = blit_1to1_plan(src_dims, dst_dims, src_gl_rect, dst_gl_rect, region) else {
        return false;
    };
    match (src_plane, dst_plane) {
        (ColorPlane::Rgba8(src), ColorPlane::Rgba8(dst)) => match (src.srgb, dst.srgb) {
            (false, false) | (true, true) => copy_rows(&src.bytes, &mut dst.bytes, &map),
            (false, true) => {
                convert_rgba8_rows(&src.bytes, &mut dst.bytes, &map, &LINEAR8_TO_SRGB8)
            }
            (true, false) => {
                convert_rgba8_rows(&src.bytes, &mut dst.bytes, &map, &SRGB8_TO_LINEAR8)
            }
        },
        (ColorPlane::Rgba32F(src), ColorPlane::Rgba32F(dst)) => {
            copy_rows(src, Rc::make_mut(dst).as_mut_slice(), &map)
        }
        (ColorPlane::Rgba16F(src), ColorPlane::Rgba16F(dst)) => {
            copy_rows(src, Rc::make_mut(dst).as_mut_slice(), &map)
        }
        _ => false,
    }
}

/// Generic per-pixel color blit for every format and filter pair.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_color_from_generic(
    src_plane: &ColorPlane,
    dst_plane: &mut ColorPlane,
    dst_dims: (u32, u32),
    region: Rect,
    linear: bool,
    mapping: &BlitMapping,
) {
    let (dst_width, dst_height) = dst_dims;
    let row_stride = dst_width as usize;
    for py in region.y..region.y + region.h {
        let gl_y = dst_height as f32 - py as f32 - 0.5;
        let sy = mapping.source_gl_y(gl_y);
        if !mapping.contains_y(sy) {
            continue;
        }
        for px in region.x..region.x + region.w {
            let gl_x = px as f32 + 0.5;
            let sx = mapping.source_gl_x(gl_x);
            if !mapping.contains_x(sx) {
                continue;
            }
            let rgba = if linear {
                mapping.sample_bilinear(src_plane, sx, sy)
            } else {
                mapping.sample_nearest(src_plane, sx, sy)
            };
            let idx = py as usize * row_stride + px as usize;
            dst_plane.write_rgba(idx, rgba, [true; 4]);
        }
    }
}

/// Runs the full-plane exact 2x bilinear RGBA8 path when the blit matches it exactly.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn blit_linear_2x_if_exact(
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
    if src.srgb || dst.srgb {
        return false;
    }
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
    if src.as_bytes().len() != src_len || dst.bytes.len() != dst_len {
        return false;
    }
    blit_linear_2x_plane(
        src.as_bytes(),
        dst.bytes.as_mut_slice(),
        src_w as usize,
        src_h as usize,
    );
    true
}

/// Full-plane exact 2x bilinear RGBA8 upscale with constant 64/192 fixed-point weights.
#[inline(never)]
fn blit_linear_2x_plane(src: &[u8], dst: &mut [u8], src_w: usize, src_h: usize) {
    if src_w == 0 || src_h == 0 {
        return;
    }
    let (sw, sh) = (src_w as i32, src_h as i32);
    let texel = |x: i32, y: i32| -> [u8; 4] {
        let col = x.clamp(0, sw - 1) as usize;
        let row = y.clamp(0, sh - 1) as usize;
        let at = (row * src_w + col) * 4;
        let px = &src[at..at + 4];
        [px[0], px[1], px[2], px[3]]
    };
    let blend = |a: [u8; 4], b: [u8; 4], w1: u32| -> [u8; 4] {
        let w0 = 256 - w1;
        let mut out = [0u8; 4];
        for ch in 0..4 {
            let sum = u32::from(a[ch]) * w0 + u32::from(b[ch]) * w1 + 128;
            out[ch] = (sum >> 8) as u8;
        }
        out
    };
    for py in 0..sh * 2 {
        let wy1 = if py % 2 == 0 { 192 } else { 64 };
        let y0 = if py % 2 == 0 { py / 2 - 1 } else { py / 2 };
        for px in 0..sw * 2 {
            let wx1 = if px % 2 == 0 { 192 } else { 64 };
            let x0 = if px % 2 == 0 { px / 2 - 1 } else { px / 2 };
            let top = blend(texel(x0, y0), texel(x0 + 1, y0), wx1);
            let bot = blend(texel(x0, y0 + 1), texel(x0 + 1, y0 + 1), wx1);
            let out = blend(top, bot, wy1);
            let at = (py as usize * src_w * 2 + px as usize) * 4;
            if let Some(slot) = dst.get_mut(at..at + 4) {
                slot.copy_from_slice(&out);
            }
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
    _src_gl_rect: [i32; 4],
    _dst_gl_rect: [i32; 4],
    region: Rect,
    mapping: &BlitMapping,
) {
    let src_stride = src_dims.0 as usize;
    let dst_stride = dst_dims.0 as usize;
    for py in region.y..region.y + region.h {
        let gl_y = dst_dims.1 as f32 - py as f32 - 0.5;
        let sy = mapping.source_gl_y(gl_y);
        if !mapping.contains_y(sy) {
            continue;
        }
        for px in region.x..region.x + region.w {
            let gl_x = px as f32 + 0.5;
            let sx = mapping.source_gl_x(gl_x);
            if !mapping.contains_x(sx) {
                continue;
            }
            let (col, row) = mapping.nearest_texel(sx, sy);
            let dst_at = py as usize * dst_stride + px as usize;
            let (Some(&texel), Some(slot)) = (src.get(row * src_stride + col), dst.get_mut(dst_at))
            else {
                continue;
            };
            *slot = texel;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::plane::to_u8;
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
        let x = x.clamp(0, i64::from(width) - 1);
        let y = y.clamp(0, i64::from(height) - 1);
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
            let src_gl_y = sy + ((gl_y - dy) / dh) * sh;
            if src_gl_y < 0.0 || src_gl_y >= src_h as f32 {
                continue;
            }
            let src_td_y = src_h as f32 - src_gl_y;
            for px in region.x..region.x + region.w {
                let gl_x = px as f32 + 0.5;
                let src_gl_x = sx + ((gl_x - dx) / dw) * sw;
                if src_gl_x < 0.0 || src_gl_x >= src_w as f32 {
                    continue;
                }
                let src_td_x = src_gl_x;
                let rgba = if linear {
                    reference_bilinear_rgba8(src, src_w, src_h, src_td_x, src_td_y, src_srgb)
                } else {
                    let gl_row = src_gl_y.floor() as i64;
                    reference_texel_rgba8(
                        src,
                        src_w,
                        src_h,
                        src_gl_x.floor() as i64,
                        i64::from(src_h) - 1 - gl_row,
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
        let x = x.clamp(0, i64::from(width) - 1);
        let y = y.clamp(0, i64::from(height) - 1);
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
            let src_gl_y = sy + ((gl_y - dy) / dh) * sh;
            if src_gl_y < 0.0 || src_gl_y >= src_h as f32 {
                continue;
            }
            let src_td_y = src_h as f32 - src_gl_y;
            for px in region.x..region.x + region.w {
                let gl_x = px as f32 + 0.5;
                let src_gl_x = sx + ((gl_x - dx) / dw) * sw;
                if src_gl_x < 0.0 || src_gl_x >= src_w as f32 {
                    continue;
                }
                let src_td_x = src_gl_x;
                let rgba = if linear {
                    reference_bilinear_f32(src, src_w, src_h, src_td_x, src_td_y)
                } else {
                    let gl_row = src_gl_y.floor() as i64;
                    reference_texel_f32(
                        src,
                        src_w,
                        src_h,
                        src_gl_x.floor() as i64,
                        i64::from(src_h) - 1 - gl_row,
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
                ColorPlane::Rgba8(_) | ColorPlane::Rgba16F(_) => panic!("expected float plane"),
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
}
