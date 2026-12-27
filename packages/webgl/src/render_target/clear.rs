// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::geometry::{is_full_rect, rect_fits_plane, row_span};
use super::lifecycle::{depth_plane_mut, RenderTarget};
use super::plane::{srgb_pack, to_u8, ColorPlane, TileClean, TILE_CLEAN_SIZE};
use super::state::Rect;
use crate::texture::f32_to_f16;
use std::rc::Rc;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{
    f32x4_extract_lane, f32x4_splat, i32x4, i32x4_splat, u64x2, u64x2_extract_lane, v128_or,
};

impl RenderTarget {
    /// Clears every allocated color attachment inside the scissor, honoring the mask.
    pub fn clear_color(&mut self, rgba: [f32; 4], mask: [bool; 4], gl_scissor: Option<Rect>) {
        for attachment in 0..self.colors.len() {
            if self.colors[attachment].is_some() {
                self.clear_color_attachment(attachment, rgba, mask, gl_scissor);
            }
        }
    }

    /// Clears one color attachment, as `glClearBufferfv(COLOR, index, ...)` does.
    pub fn clear_color_attachment(
        &mut self,
        attachment: usize,
        rgba: [f32; 4],
        mask: [bool; 4],
        gl_scissor: Option<Rect>,
    ) {
        if mask == [false; 4] {
            return;
        }
        let rect = self.gl_scissor_to_topdown(gl_scissor);
        let whole = mask == [true; 4] && is_full_rect(self.width, self.height, rect);
        let kind: usize = match self.colors.get(attachment) {
            Some(Some(ColorPlane::Rgba8(px))) if !px.srgb && mask == [true; 4] => 0,
            Some(Some(ColorPlane::Rgba32F(_))) => 1,
            Some(Some(ColorPlane::Rgba16F(_))) => 2,
            _ => 3,
        };
        COLOR_CLEAR[kind](self, attachment, rgba, mask, rect, whole);
    }

    /// Clears one RGBA32F attachment, skipping a whole-plane clear at the stored clean value.
    #[inline(never)]
    fn clear_color_attachment_rgba32f(
        &mut self,
        attachment: usize,
        rgba: [f32; 4],
        mask: [bool; 4],
        rect: Rect,
        whole: bool,
    ) {
        let width = self.width;
        let height = self.height;
        let bits = rgba.map(f32::to_bits);
        let skip = attachment == 0
            && mask == [true; 4]
            && whole
            && self.clean.color0_all_clean_f32(width, height, bits);
        {
            let Some(Some(ColorPlane::Rgba32F(buf))) = self.colors.get_mut(attachment) else {
                return;
            };
            if !skip {
                clear_color_rgba32f(
                    Rc::make_mut(buf).as_mut_slice(),
                    width,
                    height,
                    rect,
                    rgba,
                    mask,
                );
            }
        }
        if attachment == 0 && !skip {
            if mask == [true; 4] && whole {
                self.clean.set_color0_all_f32(width, height, bits);
            } else {
                self.clean.invalidate_color0();
            }
        }
        // A clear writes pixels just as a draw does, so the frame rect must include it.
        self.mark_frame_dirty_xywh(rect.x, rect.y, rect.w, rect.h);
    }

