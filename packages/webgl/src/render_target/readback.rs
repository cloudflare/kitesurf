// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::lifecycle::RenderTarget;
use super::plane::{srgb_decode, to_u8, ColorFormat, ColorPlane};

/// Largest buffer `read_pixels_typed` will allocate: the 32 MiB isolate memory cap.
pub const MAX_READ_PIXELS_BYTES: usize = 32 * 1024 * 1024;

/// `GL_INVALID_ENUM`, returned by `read_pixels_typed` for an unknown enum.
pub const INVALID_ENUM: u32 = 0x0500;
/// `GL_INVALID_VALUE`, returned by `read_pixels_typed` for impossible bounds.
pub const INVALID_VALUE: u32 = 0x0501;
/// `GL_INVALID_OPERATION`, returned by `read_pixels_typed` for a mismatched format/type.
pub const INVALID_OPERATION: u32 = 0x0502;
/// `GL_OUT_OF_MEMORY`, returned when a readback would exceed the byte budget.
pub const OUT_OF_MEMORY: u32 = 0x0505;

/// Client pixel formats `read_pixels_typed` accepts.
pub(super) const GL_RED: u32 = 0x1903;
pub(super) const GL_RG: u32 = 0x8227;
pub(super) const GL_RGB: u32 = 0x1907;
pub(super) const GL_RGBA: u32 = 0x1908;
pub(super) const GL_RED_INTEGER: u32 = 0x8D94;
pub(super) const GL_RG_INTEGER: u32 = 0x8228;
pub(super) const GL_RGB_INTEGER: u32 = 0x8D98;
pub(super) const GL_RGBA_INTEGER: u32 = 0x8D99;

/// Client pixel types `read_pixels_typed` accepts.
pub(super) const GL_UNSIGNED_BYTE: u32 = 0x1401;
pub(super) const GL_FLOAT: u32 = 0x1406;
pub(super) const GL_HALF_FLOAT: u32 = 0x140B;
pub(super) const GL_HALF_FLOAT_OES: u32 = 0x8D61;
pub(super) const GL_UNSIGNED_INT: u32 = 0x1405;
pub(super) const GL_INT: u32 = 0x1404;

/// Rounds `value` up to the next multiple of `alignment` (at least 1).
fn align_up(value: usize, alignment: usize) -> usize {
    let alignment = alignment.max(1);
    value.saturating_add(alignment - 1) / alignment * alignment
}

impl RenderTarget {
    /// Clear value of a still-deferred whole-plane `Rgba32F` color0 clear.
    fn deferred_color0_rgba(&self, attachment: usize) -> Option<[f32; 4]> {
        if attachment == 0
            && self.clean.color0_f32_deferred
            && matches!(self.colors.first(), Some(Some(ColorPlane::Rgba32F(_))))
        {
            Some(self.clean.color0_f32_val.map(f32::from_bits))
        } else {
            None
        }
    }

    /// Reads an attachment into RGBA8 bytes in WebGL order (bottom row first).
    pub fn read_pixels_rgba8(
        &self,
        attachment: usize,
        gl_x: i32,
        gl_y: i32,
        w: i32,
        h: i32,
    ) -> Vec<u8> {
        self.read_pixels_rgba8_aligned(attachment, gl_x, gl_y, w, h, 4)
    }

