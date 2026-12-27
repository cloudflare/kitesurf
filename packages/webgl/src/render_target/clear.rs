// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::geometry::{is_full_rect, rect_fits_plane, row_span};
use super::lifecycle::{depth_plane_mut, RenderTarget};
use super::plane::{srgb_pack, to_u8, ColorPlane, TileClean, TILE_CLEAN_SIZE};
use super::state::Rect;
use crate::texture::f32_to_f16;
use std::rc::Rc;

/// Clean-value bookkeeping owed to attachment 0 after a color clear.
enum CleanAfter {
    Keep,
    Invalidate,
    SetU8([u8; 4]),
    SetF32([u32; 4]),
}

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
        let (width, height) = (self.width, self.height);
        let unmasked = mask == [true; 4];
        let whole = unmasked && is_full_rect(width, height, rect);
        let Some(Some(plane)) = self.colors.get_mut(attachment) else {
            return;
        };
        let mut after = CleanAfter::Keep;
        match plane {
            ColorPlane::Rgba8(px) => {
                // An sRGB plane stores encoded RGB, so a linear clear must encode too.
                let packed = if px.srgb {
                    srgb_pack(rgba)
                } else {
                    rgba.map(to_u8)
                };
                let linear_whole = !px.srgb && unmasked && whole;
                if !(attachment == 0
                    && linear_whole
                    && self.clean.color0_all_clean_u8(width, height, packed))
                {
                    if unmasked {
                        fill_rgba8_rect(&mut px.bytes, width, height, rect, packed);
                    } else {
                        clear_color_pixels(&mut px.bytes, width, height, rect, packed, mask);
                    }
                    if attachment == 0 {
                        after = if linear_whole {
                            CleanAfter::SetU8(packed)
                        } else {
                            CleanAfter::Invalidate
                        };
                    }
                }
            }
            ColorPlane::Rgba16F(buf) => {
                let buf = Rc::make_mut(buf).as_mut_slice();
                clear_color_pixels(buf, width, height, rect, rgba.map(f32_to_f16), mask);
                if attachment == 0 {
                    after = CleanAfter::Invalidate;
                }
            }
            ColorPlane::Rgba32F(buf) => {
                let bits = rgba.map(f32::to_bits);
                if !(attachment == 0
                    && whole
                    && self.clean.color0_all_clean_f32(width, height, bits))
                {
                    let buf = Rc::make_mut(buf).as_mut_slice();
                    clear_color_pixels(buf, width, height, rect, rgba, mask);
                    if attachment == 0 {
                        after = if whole {
                            CleanAfter::SetF32(bits)
                        } else {
                            CleanAfter::Invalidate
                        };
                    }
                }
            }
        }
        match after {
            CleanAfter::Keep => {}
            CleanAfter::Invalidate => self.clean.invalidate_color0(),
            CleanAfter::SetU8(packed) => self.clean.set_color0_all(width, height, packed),
            CleanAfter::SetF32(bits) => self.clean.set_color0_all_f32(width, height, bits),
        }
        // A clear writes pixels just as a draw does, so the frame rect must include it.
        self.mark_frame_dirty_xywh(rect.x, rect.y, rect.w, rect.h);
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
            fill_plane(buf, width, height, rect, val);
        } else {
            let masked_val = val & write_mask;
            let keep_mask = !write_mask;
            for_each_row_span(buf, width, rect, 1, |row| {
                for slot in row {
                    *slot = (*slot & keep_mask) | masked_val;
                }
            });
        }
        self.clean.invalidate_stencil();
    }
}

/// Sets the alpha byte of every RGBA8 pixel to 255.
pub(super) fn fill_alpha_255(bytes: &mut [u8]) {
    for px in bytes.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
}

/// Minimum span where aligned vector pattern stores beat byte or doubling copies.
pub(super) const PATTERN_COPY_MIN_BYTES: usize = 64 * 1024;

/// Minimum float span where the aligned vector fill beats the scalar slice fill.
const VECTOR_FILL_MIN_F32: usize = 16;