    /// Common unmasked linear RGBA8 clear: fill the rect and update tile state.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn clear_color_rgba8_common(
        &mut self,
        attachment: usize,
        width: u32,
        height: u32,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        packed: u32,
        whole: bool,
    ) {
        let packed = packed.to_le_bytes();
        if attachment == 0 && whole && self.clean.color0_all_clean_u8(width, height, packed) {
            self.mark_frame_dirty_xywh(x, y, w, h);
            return;
        }
        let rect = Rect { x, y, w, h };
        let Some(Some(ColorPlane::Rgba8(px))) = self.colors.get_mut(attachment) else {
            return;
        };
        if attachment == 0 && whole {
            self.clean.set_color0_all(width, height, packed);
        }
        fill_rgba8_rect(&mut px.bytes, width, height, rect, packed);
        if attachment == 0 && !whole {
            self.clean.invalidate_color0();
        }
        // A clear writes pixels just as a draw does, so the frame rect must include it.
        self.mark_frame_dirty_xywh(x, y, w, h);
    }

    /// Outlined non-common color clear: masked, sRGB, RGBA32F, or missing planes.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn clear_color_attachment_slow(
        &mut self,
        attachment: usize,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        mask: [bool; 4],
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        whole: bool,
    ) {
        let rgba = [r, g, b, a];
        let rect = Rect { x, y, w, h };
        let width = self.width;
        let height = self.height;
        let mut color0_clean = None;
        {
            let Some(Some(plane)) = self.colors.get_mut(attachment) else {
                return;
            };
            match plane {
                ColorPlane::Rgba8(px) if px.srgb => {
                    // An sRGB plane stores encoded RGB, so a linear clear must encode too.
                    clear_color_rgba8_srgb(&mut px.bytes, width, height, rect, rgba, mask);
                }
                ColorPlane::Rgba8(px) => {
                    let packed = rgba.map(to_u8);
                    if mask == [true; 4] {
                        fill_rgba8_rect(&mut px.bytes, width, height, rect, packed);
                        if whole {
                            color0_clean = Some(packed);
                        }
                    } else {
                        clear_color_rgba8_masked(&mut px.bytes, width, height, rect, packed, mask);
                    }
                }
                ColorPlane::Rgba16F(buf) => clear_color_rgba16f(
                    Rc::make_mut(buf).as_mut_slice(),
                    width,
                    height,
                    rect,
                    rgba,
                    mask,
                ),
                ColorPlane::Rgba32F(buf) => clear_color_rgba32f(
                    Rc::make_mut(buf).as_mut_slice(),
                    width,
                    height,
                    rect,
                    rgba,
                    mask,
                ),
            }
        }
        if attachment == 0 {
            match color0_clean {
                Some(val) => self.clean.set_color0_all(width, height, val),
                None => self.clean.invalidate_color0(),
            }
        }
        // A clear writes pixels just as a draw does, so the frame rect must include it.
        self.mark_frame_dirty_xywh(x, y, w, h);
    }

    /// Clears depth to `depth` (clamped to 0..1) when `depth_mask` is set.
    pub fn clear_depth(&mut self, depth: f32, depth_mask: bool, gl_scissor: Option<Rect>) {
        if !depth_mask {
            return;
        }
        let rect = self.gl_scissor_to_topdown(gl_scissor);
        let width = self.width;
        let height = self.height;
        if self.depth.is_none() || !rect_fits_plane(width, height, rect) {
            return;
        }
        if gl_scissor.is_none() {
            // A whole-plane clear only records the value; `load_tile` fills clean tiles from
            // it and `materialize_depth` writes the backing plane when a reader needs it.
            self.clean.set_depth_all(width, height, depth);
            self.clean.depth_deferred = true;
            let value = self.clean.depth_val;
            self.set_hiz_all(value);
            return;
        }
        let clamped = depth.clamp(0.0, 1.0);
        let all_clean =
            TileClean::all_clean(&self.clean.depth, self.clean.tiles_x, self.clean.tiles_y)
                && clamped.to_bits() == self.clean.depth_val.to_bits();
        self.materialize_depth();
        if !all_clean {
            if let Some(buf) = depth_plane_mut(&mut self.depth) {
                fill_plane_f32(buf, width, height, rect, clamped);
            }
        }
        self.clean.invalidate_depth();
        self.invalidate_hiz();
    }

    /// Clears stencil to `val`, writing only the bits in `write_mask`.
    pub fn clear_stencil(&mut self, val: u8, write_mask: u8, gl_scissor: Option<Rect>) {
        if write_mask == 0 {
            return;
        }
        let rect = self.gl_scissor_to_topdown(gl_scissor);
        let width = self.width;
        let height = self.height;
        if self.stencil.is_none() || !rect_fits_plane(width, height, rect) {
            return;
        }
        if gl_scissor.is_none() && write_mask == 0xFF {
            // A whole-plane clear only records the value; see `clear_depth`.
            self.clean.set_stencil_all(width, height, val);
            self.clean.stencil_deferred = true;
            return;
        }
        self.materialize_stencil();
        let Some(buf) = self.stencil.as_mut() else {
            return;
        };
        if write_mask == 0xFF {
            fill_plane(buf, width, height, rect.x, rect.y, rect.w, rect.h, val);
        } else {
            clear_stencil_masked(buf, width, rect.x, rect.y, rect.w, rect.h, val, write_mask);
        }
        self.clean.invalidate_stencil();
    }
}

/// Clear-kernel dispatch: a runtime-indexed table keeps wasm-opt's single-caller inliner
/// from pulling the masked/sRGB path into the RGBA8 and RGBA32F clear frames.
type ColorClearFn = for<'a> fn(&'a mut RenderTarget, usize, [f32; 4], [bool; 4], Rect, bool);

const COLOR_CLEAR: [ColorClearFn; 4] = [
    clear_kernel_rgba8,
    clear_kernel_rgba32f,
    clear_kernel_rgba16f,
    clear_kernel_slow,
];

fn clear_kernel_rgba8(
    target: &mut RenderTarget,
    attachment: usize,
    rgba: [f32; 4],
    _mask: [bool; 4],
    rect: Rect,
    whole: bool,
) {
    let packed = u32::from_le_bytes(rgba.map(to_u8));
    let (width, height) = (target.width, target.height);
    target.clear_color_rgba8_common(
        attachment, width, height, rect.x, rect.y, rect.w, rect.h, packed, whole,
    );
}

