// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::lifecycle::RenderTarget;
use super::plane::{to_u8, ColorPlane};
use crate::texture::f32_to_f16;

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
pub(super) const GL_ALPHA: u32 = 0x1906;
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
pub(super) const GL_UNSIGNED_INT_2_10_10_10_REV: u32 = 0x8368;

/// Rounds `value` up to the next multiple of `alignment` (at least 1).
fn align_up(value: usize, alignment: usize) -> usize {
    let alignment = alignment.max(1);
    value.saturating_add(alignment - 1) / alignment * alignment
}

impl RenderTarget {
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
        // An uncapped RGBA/UNSIGNED_BYTE read is the typed path with no PACK offsets, and it
        // keeps the tight row-copy fast path for RGBA8 planes.
        let read = self.read_pixels_typed_capped(
            attachment,
            gl_x,
            gl_y,
            w as u32,
            h as u32,
            GL_RGBA,
            GL_UNSIGNED_BYTE,
            pack_alignment as u32,
            0,
            0,
            0,
            usize::MAX,
        );
        read.unwrap_or_default()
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
        let stride = align_up(row_bytes, pack_alignment) / 4;
        let Some(len) = stride.checked_mul(h as usize) else {
            return Vec::new();
        };
        let mut out = vec![0.0; len];
        let Some(Some(plane)) = self.colors.get(attachment) else {
            return out;
        };
        let dims = (i64::from(self.width), i64::from(self.height));
        let rect = (gl_x, gl_y, w as u32, h as u32);
        let layout = (stride * 4, 0, 16);
        for_each_read_row(
            dims,
            rect,
            self.width as usize,
            layout,
            |src, dst, texels| {
                let Some(dst) = out.get_mut(dst / 4..dst / 4 + texels * 4) else {
                    return;
                };
                for col in 0..texels {
                    let rgba = plane.read_rgba(src + col);
                    dst[col * 4..col * 4 + 4].copy_from_slice(&rgba);
                }
            },
        );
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
        let pixel_bytes = kind.pixel_bytes(channels);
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
        if u64::from(pack_skip_pixels) + u64::from(w) > row_texels {
            return Err(INVALID_VALUE);
        }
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
        let Some(Some(plane)) = self.colors.get(plane) else {
            return Ok(vec![0u8; total]);
        };
        let dims = (i64::from(self.width), i64::from(self.height));
        let src_stride = self.width as usize;
        let skip = (pack_skip_pixels as usize, pack_skip_rows as usize);
        let base = skip.1 * stride + skip.0 * pixel_bytes;
        let rect = (x, y, w, h);
        if format == GL_RGBA && kind == ReadKind::UnitByte {
            if let ColorPlane::Rgba8(px) = plane {
                let full = (self.width as usize)
                    .checked_mul(self.height as usize)
                    .and_then(|n| n.checked_mul(4));
                if full.is_some_and(|len| len <= px.bytes.len()) {
                    let layout = (stride, base, 4);
                    let src = px.as_bytes();
                    return Ok(read_rgba8(src, dims, rect, src_stride, layout, total));
                }
            }
        }
        let mut out = vec![0u8; total];
        let float_plane = plane.format().is_float();
        let layout = (stride, base, pixel_bytes);
        for_each_read_row(dims, rect, src_stride, layout, |src, dst, texels| {
            for col in 0..texels {
                let at = dst + col * pixel_bytes;
                let Some(slot) = out.get_mut(at..at + pixel_bytes) else {
                    continue;
                };
                write_texel(kind, plane, float_plane, src + col, channels, slot);
            }
        });
        Ok(out)
    }
}

