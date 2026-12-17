// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::geometry::{is_full_rect, rect_fits_plane, row_span};
use super::lifecycle::RenderTarget;
use super::plane::{srgb_pack, to_u8, ColorPlane, TileClean, TILE_CLEAN_SIZE};
use super::state::Rect;
use std::rc::Rc;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::{i32x4, i32x4_splat, u64x2, u64x2_extract_lane, v128_or};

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
            _ => 2,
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
        if self.color0_f32_defer && attachment == 0 && mask == [true; 4] && whole {
            if !skip {
                self.clean.mark_color0_clean_f32(width, height, bits);
            }
            self.mark_frame_dirty_xywh(rect.x, rect.y, rect.w, rect.h);
            return;
        }
        // A partial or masked clear leaves the rest of the plane holding the clear value.
        if attachment == 0 && !(mask == [true; 4] && whole) {
            self.materialize_color0_f32();
        }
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
        if attachment == 0 {
            self.materialize_color0_f32();
        }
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
            if let Some(buf) = self.depth.as_mut() {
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

const COLOR_CLEAR: [ColorClearFn; 3] =
    [clear_kernel_rgba8, clear_kernel_rgba32f, clear_kernel_slow];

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

/// Minimum span where repeating a pattern by doubling with bulk copies beats stores.
pub(super) const PATTERN_COPY_MIN_BYTES: usize = 64 * 1024;

/// Fills a small float span, using bulk zero stores for an exact +0.0 clear.
#[inline(always)]
fn fill_f32_span_small(span: &mut [f32], value: f32) {
    if value.to_bits() == 0 {
        span.fill(0.0);
    } else {
        span.fill(value);
    }
}

/// Repeats one float over a large span by doubling a bulk copy.
#[inline(never)]
fn fill_f32_bulk(span: &mut [f32], value: f32) {
    let splat = [value; 4];
    if let Some(first) = span.get_mut(..4) {
        first.copy_from_slice(&splat);
    }
    let mut filled = 4usize;
    while filled < span.len() {
        let n = filled.min(span.len() - filled);
        span.copy_within(0..n, filled);
        filled += n;
    }
}

/// Fills a float span, using bulk copies above the pattern threshold.
#[inline(always)]
pub(super) fn fill_f32_span(span: &mut [f32], value: f32) {
    if value.to_bits() == 0 {
        span.fill(0.0);
    } else if span.len() >= PATTERN_COPY_MIN_BYTES / 4 {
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
            fill_f32_span_small(row, value);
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
            fill_rgba8_span(span, packed, uniform);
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

/// Fills a contiguous RGBA8 span, using bulk copies above the pattern threshold.
#[inline(always)]
fn fill_rgba8_span(buf: &mut [u8], packed: [u8; 4], uniform: bool) {
    if uniform {
        buf.fill(packed[0]);
    } else {
        fill_rgba8_pattern(buf, packed);
    }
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
#[inline(always)]
pub(super) fn fill_rgba8_pattern(buf: &mut [u8], packed: [u8; 4]) {
    if buf.len() >= PATTERN_COPY_MIN_BYTES {
        fill_rgba8_bulk(buf, packed);
    } else {
        fill_rgba8_pattern_small(buf, packed);
    }
}

/// Repeats one RGBA8 pixel over a large span by doubling a bulk copy.
#[inline(always)]
fn fill_rgba8_bulk(buf: &mut [u8], packed: [u8; 4]) {
    let [r, g, b, a] = packed;
    let pat = [r, g, b, a, r, g, b, a, r, g, b, a, r, g, b, a];
    let (head, _) = buf.as_chunks_mut::<16>();
    head[0] = pat;
    let mut filled = 16usize;
    while filled < buf.len() {
        let n = filled.min(buf.len() - filled);
        buf.copy_within(0..n, filled);
        filled += n;
    }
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

/// Fills one RGBA32F span, using bulk zero stores for an exact +0.0 clear.
#[inline(always)]
pub(super) fn fill_rgba32f_span(span: &mut [f32], rgba: [f32; 4]) {
    if rgba.iter().all(|channel| channel.to_bits() == 0) {
        span.fill(0.0);
        return;
    }
    fill_rgba32f_pattern(span, rgba);
}

/// Fills one RGBA32F span with a pre-splatted pixel, one vector store per pixel.
#[inline(always)]
fn fill_rgba32f_pattern(span: &mut [f32], rgba: [f32; 4]) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let v = i32x4(
            rgba[0].to_bits() as i32,
            rgba[1].to_bits() as i32,
            rgba[2].to_bits() as i32,
            rgba[3].to_bits() as i32,
        );
        let lo = u64x2_extract_lane::<0>(v);
        let hi = u64x2_extract_lane::<1>(v);
        let splat = [
            f32::from_bits(lo as u32),
            f32::from_bits((lo >> 32) as u32),
            f32::from_bits(hi as u32),
            f32::from_bits((hi >> 32) as u32),
        ];
        span.as_chunks_mut::<4>().0.fill(splat);
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        span.as_chunks_mut::<4>().0.fill(rgba);
    }
}

#[cfg(test)]
mod deferred_color0_tests {
    use super::*;
    use crate::target::{ColorFormat, ColorPlane, Rect};

    #[test]
    fn deferred_whole_rgba32f_clear_materializes_exact_bits() {
        let (w, h) = (7u32, 5u32);
        let mut target =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], false, false).unwrap();
        target.enable_color0_f32_deferral();
        let clear = [-0.0f32, 0.5, -0.0, 2.0];
        target.clear_color_attachment(0, clear, [true; 4], None);
        assert!(target.is_color0_f32_deferred());
        // Negative control: the backing plane is still unchanged until materialized.
        if let Some(ColorPlane::Rgba32F(buf)) = target.colors[0].as_ref() {
            assert!(
                buf.iter().all(|v| v.to_bits() == 0),
                "deferred clear wrote bytes"
            );
        }
        // Readback sees the deferred value without forcing materialization.
        let floats = target.read_pixels_rgba32f(0, 0, 0, 1, 1, 4);
        for (ch, want) in clear.iter().enumerate() {
            assert_eq!(
                floats[ch].to_bits(),
                want.to_bits(),
                "float read channel {ch}"
            );
        }
        let typed = target
            .read_pixels_typed_capped(0, 0, 0, 1, 1, 0x1908, 0x1406, 4, 0, 0, 0, 1024)
            .expect("typed read");
        for (ch, want) in clear.iter().enumerate() {
            let at = ch * 4;
            let got = u32::from_le_bytes([typed[at], typed[at + 1], typed[at + 2], typed[at + 3]]);
            assert_eq!(got, want.to_bits(), "typed read channel {ch}");
        }
        assert!(target.is_color0_f32_deferred());
        // Repeating the same whole clear keeps the deferred state.
        target.clear_color_attachment(0, clear, [true; 4], None);
        assert!(target.is_color0_f32_deferred());
        target.materialize_all();
        assert!(!target.is_color0_f32_deferred());
        let plane = target.colors[0].as_ref().unwrap();
        for idx in 0..(w * h) as usize {
            let got = plane.read_rgba(idx);
            for (ch, want) in clear.iter().enumerate() {
                assert_eq!(
                    got[ch].to_bits(),
                    want.to_bits(),
                    "pixel {idx} channel {ch} signed zero or value mismatch"
                );
            }
        }
    }

    #[test]
    fn partial_and_masked_rgba32f_clears_materialize_before_writing() {
        let (w, h) = (6u32, 4u32);
        let mut target =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], false, false).unwrap();
        target.enable_color0_f32_deferral();
        let clear = [-0.0f32, 1.5, 2.5, 3.5];
        target.clear_color_attachment(0, clear, [true; 4], None);
        assert!(target.is_color0_f32_deferred());
        let scissor = Some(Rect {
            x: 1,
            y: 1,
            w: 2,
            h: 2,
        });
        target.clear_color_attachment(0, [9.0; 4], [true; 4], scissor);
        assert!(!target.is_color0_f32_deferred());
        let rect = target.gl_scissor_to_topdown(scissor);
        let plane = target.colors[0].as_ref().unwrap();
        for y in 0..h {
            for x in 0..w {
                let xi = x as i32;
                let yi = y as i32;
                let inside =
                    xi >= rect.x && xi < rect.x + rect.w && yi >= rect.y && yi < rect.y + rect.h;
                let want = if inside { [9.0f32; 4] } else { clear };
                let got = plane.read_rgba((y * w + x) as usize);
                for (ch, want) in want.iter().enumerate() {
                    assert_eq!(got[ch].to_bits(), want.to_bits(), "({x},{y}) channel {ch}");
                }
            }
        }
        target.clear_color_attachment(0, [4.0, 5.0, 6.0, 7.0], [true; 4], None);
        assert!(target.is_color0_f32_deferred());
        target.clear_color_attachment(
            0,
            [-1.0, -2.0, -3.0, -4.0],
            [false, true, false, true],
            None,
        );
        assert!(!target.is_color0_f32_deferred());
        let plane = target.colors[0].as_ref().unwrap();
        let want = [4.0f32, -2.0, 6.0, -4.0];
        for idx in 0..(w * h) as usize {
            let got = plane.read_rgba(idx);
            for (ch, want) in want.iter().enumerate() {
                assert_eq!(
                    got[ch].to_bits(),
                    want.to_bits(),
                    "masked {idx} channel {ch}"
                );
            }
        }
    }

    #[test]
    fn discard_deferred_color0_marks_dirty_without_writing() {
        let mut target =
            RenderTarget::with_colors(5, 4, &[ColorFormat::Rgba32F], false, false).unwrap();
        target.enable_color0_f32_deferral();
        if let Some(ColorPlane::Rgba32F(buf)) = target.colors[0].as_mut() {
            Rc::make_mut(buf).fill(7.5);
        }
        target.clear_color_attachment(0, [1.0, 2.0, 3.0, 4.0], [true; 4], None);
        assert!(target.is_color0_f32_deferred());
        target.discard_deferred_color0_f32();
        assert!(!target.is_color0_f32_deferred());
        assert!(!target.is_color0_tile_clean(0, 0));
        if let Some(ColorPlane::Rgba32F(buf)) = target.colors[0].as_ref() {
            assert!(buf.iter().all(|v| v.to_bits() == 7.5f32.to_bits()));
        }
    }

    #[test]
    fn force_opaque_alpha_materializes_deferred_rgba32f_clear() {
        let mut target =
            RenderTarget::with_colors(3, 2, &[ColorFormat::Rgba32F], false, false).unwrap();
        target.enable_color0_f32_deferral();
        target.clear_color_attachment(0, [0.25, 0.5, 0.75, 0.5], [true; 4], None);
        assert!(target.is_color0_f32_deferred());
        target.force_opaque_alpha();
        assert!(!target.is_color0_f32_deferred());
        let plane = target.colors[0].as_ref().unwrap();
        let got = plane.read_rgba(0);
        let want = [0.25f32, 0.5, 0.75, 1.0];
        for (ch, want) in want.iter().enumerate() {
            assert_eq!(got[ch].to_bits(), want.to_bits(), "channel {ch}");
        }
    }
}