fn clear_kernel_rgba32f(
    target: &mut RenderTarget,
    attachment: usize,
    rgba: [f32; 4],
    mask: [bool; 4],
    rect: Rect,
    whole: bool,
) {
    target.clear_color_attachment_rgba32f(attachment, rgba, mask, rect, whole);
}

fn clear_kernel_rgba16f(
    target: &mut RenderTarget,
    attachment: usize,
    rgba: [f32; 4],
    mask: [bool; 4],
    rect: Rect,
    _whole: bool,
) {
    let (width, height) = (target.width, target.height);
    let Some(Some(ColorPlane::Rgba16F(buf))) = target.colors.get_mut(attachment) else {
        return;
    };
    clear_color_rgba16f(
        Rc::make_mut(buf).as_mut_slice(),
        width,
        height,
        rect,
        rgba,
        mask,
    );
    if attachment == 0 {
        target.clean.invalidate_color0();
    }
    target.mark_frame_dirty_xywh(rect.x, rect.y, rect.w, rect.h);
}

fn clear_kernel_slow(
    target: &mut RenderTarget,
    attachment: usize,
    rgba: [f32; 4],
    mask: [bool; 4],
    rect: Rect,
    whole: bool,
) {
    target.clear_color_attachment_slow(
        attachment, rgba[0], rgba[1], rgba[2], rgba[3], mask, rect.x, rect.y, rect.w, rect.h, whole,
    );
}

/// Sets the alpha byte of every RGBA8 pixel to 255, four pixels per vector step.
pub(super) fn fill_alpha_255(bytes: &mut [u8]) {
    let (chunks, tail) = bytes.as_chunks_mut::<16>();
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let opaque = i32x4_splat(0xFF00_0000_u32 as i32);
        for chunk in chunks {
            // Two `u64` halves are one `v128`; the safe round trip keeps the load/store at the
            // slice's 1-byte alignment instead of asserting a 16-byte-aligned pointer.
            let (halves, _) = chunk.as_chunks_mut::<8>();
            let pixels = u64x2(u64::from_le_bytes(halves[0]), u64::from_le_bytes(halves[1]));
            let out = v128_or(pixels, opaque);
            halves[0] = u64x2_extract_lane::<0>(out).to_le_bytes();
            halves[1] = u64x2_extract_lane::<1>(out).to_le_bytes();
        }
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    for chunk in chunks {
        // Four LE `u32` pixels per step: OR-ing the high byte sets each alpha to 255.
        for px in chunk.as_chunks_mut::<4>().0 {
            *px = (u32::from_le_bytes(*px) | 0xFF00_0000).to_le_bytes();
        }
    }
    for px in tail.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
}

/// Minimum span where aligned vector pattern stores beat byte or doubling copies.
pub(super) const PATTERN_COPY_MIN_BYTES: usize = 64 * 1024;

/// Minimum float span where the aligned vector fill beats the scalar slice fill.
const VECTOR_FILL_MIN_F32: usize = 16;

/// Builds the four-lane float splat through a SIMD lane round trip.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(never)]
fn f32_splat(value: f32) -> [f32; 4] {
    let v = f32x4_splat(value);
    [
        f32x4_extract_lane::<0>(v),
        f32x4_extract_lane::<1>(v),
        f32x4_extract_lane::<2>(v),
        f32x4_extract_lane::<3>(v),
    ]
}

/// Builds the four-lane float splat on targets without SIMD128.
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn f32_splat(value: f32) -> [f32; 4] {
    [value; 4]
}

/// Repeats one float over a span with 16-byte-aligned vector stores.
#[inline(never)]
fn fill_f32_bulk(span: &mut [f32], value: f32) {
    let addr = span.as_ptr() as usize;
    let pre = (((16 - (addr & 15)) & 15) / 4).min(span.len());
    let (head, rest) = span.split_at_mut(pre);
    match pre {
        0 => {}
        1 => head[0] = value,
        2 => {
            head[0] = value;
            head[1] = value;
        }
        _ => {
            head[0] = value;
            head[1] = value;
            head[2] = value;
        }
    }
    let splat = f32_splat(value);
    let (quads, tail) = rest.as_chunks_mut::<4>();
    quads.fill(splat);
    match tail.len() {
        0 => {}
        1 => tail[0] = value,
        2 => {
            tail[0] = value;
            tail[1] = value;
        }
        _ => {
            tail[0] = value;
            tail[1] = value;
            tail[2] = value;
        }
    }
}

/// Fills a float span with the aligned vector path once it is long enough.
#[inline(always)]
pub(super) fn fill_f32_span(span: &mut [f32], value: f32) {
    if span.len() >= VECTOR_FILL_MIN_F32 {
        fill_f32_bulk(span, value);
    } else {
        span.fill(value);
    }
}