/// Channel count and integer class of a `glReadPixels` format enum.
fn read_format(format: u32) -> Option<(usize, bool)> {
    Some(match format {
        GL_ALPHA | GL_RED => (1, false),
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
    Packed2_10_10_10Rev,
}

impl ReadKind {
    fn from_gl(ty: u32) -> Option<Self> {
        Some(match ty {
            GL_UNSIGNED_BYTE => Self::UnitByte,
            GL_FLOAT => Self::Float,
            GL_HALF_FLOAT | GL_HALF_FLOAT_OES => Self::HalfFloat,
            GL_UNSIGNED_INT => Self::Uint,
            GL_INT => Self::Int,
            GL_UNSIGNED_INT_2_10_10_10_REV => Self::Packed2_10_10_10Rev,
            _ => return None,
        })
    }

    fn component_bytes(self) -> usize {
        match self {
            Self::UnitByte => 1,
            Self::HalfFloat => 2,
            Self::Float | Self::Uint | Self::Int | Self::Packed2_10_10_10Rev => 4,
        }
    }

    fn pixel_bytes(self, channels: usize) -> usize {
        match self {
            Self::Packed2_10_10_10Rev => 4,
            _ => channels * self.component_bytes(),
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

/// Walks the visible rows of a bottom-up GL readback. `plane` is the top-down plane size in
/// texels, `rect` the `(x, y, w, h)` GL rectangle, `src_stride` the source row stride in
/// texels, and `dst` the `(stride, base, elem)` destination layout in bytes. `row` gets each
/// row's first source texel, destination byte offset and visible texel count.
fn for_each_read_row(
    plane: (i64, i64),
    rect: (i32, i32, u32, u32),
    src_stride: usize,
    dst: (usize, usize, usize),
    mut row: impl FnMut(usize, usize, usize),
) {
    let (plane_w, plane_h) = plane;
    let (x, y, w, h) = rect;
    let x0 = i64::from(x).max(0);
    let copy_w = ((i64::from(x) + i64::from(w)).min(plane_w) - x0).max(0) as usize;
    let first = (-i64::from(y)).max(0);
    let rows = ((plane_h - i64::from(y)).min(i64::from(h)) - first).max(0) as usize;
    if copy_w == 0 || rows == 0 {
        return;
    }
    let (dst_stride, dst_base, elem) = dst;
    let mut src_at = (plane_h - 1 - i64::from(y) - first) as usize * src_stride + x0 as usize;
    let mut dst_at = dst_base + first as usize * dst_stride + (x0 - i64::from(x)) as usize * elem;
    for _ in 0..rows {
        row(src_at, dst_at, copy_w);
        // Top-down rows run opposite to GL rows, so the source row walks backwards.
        src_at = src_at.wrapping_sub(src_stride);
        dst_at += dst_stride;
    }
}

/// Copies an RGBA/UNSIGNED_BYTE readback out of a full RGBA8 plane in GL bottom-up order.
/// A tight in-bounds layout is built without pre-zeroing; a padded one is zero-filled.
fn read_rgba8(
    src: &[u8],
    plane: (i64, i64),
    rect: (i32, i32, u32, u32),
    src_stride: usize,
    dst: (usize, usize, usize),
    total: usize,
) -> Vec<u8> {
    let (x, y, w, h) = rect;
    let row_bytes = w as usize * 4;
    let tight = dst.1 == 0
        && x >= 0
        && y >= 0
        && i64::from(x) + i64::from(w) <= plane.0
        && i64::from(y) + i64::from(h) <= plane.1
        && dst.0 == row_bytes
        && row_bytes.checked_mul(h as usize) == Some(total);
    if tight {
        let mut out = Vec::with_capacity(total);
        for_each_read_row(plane, rect, src_stride, dst, |src_at, _, texels| {
            let bytes = texels * 4;
            if let Some(row) = src.get(src_at * 4..src_at * 4 + bytes) {
                out.extend_from_slice(row);
            }
        });
        if out.len() == total {
            return out;
        }
    }
    let mut out = vec![0u8; total];
    for_each_read_row(plane, rect, src_stride, dst, |src_at, dst_at, texels| {
        let bytes = texels * 4;
        if let (Some(row), Some(slot)) = (
            src.get(src_at * 4..src_at * 4 + bytes),
            out.get_mut(dst_at..dst_at + bytes),
        ) {
            slot.copy_from_slice(row);
        }
    });
    out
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
    if kind == ReadKind::Packed2_10_10_10Rev {
        let rgba = plane.read_rgba(idx);
        let r = (rgba[0].clamp(0.0, 1.0) * 1023.0 + 0.5) as u32;
        let g = (rgba[1].clamp(0.0, 1.0) * 1023.0 + 0.5) as u32;
        let b = (rgba[2].clamp(0.0, 1.0) * 1023.0 + 0.5) as u32;
        let a = (rgba[3].clamp(0.0, 1.0) * 3.0 + 0.5) as u32;
        let word = r.min(1023) | (g.min(1023) << 10) | (b.min(1023) << 20) | (a.min(3) << 30);
        if let Some(dst) = slot.get_mut(..4) {
            dst.copy_from_slice(&word.to_le_bytes());
        }
        return;
    }
    let comp = kind.component_bytes();
    // GLES 3.0 §4.3.2: an sRGB plane returns its stored bytes for integer and
    // normalized-fixed destinations, and only decodes to linear for float reads.
    let stored = match plane {
        ColorPlane::Rgba8(px) if px.srgb => Some(px.bytes.as_slice()),
        _ => None,
    };
    let rgba = plane.read_rgba(idx);
    for (ch, &value) in rgba.iter().enumerate().take(channels) {
        let stored_byte = match stored {
            Some(bytes) => match bytes.get(idx * 4 + ch) {
                Some(&byte) => Some(byte),
                None => continue,
            },
            None => None,
        };
        let at = ch * comp;
        if let Some(dst) = slot.get_mut(at..at + comp) {
            encode_component(kind, value, stored_byte, float_plane, dst);
        }
    }
}

/// Encodes one read component into `dst`; `stored` is the raw byte of an sRGB plane component.
fn encode_component(
    kind: ReadKind,
    value: f32,
    stored: Option<u8>,
    float_plane: bool,
    dst: &mut [u8],
) {
    let bytes = if float_plane && matches!(kind, ReadKind::Uint | ReadKind::Int) {
        value.to_bits().to_le_bytes()
    } else {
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
            ReadKind::Packed2_10_10_10Rev => [0, 0, 0, 0],
        }
    };
    dst.copy_from_slice(&bytes[..dst.len()]);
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