    /// Reads RGBA8 with `GL_PACK_ALIGNMENT` row padding (1, 2, 4 or 8 bytes).
    pub fn read_pixels_rgba8_aligned(
        &self,
        attachment: usize,
        gl_x: i32,
        gl_y: i32,
        w: i32,
        h: i32,
        pack_alignment: usize,
    ) -> Vec<u8> {
        if w <= 0 || h <= 0 {
            return Vec::new();
        }
        let Some(row_bytes) = (w as usize).checked_mul(4) else {
            return Vec::new();
        };
        let stride = align_up(row_bytes, pack_alignment);
        let Some(len) = stride.checked_mul(h as usize) else {
            return Vec::new();
        };
        let mut out = vec![0; len];
        let Some(Some(plane)) = self.colors.get(attachment) else {
            return out;
        };
        let deferred = self.deferred_color0_rgba(attachment);
        let tw = self.width as i64;
        let th = self.height as i64;
        let row_stride = self.width as usize;
        // Clamp the column range once; out-of-range columns stay zero in `out`.
        let x0 = (gl_x as i64).max(0);
        let x1 = (gl_x as i64 + w as i64).min(tw);
        let copy_w = (x1 - x0).max(0) as usize;
        if copy_w == 0 {
            return out;
        }
        let dst_x = (x0 - gl_x as i64) as usize;
        for row in 0..h as usize {
            let gl_row = gl_y as i64 + row as i64;
            let ty = th - 1 - gl_row;
            if !(0..th).contains(&ty) {
                continue;
            }
            let src_start = ty as usize * row_stride + x0 as usize;
            let out_start = row * stride + dst_x * 4;
            match plane {
                ColorPlane::Rgba8(buf) => {
                    let src = buf.bytes.get(src_start * 4..(src_start + copy_w) * 4);
                    let dst = out.get_mut(out_start..out_start + copy_w * 4);
                    let (Some(src), Some(dst)) = (src, dst) else {
                        continue;
                    };
                    dst.copy_from_slice(src);
                }
                ColorPlane::Rgba32F(buf) => {
                    for col in 0..copy_w {
                        let dst = out_start + col * 4;
                        let Some(dst) = out.get_mut(dst..dst + 4) else {
                            continue;
                        };
                        let rgba = match deferred {
                            Some(rgba) => rgba,
                            None => {
                                let src = src_start + col;
                                let Some(px) = buf.get(src * 4..src * 4 + 4) else {
                                    continue;
                                };
                                let Some(px) = <&[f32; 4]>::try_from(px).ok() else {
                                    continue;
                                };
                                *px
                            }
                        };
                        let bytes = [
                            to_u8(rgba[0]),
                            to_u8(rgba[1]),
                            to_u8(rgba[2]),
                            to_u8(rgba[3]),
                        ];
                        for (dst_byte, value) in dst.iter_mut().zip(bytes) {
                            *dst_byte = value;
                        }
                    }
                }
            }
        }
        out
    }

    /// Reads raw RGBA f32 values, preserving values above 1.0, with pack row padding.
    pub fn read_pixels_rgba32f(
        &self,
        attachment: usize,
        gl_x: i32,
        gl_y: i32,
        w: i32,
        h: i32,
        pack_alignment: usize,
    ) -> Vec<f32> {
        if w <= 0 || h <= 0 {
            return Vec::new();
        }
        let Some(row_bytes) = (w as usize).checked_mul(16) else {
            return Vec::new();
        };
        let stride_bytes = align_up(row_bytes, pack_alignment);
        let stride = stride_bytes / 4;
        let Some(len) = stride.checked_mul(h as usize) else {
            return Vec::new();
        };
        let mut out = vec![0.0f32; len];
        let Some(Some(plane)) = self.colors.get(attachment) else {
            return out;
        };
        let deferred = self.deferred_color0_rgba(attachment);
        let tw = self.width as i64;
        let th = self.height as i64;
        let row_stride = self.width as usize;
        let x0 = (gl_x as i64).max(0);
        let x1 = (gl_x as i64 + w as i64).min(tw);
        let copy_w = (x1 - x0).max(0) as usize;
        if copy_w == 0 {
            return out;
        }
        let dst_x = (x0 - gl_x as i64) as usize;
        for row in 0..h as usize {
            let gl_row = gl_y as i64 + row as i64;
            let ty = th - 1 - gl_row;
            if !(0..th).contains(&ty) {
                continue;
            }
            let src_start = ty as usize * row_stride + x0 as usize;
            let out_start = row * stride + dst_x * 4;
            for col in 0..copy_w {
                let rgba = match deferred {
                    Some(rgba) => rgba,
                    None => plane.read_rgba(src_start + col),
                };
                let dst = out_start + col * 4;
                let Some(dst) = out.get_mut(dst..dst + 4) else {
                    continue;
                };
                for (slot, value) in dst.iter_mut().zip(rgba) {
                    *slot = value;
                }
            }
        }
        out
    }