/// Fills the scissored `rect` of an f32 plane.
#[inline(never)]
pub(super) fn fill_plane_f32(buf: &mut [f32], width: u32, height: u32, rect: Rect, value: f32) {
    let full = is_full_rect(width, height, rect);
    let band = rect.x == 0 && rect.w == width as i32;
    if full || band {
        let (start, end) = if full {
            (0, width as usize * height as usize)
        } else {
            let start = rect.y as usize * width as usize;
            (start, start + rect.h as usize * width as usize)
        };
        if let Some(span) = buf.get_mut(start..end) {
            fill_f32_span(span, value);
        }
        return;
    }
    for py in rect.y..rect.y + rect.h {
        let (start, end) = row_span(width, rect, py, 1);
        if let Some(row) = buf.get_mut(start..end) {
            fill_f32_span(row, value);
        }
    }
}

/// Fills `rect` of a one-element-per-pixel plane, one `fill` per row otherwise.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn fill_plane<T: Copy>(
    buf: &mut [T],
    width: u32,
    height: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    value: T,
) {
    let rect = Rect { x, y, w, h };
    if is_full_rect(width, height, rect) {
        buf.fill(value);
        return;
    }
    for py in y..y + h {
        let (start, end) = row_span(width, rect, py, 1);
        if let Some(row) = buf.get_mut(start..end) {
            row.fill(value);
        }
    }
}

/// Applies a masked stencil clear to the scissored rect of a stencil plane.
#[cold]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn clear_stencil_masked(
    buf: &mut [u8],
    width: u32,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    val: u8,
    write_mask: u8,
) {
    let masked_val = val & write_mask;
    let keep_mask = !write_mask;
    let rect = Rect { x, y, w, h };
    for py in y..y + h {
        let (start, end) = row_span(width, rect, py, 1);
        let Some(row) = buf.get_mut(start..end) else {
            continue;
        };
        for s in row {
            *s = (*s & keep_mask) | masked_val;
        }
    }
}

/// True when bit `index` of a tile-clean bitset is set.
fn clean_bit(bits: &[u64], index: usize) -> bool {
    bits.get(index / 64)
        .is_some_and(|word| (word >> (index % 64)) & 1 != 0)
}

/// Fills one 32x32 grid tile of a scalar plane, clamped to the plane's edge.
fn fill_clean_tile<T: Copy>(
    buf: &mut [T],
    width: u32,
    height: u32,
    tx: usize,
    ty: usize,
    value: T,
) {
    let x0 = tx * TILE_CLEAN_SIZE;
    let y0 = ty * TILE_CLEAN_SIZE;
    let x1 = (x0 + TILE_CLEAN_SIZE).min(width as usize);
    let y1 = (y0 + TILE_CLEAN_SIZE).min(height as usize);
    if x0 >= x1 {
        return;
    }
    for y in y0..y1 {
        let start = y * width as usize + x0;
        if let Some(row) = buf.get_mut(start..start + (x1 - x0)) {
            row.fill(value);
        }
    }
}

/// Fills every clean grid tile of a scalar plane with the deferred clear value.
pub(super) fn fill_clean_tiles<T: Copy>(
    buf: &mut [T],
    width: u32,
    height: u32,
    tiles_x: usize,
    tiles_y: usize,
    clean: &[u64],
    value: T,
) {
    for ty in 0..tiles_y {
        for tx in 0..tiles_x {
            if clean_bit(clean, ty * tiles_x + tx) {
                fill_clean_tile(buf, width, height, tx, ty, value);
            }
        }
    }
}