/// Repeats one float over a span with 16-byte-aligned vector stores.
#[inline(never)]
fn fill_f32_bulk(span: &mut [f32], value: f32) {
    let addr = span.as_ptr() as usize;
    let pre = (((16 - (addr & 15)) & 15) / 4).min(span.len());
    let (head, rest) = span.split_at_mut(pre);
    head.fill(value);
    let (quads, tail) = rest.as_chunks_mut::<4>();
    quads.fill([value; 4]);
    tail.fill(value);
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

/// Runs `fill` over the element span of every row of the scissored `rect`.
#[inline(always)]
pub(super) fn for_each_row_span<T>(
    buf: &mut [T],
    width: u32,
    rect: Rect,
    channels: usize,
    mut fill: impl FnMut(&mut [T]),
) {
    for y in rect.y..rect.y + rect.h {
        let (start, end) = row_span(width, rect, y, channels);
        if let Some(row) = buf.get_mut(start..end) {
            fill(row);
        }
    }
}

/// Element range of a rect that covers the whole plane or a full-width band.
fn bulk_span(width: u32, height: u32, rect: Rect, channels: usize) -> Option<(usize, usize)> {
    let full = is_full_rect(width, height, rect);
    if !full && !(rect.x == 0 && rect.w == width as i32) {
        return None;
    }
    let stride = width as usize * channels;
    if full {
        return Some((0, stride * height as usize));
    }
    let start = rect.y as usize * stride;
    Some((start, start + rect.h as usize * stride))
}

/// Fills the scissored `rect` of an f32 plane.
#[inline(never)]
pub(super) fn fill_plane_f32(buf: &mut [f32], width: u32, height: u32, rect: Rect, value: f32) {
    if let Some((start, end)) = bulk_span(width, height, rect, 1) {
        if let Some(span) = buf.get_mut(start..end) {
            fill_f32_span(span, value);
        }
        return;
    }
    for_each_row_span(buf, width, rect, 1, |row| fill_f32_span(row, value));
}

/// Fills `rect` of a one-element-per-pixel plane, one `fill` per row otherwise.
#[inline(never)]
fn fill_plane<T: Copy>(buf: &mut [T], width: u32, height: u32, rect: Rect, value: T) {
    if is_full_rect(width, height, rect) {
        buf.fill(value);
        return;
    }
    for_each_row_span(buf, width, rect, 1, |row| row.fill(value));
}

/// Fills the scissored `rect` of a 4-lane plane, honoring the per-channel mask.
#[inline(never)]
fn clear_color_pixels<T: Copy>(
    buf: &mut [T],
    width: u32,
    height: u32,
    rect: Rect,
    packed: [T; 4],
    mask: [bool; 4],
) {
    if !rect_fits_plane(width, height, rect) {
        return;
    }
    let masked = mask != [true; 4];
    for_each_row_span(buf, width, rect, 4, |row| {
        if masked {
            for px in row.as_chunks_mut::<4>().0 {
                for ((slot, value), enabled) in px.iter_mut().zip(packed).zip(mask) {
                    if enabled {
                        *slot = value;
                    }
                }
            }
            return;
        }
        let (pixels, tail) = row.as_chunks_mut::<4>();
        pixels.fill(packed);
        for (slot, value) in tail.iter_mut().zip(packed) {
            *slot = value;
        }
    });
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
    if let Some((start, end)) = bulk_span(width, height, rect, 4) {
        if let Some(span) = buf.get_mut(start..end) {
            fill_rgba8_pattern(span, packed);
        }
        return;
    }
    for_each_row_span(buf, width, rect, 4, |row| {
        if uniform {
            row.fill(packed[0]);
        } else {
            fill_rgba8_pattern_small(row, packed);
        }
    });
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
    let (head, rest) = buf.split_at_mut(pre);
    fill_rgba8_pattern_small(head, packed);
    let (chunks, tail) = rest.as_chunks_mut::<16>();
    chunks.fill(repeat_pixel(rot));
    fill_rgba8_pattern_small(tail, rot);
}

/// One RGBA8 pixel repeated four times, as one 16-byte pattern.
#[inline(always)]
fn repeat_pixel(packed: [u8; 4]) -> [u8; 16] {
    let [r, g, b, a] = packed;
    [r, g, b, a, r, g, b, a, r, g, b, a, r, g, b, a]
}

/// Fills a small RGBA8 span with a repeating non-uniform pixel pattern.
#[inline(always)]
fn fill_rgba8_pattern_small(buf: &mut [u8], packed: [u8; 4]) {
    let (chunks, tail) = buf.as_chunks_mut::<16>();
    chunks.fill(repeat_pixel(packed));
    let (pixels, bytes) = tail.as_chunks_mut::<4>();
    for px in pixels {
        *px = packed;
    }
    for (slot, value) in bytes.iter_mut().zip(packed) {
        *slot = value;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fill_rgba8_pattern_matches_reference_across_offsets_and_threshold() {
        for packed in [[1u8, 2, 3, 4], [13, 13, 13, 13], [9, 0, 128, 255]] {
            for len in [
                0usize,
                3,
                16,
                17,
                PATTERN_COPY_MIN_BYTES - 1,
                PATTERN_COPY_MIN_BYTES + 5,
            ] {
                for off in 0..16usize {
                    let mut buf = vec![0xA5u8; len + 32];
                    fill_rgba8_pattern(&mut buf[off..off + len], packed);
                    for (i, byte) in buf[off..off + len].iter().enumerate() {
                        assert_eq!(*byte, packed[i & 3], "len={len} off={off} i={i}");
                    }
                    assert!(buf[..off].iter().all(|byte| *byte == 0xA5));
                    assert!(buf[off + len..].iter().all(|byte| *byte == 0xA5));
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
    fn clear_color_pixels_matches_reference_for_masks_and_formats() {
        for (width, height) in [(7u32, 5u32), (1, 1), (16, 3)] {
            for mask in [
                [true; 4],
                [false, true, false, false],
                [true, false, true, true],
            ] {
                let rect = Rect {
                    x: 1,
                    y: 1,
                    w: (width as i32 - 2).max(1),
                    h: (height as i32 - 1).max(1),
                };
                let len = width as usize * height as usize * 4;
                let mut bytes: Vec<u8> = (0..len).map(|i| (i as u8).wrapping_mul(31)).collect();
                let before = bytes.clone();
                let packed = [1u8, 2, 3, 4];
                clear_color_pixels(&mut bytes, width, height, rect, packed, mask);
                for y in 0..height as i32 {
                    for x in 0..width as i32 {
                        let base = (y as usize * width as usize + x as usize) * 4;
                        let inside = x >= rect.x
                            && x < rect.x + rect.w
                            && y >= rect.y
                            && y < rect.y + rect.h;
                        for ch in 0..4 {
                            let want = if inside && mask[ch] {
                                packed[ch]
                            } else {
                                before[base + ch]
                            };
                            assert_eq!(bytes[base + ch], want, "({x},{y}) ch {ch}");
                        }
                    }
                }
            }
        }
    }
}