    /// Reads `w` x `h` texels of one color plane as `format`/`ty`, honoring the PACK state.
    /// Rows come back in GL bottom-up order; the `Err` value is the GL error to raise.
    #[allow(clippy::too_many_arguments)]
    pub fn read_pixels_typed(
        &self,
        plane: usize,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        format: u32,
        ty: u32,
        pack_alignment: u32,
        pack_row_length: u32,
        pack_skip_pixels: u32,
        pack_skip_rows: u32,
    ) -> Result<Vec<u8>, u32> {
        self.read_pixels_typed_capped(
            plane,
            x,
            y,
            w,
            h,
            format,
            ty,
            pack_alignment,
            pack_row_length,
            pack_skip_pixels,
            pack_skip_rows,
            MAX_READ_PIXELS_BYTES,
        )
    }

    /// `read_pixels_typed` with an explicit byte budget checked before any allocation.
    /// Both the unpacked pixel count and the packed layout must fit `max_bytes`.
    #[allow(clippy::too_many_arguments)]
    pub fn read_pixels_typed_capped(
        &self,
        plane: usize,
        x: i32,
        y: i32,
        w: u32,
        h: u32,
        format: u32,
        ty: u32,
        pack_alignment: u32,
        pack_row_length: u32,
        pack_skip_pixels: u32,
        pack_skip_rows: u32,
        max_bytes: usize,
    ) -> Result<Vec<u8>, u32> {
        let Some((channels, integer)) = read_format(format) else {
            return Err(INVALID_ENUM);
        };
        let Some(kind) = ReadKind::from_gl(ty) else {
            return Err(INVALID_ENUM);
        };
        if integer != kind.is_integer() {
            return Err(INVALID_OPERATION);
        }
        if w == 0 || h == 0 {
            return Ok(Vec::new());
        }
        let pixel_bytes = channels * kind.component_bytes();
        let budget = max_bytes as u64;
        // The texel count is checked on its own: a tiny PACK_ROW_LENGTH would otherwise make
        // the packed size look affordable while the loop still walks `w * h` texels.
        let texels = u64::from(w) * u64::from(h);
        if checked_mul_u64(texels, pixel_bytes as u64).ok_or(INVALID_VALUE)? > budget {
            return Err(OUT_OF_MEMORY);
        }
        // Layout math runs in u64 so a 32-bit target cannot wrap before the cap check.
        let align = u64::from(pack_alignment).max(1);
        let row_texels = u64::from(if pack_row_length > 0 {
            pack_row_length
        } else {
            w
        });
        let row_bytes = row_texels * pixel_bytes as u64;
        let stride = align_up_u64(row_bytes, align);
        let rows = u64::from(pack_skip_rows) + u64::from(h);
        let total = checked_mul_u64(stride, rows).ok_or(INVALID_VALUE)?;
        // The last texel must land inside the buffer, which also rejects a PACK_SKIP_PIXELS
        // that walks past PACK_ROW_LENGTH instead of silently dropping it.
        let last_col = u64::from(pack_skip_pixels) + u64::from(w);
        let last_base = checked_mul_u64(rows - 1, stride).ok_or(INVALID_VALUE)?;
        let last_end = last_base
            .checked_add(last_col * pixel_bytes as u64)
            .ok_or(INVALID_VALUE)?;
        if total > budget {
            return Err(OUT_OF_MEMORY);
        }
        if last_end > total {
            return Err(INVALID_VALUE);
        }
        let (total, stride) = (total as usize, stride as usize);
        let Some(Some(color_plane)) = self.colors.get(plane) else {
            return Ok(vec![0u8; total]);
        };
        let deferred = self.deferred_color0_rgba(plane);
        let plane_w = self.width as i64;
        let plane_h = self.height as i64;
        let stride_px = self.width as usize;
        if format == GL_RGBA && kind == ReadKind::UnitByte {
            if let ColorPlane::Rgba8(px) = color_plane {
                let full_len = (self.width as usize)
                    .checked_mul(self.height as usize)
                    .and_then(|n| n.checked_mul(4));
                if full_len.is_some_and(|len| len <= px.bytes.len()) {
                    if let Some(out) = read_rgba8_tight(
                        px.as_bytes(),
                        plane_w,
                        plane_h,
                        x,
                        y,
                        w,
                        h,
                        pack_skip_pixels,
                        pack_skip_rows,
                        stride,
                        total,
                    ) {
                        return Ok(out);
                    }
                    let mut out = vec![0u8; total];
                    copy_rgba8_read_rows(
                        px.as_bytes(),
                        &mut out,
                        plane_w,
                        plane_h,
                        x,
                        y,
                        w,
                        h,
                        pack_skip_pixels as usize,
                        pack_skip_rows as usize,
                        stride,
                    );
                    return Ok(out);
                }
            }
        }
        let mut out = vec![0u8; total];
        let float_plane = color_plane.format() == ColorFormat::Rgba32F;
        for row in 0..h as usize {
            // GL row `y + row` counts up from the bottom, while plane rows count down.
            let ty_idx = plane_h - 1 - (i64::from(y) + row as i64);
            if !(0..plane_h).contains(&ty_idx) {
                continue;
            }
            let row_start = (pack_skip_rows as usize + row) * stride;
            for col in 0..w as usize {
                let gl_col = i64::from(x) + col as i64;
                if !(0..plane_w).contains(&gl_col) {
                    continue;
                }
                let idx = ty_idx as usize * stride_px + gl_col as usize;
                let at = row_start + (pack_skip_pixels as usize + col) * pixel_bytes;
                let Some(slot) = out.get_mut(at..at + pixel_bytes) else {
                    continue;
                };
                if let Some(rgba) = deferred {
                    write_rgba_texel(kind, rgba, channels, true, slot);
                } else {
                    write_texel(kind, color_plane, float_plane, idx, channels, slot);
                }
            }
        }
        Ok(out)
    }
}