/// Fills the clean grid tiles of a scalar plane that a pixel rect touches.
#[allow(clippy::too_many_arguments)]
pub(super) fn fill_clean_tiles_in_rect<T: Copy>(
    buf: &mut [T],
    width: u32,
    height: u32,
    tiles_x: usize,
    tiles_y: usize,
    clean: &[u64],
    rect: Rect,
    value: T,
) {
    if tiles_x == 0 || tiles_y == 0 || rect.is_empty() {
        return;
    }
    let tx0 = (rect.x.max(0) as usize) / TILE_CLEAN_SIZE;
    let ty0 = (rect.y.max(0) as usize) / TILE_CLEAN_SIZE;
    let tx1 = (((rect.x + rect.w).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
    let ty1 = (((rect.y + rect.h).max(1) as usize) - 1) / TILE_CLEAN_SIZE;
    for ty in ty0..=ty1.min(tiles_y - 1) {
        for tx in tx0..=tx1.min(tiles_x - 1) {
            if clean_bit(clean, ty * tiles_x + tx) {
                fill_clean_tile(buf, width, height, tx, ty, value);
            }
        }
    }
}

/// Fills the scissored `rect` of an RGBA8 plane with an unmasked pre-packed pixel.
#[inline(never)]
pub(super) fn fill_rgba8_rect(
    buf: &mut [u8],
    width: u32,
    height: u32,
    rect: Rect,
    packed: [u8; 4],
) {
    if !rect_fits_plane(width, height, rect) {
        return;
    }
    let uniform = packed[0] == packed[1] && packed[1] == packed[2] && packed[2] == packed[3];
    let full = is_full_rect(width, height, rect);
    let band = rect.x == 0 && rect.w == width as i32;
    if full || band {
        let (start, end) = if full {
            (0, width as usize * height as usize * 4)
        } else {
            let start = rect.y as usize * width as usize * 4;
            (start, start + rect.h as usize * width as usize * 4)
        };
        if let Some(span) = buf.get_mut(start..end) {
            fill_rgba8_span(span, packed);
        }
        return;
    }
    for y in rect.y..rect.y + rect.h {
        let (start, end) = row_span(width, rect, y, 4);
        if let Some(row) = buf.get_mut(start..end) {
            fill_rgba8_row_span(row, packed, uniform);
        }
    }
}

/// Fills a contiguous RGBA8 span, using aligned vector stores above the threshold.
#[inline(always)]
fn fill_rgba8_span(buf: &mut [u8], packed: [u8; 4]) {
    fill_rgba8_pattern(buf, packed);
}

/// Fills one RGBA8 row, whose byte length stays below the bulk pattern threshold.
#[inline(always)]
fn fill_rgba8_row_span(buf: &mut [u8], packed: [u8; 4], uniform: bool) {
    if uniform {
        buf.fill(packed[0]);
    } else {
        fill_rgba8_pattern_small(buf, packed);
    }
}

/// Fills an RGBA8 byte span with a repeating non-uniform pixel pattern.
#[inline(never)]
pub(super) fn fill_rgba8_pattern(buf: &mut [u8], packed: [u8; 4]) {
    if buf.len() >= PATTERN_COPY_MIN_BYTES {
        fill_rgba8_bulk(buf, packed);
    } else {
        fill_rgba8_pattern_small(buf, packed);
    }
}

/// Repeats one RGBA8 pixel over a span with 16-byte-aligned vector stores.
#[inline(never)]
fn fill_rgba8_bulk(buf: &mut [u8], packed: [u8; 4]) {
    let addr = buf.as_ptr() as usize;
    let pre = ((16 - (addr & 15)) & 15).min(buf.len());
    let shift = ((pre & 3) as u32) * 8;
    let rot = u32::from_le_bytes(packed).rotate_right(shift).to_le_bytes();
    let [rr, gg, bb, aa] = rot;
    let pat = [
        rr, gg, bb, aa, rr, gg, bb, aa, rr, gg, bb, aa, rr, gg, bb, aa,
    ];
    let (head, rest) = buf.split_at_mut(pre);
    fill_rgba8_pattern_small(head, packed);
    let (chunks, tail) = rest.as_chunks_mut::<16>();
    chunks.fill(pat);
    fill_rgba8_pattern_small(tail, rot);
}

/// Fills a small RGBA8 span with a repeating non-uniform pixel pattern.
#[inline(always)]
fn fill_rgba8_pattern_small(buf: &mut [u8], packed: [u8; 4]) {
    let [r, g, b, a] = packed;
    let pat = [r, g, b, a, r, g, b, a, r, g, b, a, r, g, b, a];
    let (chunks, tail) = buf.as_chunks_mut::<16>();
    chunks.fill(pat);
    let (pixels, bytes) = tail.as_chunks_mut::<4>();
    for px in pixels {
        *px = packed;
    }
    for (slot, value) in bytes.iter_mut().zip(packed) {
        *slot = value;
    }
}

/// Fills the scissored `rect` of an RGBA8 plane, honoring a partial channel mask.
#[cold]
#[inline(never)]
fn clear_color_rgba8_masked(
    buf: &mut [u8],
    width: u32,
    height: u32,
    rect: Rect,
    packed: [u8; 4],
    mask: [bool; 4],
) {
    if !rect_fits_plane(width, height, rect) {
        return;
    }
    for y in rect.y..rect.y + rect.h {
        let (start, end) = row_span(width, rect, y, 4);
        let Some(row) = buf.get_mut(start..end) else {
            continue;
        };
        for px in row.chunks_exact_mut(4) {
            for ((slot, value), enabled) in px.iter_mut().zip(packed).zip(mask) {
                if enabled {
                    *slot = value;
                }
            }
        }
    }
}

/// Clears the scissored `rect` of an sRGB RGBA8 plane, encoding linear RGB first.
#[cold]
#[inline(never)]
fn clear_color_rgba8_srgb(
    buf: &mut [u8],
    width: u32,
    height: u32,
    rect: Rect,
    rgba: [f32; 4],
    mask: [bool; 4],
) {
    let packed = srgb_pack(rgba);
    if mask == [true; 4] {
        fill_rgba8_rect(buf, width, height, rect, packed);
    } else {
        clear_color_rgba8_masked(buf, width, height, rect, packed, mask);
    }
}

/// Fills the scissored `rect` of an RGBA16F plane, honoring the per-channel mask.
#[inline(never)]
fn clear_color_rgba16f(
    buf: &mut [u16],
    width: u32,
    height: u32,
    rect: Rect,
    rgba: [f32; 4],
    mask: [bool; 4],
) {
    if !rect_fits_plane(width, height, rect) {
        return;
    }
    let packed = rgba.map(f32_to_f16);
    if mask != [true; 4] {
        clear_color_rgba16f_masked(buf, width, rect, packed, mask);
        return;
    }
    for y in rect.y..rect.y + rect.h {
        let (start, end) = row_span(width, rect, y, 4);
        let Some(row) = buf.get_mut(start..end) else {
            continue;
        };
        fill_rgba16f_span(row, packed);
    }
}

/// Outlined masked RGBA16F clear; cold so the unmasked fill stays small.
#[cold]
#[inline(never)]
fn clear_color_rgba16f_masked(
    buf: &mut [u16],
    width: u32,
    rect: Rect,
    packed: [u16; 4],
    mask: [bool; 4],
) {
    for y in rect.y..rect.y + rect.h {
        let (start, end) = row_span(width, rect, y, 4);
        let Some(row) = buf.get_mut(start..end) else {
            continue;
        };
        for px in row.chunks_exact_mut(4) {
            for ((slot, value), enabled) in px.iter_mut().zip(packed).zip(mask) {
                if enabled {
                    *slot = value;
                }
            }
        }
    }
}

/// Fills one RGBA16F span with 8-byte pixel stores.
#[inline(always)]
fn fill_rgba16f_span(span: &mut [u16], packed: [u16; 4]) {
    let (quads, tail) = span.as_chunks_mut::<4>();
    quads.fill(packed);
    for (slot, value) in tail.iter_mut().zip(packed) {
        *slot = value;
    }
}

/// Fills the scissored `rect` of an RGBA32F plane, honoring the per-channel mask.
#[inline(never)]
fn clear_color_rgba32f(
    buf: &mut [f32],
    width: u32,
    height: u32,
    rect: Rect,
    rgba: [f32; 4],
    mask: [bool; 4],
) {
    if !rect_fits_plane(width, height, rect) {
        return;
    }
    if mask == [true; 4] {
        if is_full_rect(width, height, rect) {
            fill_rgba32f_span(buf, rgba);
            return;
        }
        for y in rect.y..rect.y + rect.h {
            let (start, end) = row_span(width, rect, y, 4);
            let Some(row) = buf.get_mut(start..end) else {
                continue;
            };
            fill_rgba32f_span(row, rgba);
        }
        return;
    }
    clear_color_rgba32f_masked(buf, width, rect, rgba, mask);
}

/// Outlined masked RGBA32F clear; cold so the unmasked fill stays small.
#[cold]
#[inline(never)]
fn clear_color_rgba32f_masked(
    buf: &mut [f32],
    width: u32,
    rect: Rect,
    rgba: [f32; 4],
    mask: [bool; 4],
) {
    let mut mask_bits = 0u8;
    for (bit, enabled) in mask.iter().enumerate() {
        if *enabled {
            mask_bits |= 1 << bit;
        }
    }
    for y in rect.y..rect.y + rect.h {
        let (start, end) = row_span(width, rect, y, 4);
        let Some(row) = buf.get_mut(start..end) else {
            continue;
        };
        for px in row.as_chunks_mut::<4>().0 {
            let mut bits = mask_bits;
            while bits != 0 {
                let ch = bits.trailing_zeros() as usize;
                bits &= bits - 1;
                if let (Some(slot), Some(&value)) = (px.get_mut(ch), rgba.get(ch)) {
                    *slot = value;
                }
            }
        }
    }
}

/// Fills one RGBA32F span, using aligned vector stores for an exact +0.0 clear.
#[inline(always)]
fn fill_rgba32f_span(span: &mut [f32], rgba: [f32; 4]) {
    if rgba.iter().all(|channel| channel.to_bits() == 0) {
        fill_f32_span(span, 0.0);
        return;
    }
    fill_rgba32f_pattern(span, rgba);
}

/// Splats one RGBA32F pixel through the SIMD128 lane round trip.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn rgba32f_splat(rgba: [f32; 4]) -> [f32; 4] {
    let v = i32x4(
        rgba[0].to_bits() as i32,
        rgba[1].to_bits() as i32,
        rgba[2].to_bits() as i32,
        rgba[3].to_bits() as i32,
    );
    let lo = u64x2_extract_lane::<0>(v);
    let hi = u64x2_extract_lane::<1>(v);
    [
        f32::from_bits(lo as u32),
        f32::from_bits((lo >> 32) as u32),
        f32::from_bits(hi as u32),
        f32::from_bits((hi >> 32) as u32),
    ]
}

/// Fills one RGBA32F span with an aligned 16-byte vector store loop.
#[inline(never)]
fn fill_rgba32f_pattern(span: &mut [f32], rgba: [f32; 4]) {
    let full = span.len() & !3;
    if full == 0 {
        return;
    }
    let addr = span.as_ptr() as usize;
    let pre = (((16 - (addr & 15)) & 15) / 4).min(full);
    match pre {
        0 => {}
        1 => span[0] = rgba[0],
        2 => {
            span[0] = rgba[0];
            span[1] = rgba[1];
        }
        _ => {
            span[0] = rgba[0];
            span[1] = rgba[1];
            span[2] = rgba[2];
        }
    }
    let rest = &mut span[pre..full];
    let rot = match pre {
        0 => rgba,
        1 => [rgba[1], rgba[2], rgba[3], rgba[0]],
        2 => [rgba[2], rgba[3], rgba[0], rgba[1]],
        _ => [rgba[3], rgba[0], rgba[1], rgba[2]],
    };
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    let splat = rgba32f_splat(rot);
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    let splat = rot;
    let (quads, tail) = rest.as_chunks_mut::<4>();
    quads.fill(splat);
    match tail.len() {
        0 => {}
        1 => tail[0] = rot[0],
        2 => {
            tail[0] = rot[0];
            tail[1] = rot[1];
        }
        _ => {
            tail[0] = rot[0];
            tail[1] = rot[1];
            tail[2] = rot[2];
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn check_pattern_bytes(len: usize, packed: [u8; 4]) {
        for off in 0..16usize {
            let mut buf: Vec<u8> = (0..len + 32)
                .map(|i| (i as u8).wrapping_mul(31).wrapping_add(11))
                .collect();
            let before = buf.clone();
            fill_rgba8_pattern(&mut buf[off..off + len], packed);
            for i in 0..len {
                assert_eq!(
                    buf[off + i],
                    packed[i & 3],
                    "len={len} off={off} i={i} packed={packed:?}"
                );
            }
            assert_eq!(&buf[..off], &before[..off], "len={len} off={off} prefix");
            assert_eq!(
                &buf[off + len..],
                &before[off + len..],
                "len={len} off={off} suffix"
            );
        }
    }

    #[test]
    fn fill_rgba8_pattern_matches_reference_across_alignments_and_threshold() {
        let patterns = [[1u8, 2, 3, 4], [13, 13, 13, 13], [9, 0, 128, 255]];
        for packed in patterns {
            for len in [
                0usize, 1, 2, 3, 4, 7, 15, 16, 17, 31, 64, 127, 128, 129, 255,
            ] {
                check_pattern_bytes(len, packed);
            }
            for len in [
                PATTERN_COPY_MIN_BYTES - 1,
                PATTERN_COPY_MIN_BYTES,
                PATTERN_COPY_MIN_BYTES + 1,
                PATTERN_COPY_MIN_BYTES + 17,
            ] {
                for off in [0usize, 1, 2, 3, 7, 8, 9, 15] {
                    let mut buf: Vec<u8> = (0..len + 16)
                        .map(|i| (i as u8).wrapping_mul(17).wrapping_add(5))
                        .collect();
                    let before = buf.clone();
                    fill_rgba8_pattern(&mut buf[off..off + len], packed);
                    for i in 0..len {
                        assert_eq!(
                            buf[off + i],
                            packed[i & 3],
                            "len={len} off={off} i={i} packed={packed:?}"
                        );
                    }
                    assert_eq!(&buf[..off], &before[..off]);
                    assert_eq!(&buf[off + len..], &before[off + len..]);
                }
            }
        }
    }

    #[test]
    fn fill_rgba8_rect_matches_reference_for_odd_and_partial_rects() {
        for (width, height) in [(17u32, 9u32), (1, 1), (32, 32), (33, 31), (7, 13)] {
            let rects = [
                Rect {
                    x: 0,
                    y: 0,
                    w: width as i32,
                    h: height as i32,
                },
                Rect {
                    x: 0,
                    y: 2,
                    w: width as i32,
                    h: (height as i32 - 3).max(0),
                },
                Rect {
                    x: 1,
                    y: 1,
                    w: (width as i32 - 3).max(1),
                    h: (height as i32 - 3).max(1),
                },
                Rect {
                    x: width as i32 - 1,
                    y: height as i32 - 1,
                    w: 1,
                    h: 1,
                },
                Rect {
                    x: -1,
                    y: 0,
                    w: 2,
                    h: 2,
                },
            ];
            for rect in rects {
                for packed in [[1u8, 2, 3, 4], [9, 9, 9, 9], [255, 0, 128, 7]] {
                    let len = width as usize * height as usize * 4;
                    let mut buf: Vec<u8> = (0..len)
                        .map(|i| (i as u8).wrapping_mul(29).wrapping_add(7))
                        .collect();
                    let before = buf.clone();
                    fill_rgba8_rect(&mut buf, width, height, rect, packed);
                    let fits = rect.x >= 0
                        && rect.y >= 0
                        && rect.x + rect.w <= width as i32
                        && rect.y + rect.h <= height as i32
                        && rect.w > 0
                        && rect.h > 0;
                    for y in 0..height as i32 {
                        for x in 0..width as i32 {
                            let base = (y as usize * width as usize + x as usize) * 4;
                            let inside = fits
                                && x >= rect.x
                                && x < rect.x + rect.w
                                && y >= rect.y
                                && y < rect.y + rect.h;
                            let want = if inside {
                                packed
                            } else {
                                [
                                    before[base],
                                    before[base + 1],
                                    before[base + 2],
                                    before[base + 3],
                                ]
                            };
                            assert_eq!(
                                &buf[base..base + 4],
                                &want,
                                "size={width}x{height} rect={rect:?} packed={packed:?} at ({x},{y})"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn fill_f32_span_matches_reference_across_lengths_and_offsets() {
        for value in [
            0.0f32,
            -0.0,
            0.375,
            f32::from_bits(0x7fc0_1234),
            f32::from_bits(0xff80_0001),
        ] {
            for len in 0..40usize {
                for off in 0..4usize {
                    let mut buf = vec![7.0f32; len + 8];
                    let before = buf.clone();
                    fill_f32_span(&mut buf[off..off + len], value);
                    for i in 0..len {
                        assert_eq!(
                            buf[off + i].to_bits(),
                            value.to_bits(),
                            "len={len} off={off} i={i}"
                        );
                    }
                    assert_eq!(&buf[..off], &before[..off]);
                    assert_eq!(&buf[off + len..], &before[off + len..]);
                }
            }
        }
    }

    #[test]
    fn fill_plane_f32_matches_reference_for_odd_rects() {
        for (width, height) in [(17u32, 9u32), (800, 1), (3, 11)] {
            let rects = [
                Rect {
                    x: 0,
                    y: 0,
                    w: width as i32,
                    h: height as i32,
                },
                Rect {
                    x: 0,
                    y: 1,
                    w: width as i32,
                    h: (height as i32 - 1).max(1),
                },
                Rect {
                    x: 2,
                    y: 1,
                    w: (width as i32 - 3).max(1),
                    h: (height as i32 - 2).max(1),
                },
            ];
            for rect in rects {
                for value in [0.0f32, -0.0, 0.5, 1.0] {
                    let len = width as usize * height as usize;
                    let mut buf: Vec<f32> = (0..len).map(|i| 1.5 + i as f32).collect();
                    let before = buf.clone();
                    fill_plane_f32(&mut buf, width, height, rect, value);
                    for y in 0..height as usize {
                        for x in 0..width as usize {
                            let idx = y * width as usize + x;
                            let inside = (x as i32) >= rect.x
                                && (x as i32) < rect.x + rect.w
                                && (y as i32) >= rect.y
                                && (y as i32) < rect.y + rect.h;
                            let want = if inside {
                                value.to_bits()
                            } else {
                                before[idx].to_bits()
                            };
                            assert_eq!(
                                buf[idx].to_bits(),
                                want,
                                "size={width}x{height} rect={rect:?} at ({x},{y})"
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn fill_rgba32f_span_matches_reference_across_patterns_and_offsets() {
        let patterns = [
            [0.0f32, 0.0, 0.0, 0.0],
            [-0.0, 0.0, 0.0, 0.0],
            [0.25, 0.5, 0.75, 1.0],
            [
                f32::from_bits(0x7fc0_0001),
                -1.0,
                0.0,
                f32::from_bits(0x7f80_0000),
            ],
        ];
        for rgba in patterns {
            let zero = rgba.iter().all(|c| c.to_bits() == 0);
            for len in 0..40usize {
                for off in 0..4usize {
                    let mut buf = vec![7.0f32; len + 8];
                    let before = buf.clone();
                    fill_rgba32f_span(&mut buf[off..off + len], rgba);
                    let filled = if zero { len } else { len & !3 };
                    for i in 0..len {
                        let want = if i < filled {
                            if zero {
                                0.0f32
                            } else {
                                rgba[i & 3]
                            }
                        } else {
                            before[off + i]
                        };
                        assert_eq!(
                            buf[off + i].to_bits(),
                            want.to_bits(),
                            "len={len} off={off} i={i} rgba={rgba:?}"
                        );
                    }
                    assert_eq!(&buf[..off], &before[..off]);
                    assert_eq!(&buf[off + len..], &before[off + len..]);
                }
            }
        }
    }
}