/// Channel count and integer class of a `glReadPixels` format enum.
fn read_format(format: u32) -> Option<(usize, bool)> {
    Some(match format {
        GL_RED => (1, false),
        GL_RG => (2, false),
        GL_RGB => (3, false),
        GL_RGBA => (4, false),
        GL_RED_INTEGER => (1, true),
        GL_RG_INTEGER => (2, true),
        GL_RGB_INTEGER => (3, true),
        GL_RGBA_INTEGER => (4, true),
        _ => return None,
    })
}

/// One `glReadPixels` destination type: component width and conversion.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ReadKind {
    UnitByte,
    Float,
    HalfFloat,
    Uint,
    Int,
}

impl ReadKind {
    fn from_gl(ty: u32) -> Option<Self> {
        Some(match ty {
            GL_UNSIGNED_BYTE => Self::UnitByte,
            GL_FLOAT => Self::Float,
            GL_HALF_FLOAT | GL_HALF_FLOAT_OES => Self::HalfFloat,
            GL_UNSIGNED_INT => Self::Uint,
            GL_INT => Self::Int,
            _ => return None,
        })
    }

    fn component_bytes(self) -> usize {
        match self {
            Self::UnitByte => 1,
            Self::HalfFloat => 2,
            Self::Float | Self::Uint | Self::Int => 4,
        }
    }

    fn is_integer(self) -> bool {
        matches!(self, Self::Uint | Self::Int)
    }
}

/// `a * b` without wasm32's emulated 64-bit overflow multiply when both fit in `u32`.
#[inline(always)]
fn checked_mul_u64(a: u64, b: u64) -> Option<u64> {
    if a <= u64::from(u32::MAX) && b <= u64::from(u32::MAX) {
        Some(a * b)
    } else {
        checked_mul_u64_large(a, b)
    }
}

/// Slow `checked_mul_u64` branch for operands wider than `u32`.
#[inline(never)]
fn checked_mul_u64_large(a: u64, b: u64) -> Option<u64> {
    if a == 0 || b <= u64::MAX / a {
        Some(a * b)
    } else {
        None
    }
}

/// Rounds `value` up to a multiple of `align` (`align >= 1`).
#[inline(always)]
fn align_up_u64(value: u64, align: u64) -> u64 {
    if align.is_power_of_two() {
        (value + align - 1) & !(align - 1)
    } else {
        value.div_ceil(align) * align
    }
}

/// Builds a tightly packed in-bounds RGBA8 readback without pre-zeroing, or `None` if not tight.
#[allow(clippy::too_many_arguments)]
fn read_rgba8_tight(
    src: &[u8],
    plane_w: i64,
    plane_h: i64,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    pack_skip_pixels: u32,
    pack_skip_rows: u32,
    stride: usize,
    total: usize,
) -> Option<Vec<u8>> {
    let row_bytes = w as usize * 4;
    if row_bytes == 0
        || h == 0
        || pack_skip_pixels != 0
        || pack_skip_rows != 0
        || x < 0
        || y < 0
        || i64::from(x) + i64::from(w) > plane_w
        || i64::from(y) + i64::from(h) > plane_h
        || stride != row_bytes
        || total != row_bytes.checked_mul(h as usize)?
    {
        return None;
    }
    let src_stride = plane_w as usize * 4;
    let mut out = Vec::with_capacity(total);
    if h == 1 {
        let ty = plane_h - 1 - i64::from(y);
        let start = ty as usize * src_stride + x as usize * 4;
        out.extend_from_slice(src.get(start..start + row_bytes)?);
        return Some(out);
    }
    for row in 0..h as usize {
        let ty = plane_h - 1 - (i64::from(y) + row as i64);
        let start = ty as usize * src_stride + x as usize * 4;
        let src_row = src.get(start..start + row_bytes)?;
        out.extend_from_slice(src_row);
    }
    if out.len() == total {
        Some(out)
    } else {
        None
    }
}

/// Row-copies an RGBA/UNSIGNED_BYTE readback from a full RGBA8 plane into a validated layout.
#[allow(clippy::too_many_arguments)]
fn copy_rgba8_read_rows(
    src: &[u8],
    out: &mut [u8],
    plane_w: i64,
    plane_h: i64,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    pack_skip_pixels: usize,
    pack_skip_rows: usize,
    stride: usize,
) {
    let x0 = i64::from(x).max(0);
    let x1 = (i64::from(x) + i64::from(w)).min(plane_w);
    let copy_w = (x1 - x0).max(0) as usize;
    if copy_w == 0 || plane_w <= 0 || plane_h <= 0 {
        return;
    }
    // Valid GL rows are those whose top-down row lands in `0..plane_h`.
    let row_start = (-i64::from(y)).max(0);
    let row_end = (plane_h - i64::from(y)).min(i64::from(h));
    if row_start >= row_end {
        return;
    }
    let row_start = row_start as usize;
    let rows = row_end as usize - row_start;
    let dst_x = (x0 - i64::from(x)) as usize;
    let copy_bytes = copy_w * 4;
    let src_stride = plane_w as usize * 4;
    let ty_idx = (plane_h - 1 - (i64::from(y) + row_start as i64)) as usize;
    let mut src_start = ty_idx * src_stride + x0 as usize * 4;
    let mut dst_start = (pack_skip_rows + row_start) * stride + (pack_skip_pixels + dst_x) * 4;
    for _ in 0..rows {
        if let (Some(src_row), Some(dst_row)) = (
            src.get(src_start..src_start + copy_bytes),
            out.get_mut(dst_start..dst_start + copy_bytes),
        ) {
            dst_row.copy_from_slice(src_row);
        }
        // Top-down rows run opposite to GL rows, so the source row walks backwards.
        src_start = src_start.wrapping_sub(src_stride);
        dst_start += stride;
    }
}

/// Writes one texel of `channels` components into `slot` in the requested read type.
fn write_texel(
    kind: ReadKind,
    plane: &ColorPlane,
    float_plane: bool,
    idx: usize,
    channels: usize,
    slot: &mut [u8],
) {
    let comp = kind.component_bytes();
    // GLES 3.0 §4.3.2: an sRGB plane returns its stored bytes for integer and
    // normalized-fixed destinations, and only decodes to linear for float reads.
    if let ColorPlane::Rgba8(px) = plane {
        if px.srgb {
            let base = idx * 4;
            for ch in 0..channels.min(4) {
                let Some(&stored) = px.bytes.get(base + ch) else {
                    continue;
                };
                let linear = if ch == 3 {
                    f32::from(stored) / 255.0
                } else {
                    srgb_decode(stored)
                };
                let bytes = encode_component(kind, linear, Some(stored), false);
                let at = ch * comp;
                if let Some(dst) = slot.get_mut(at..at + comp) {
                    let src = bytes.get(..comp).unwrap_or(&[]);
                    for (dst_byte, value) in dst.iter_mut().zip(src) {
                        *dst_byte = *value;
                    }
                }
            }
            return;
        }
    }
    let rgba = plane.read_rgba(idx);
    write_rgba_texel(kind, rgba, channels, float_plane, slot);
}

/// Writes one float RGBA texel's components into `slot` in the requested read type.
fn write_rgba_texel(
    kind: ReadKind,
    rgba: [f32; 4],
    channels: usize,
    float_plane: bool,
    slot: &mut [u8],
) {
    let comp = kind.component_bytes();
    for (ch, &v) in rgba.iter().enumerate().take(channels) {
        let bytes = encode_component(kind, v, None, float_plane);
        let at = ch * comp;
        if let Some(dst) = slot.get_mut(at..at + comp) {
            let src = bytes.get(..comp).unwrap_or(&[]);
            for (dst_byte, value) in dst.iter_mut().zip(src) {
                *dst_byte = *value;
            }
        }
    }
}

/// Encodes one read component; `stored` is the raw byte of an sRGB plane component.
fn encode_component(kind: ReadKind, value: f32, stored: Option<u8>, float_plane: bool) -> [u8; 4] {
    match kind {
        ReadKind::UnitByte => [stored.unwrap_or_else(|| to_u8(value)), 0, 0, 0],
        ReadKind::Float => value.to_le_bytes(),
        ReadKind::HalfFloat => {
            let half = f32_to_f16(value).to_le_bytes();
            [half[0], half[1], 0, 0]
        }
        ReadKind::Uint => {
            let int = stored.map_or_else(|| stored_int(value, float_plane), i64::from);
            (int.clamp(0, i64::from(u32::MAX)) as u32).to_le_bytes()
        }
        ReadKind::Int => {
            let int = stored.map_or_else(|| stored_int(value, float_plane), i64::from);
            (int.clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32).to_le_bytes()
        }
    }
}

/// Integer value of a stored component: the raw byte for 8-bit planes, truncated for floats.
#[inline(always)]
fn stored_int(v: f32, float_plane: bool) -> i64 {
    if float_plane {
        v as i64
    } else {
        (v * 255.0).round() as i64
    }
}

/// Encodes an `f32` as an IEEE-754 binary16 bit pattern, rounding to nearest even.
fn f32_to_f16(v: f32) -> u16 {
    let bits = v.to_bits();
    let sign = ((bits >> 16) & 0x8000) as u16;
    let exp = ((bits >> 23) & 0xFF) as i32;
    let mant = bits & 0x007F_FFFF;
    if exp == 0xFF {
        return sign | 0x7C00 | if mant != 0 { 0x0200 } else { 0 };
    }
    let unbiased = exp - 127 + 15;
    if unbiased >= 0x1F {
        return sign | 0x7C00;
    }
    if unbiased <= 0 {
        // Subnormal or zero: reinstate the implicit bit and round the shifted mantissa.
        if unbiased < -10 {
            return sign;
        }
        let mant = mant | 0x0080_0000;
        let shift = (14 - unbiased) as u32;
        let half = (mant >> shift) as u16;
        let rem = mant & ((1 << shift) - 1);
        let round = rem > (1 << (shift - 1)) || (rem == (1 << (shift - 1)) && half & 1 == 1);
        return sign | half.wrapping_add(u16::from(round));
    }
    let half = ((unbiased as u32) << 10) as u16 | (mant >> 13) as u16;
    let rem = mant & 0x1FFF;
    let round = rem > 0x1000 || (rem == 0x1000 && half & 1 == 1);
    sign | half.wrapping_add(u16::from(round))
}
