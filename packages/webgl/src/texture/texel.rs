// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;

pub(super) fn read_u16(bytes: &[u8], offset: usize) -> u16 {
    let lo = bytes.get(offset).copied().unwrap_or(0) as u16;
    let hi = bytes.get(offset + 1).copied().unwrap_or(0) as u16;
    lo | (hi << 8)
}

pub(super) fn read_u32(bytes: &[u8], offset: usize) -> u32 {
    let b0 = bytes.get(offset).copied().unwrap_or(0) as u32;
    let b1 = bytes.get(offset + 1).copied().unwrap_or(0) as u32;
    let b2 = bytes.get(offset + 2).copied().unwrap_or(0) as u32;
    let b3 = bytes.get(offset + 3).copied().unwrap_or(0) as u32;
    b0 | (b1 << 8) | (b2 << 16) | (b3 << 24)
}

/// Client pixel format (`GL_RED`, `GL_RG`, `GL_DEPTH_STENCIL`, ...), which owns channel count.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SrcFormat {
    Red,
    Rg,
    Rgb,
    Rgba,
    Alpha,
    Luminance,
    LuminanceAlpha,
    Depth,
    DepthStencil,
    RedInteger,
    RgInteger,
    RgbInteger,
    RgbaInteger,
}

impl SrcFormat {
    pub(super) fn from_gl(gl: u32) -> Option<Self> {
        match gl {
            0x1903 => Some(Self::Red),
            0x8227 => Some(Self::Rg),
            0x1907 | 0x8C40 => Some(Self::Rgb),
            0x1908 | 0x8C42 => Some(Self::Rgba),
            0x1906 => Some(Self::Alpha),
            0x1909 => Some(Self::Luminance),
            0x190A => Some(Self::LuminanceAlpha),
            0x1902 => Some(Self::Depth),
            0x84F9 => Some(Self::DepthStencil),
            0x8D94 => Some(Self::RedInteger),
            0x8228 => Some(Self::RgInteger),
            0x8D98 => Some(Self::RgbInteger),
            0x8D99 => Some(Self::RgbaInteger),
            _ => None,
        }
    }

    pub(super) fn channels(self) -> usize {
        match self {
            Self::Red
            | Self::Alpha
            | Self::Luminance
            | Self::Depth
            | Self::DepthStencil
            | Self::RedInteger => 1,
            Self::Rg | Self::LuminanceAlpha | Self::RgInteger => 2,
            Self::Rgb | Self::RgbInteger => 3,
            Self::Rgba | Self::RgbaInteger => 4,
        }
    }

    pub(super) fn is_integer(self) -> bool {
        matches!(
            self,
            Self::RedInteger | Self::RgInteger | Self::RgbInteger | Self::RgbaInteger
        )
    }

    pub(super) fn is_depth(self) -> bool {
        matches!(self, Self::Depth | Self::DepthStencil)
    }

    /// GLES 3.0 §3.8.3 channel expansion for a source with fewer than four components.
    /// Integer layouts expand missing channels and alpha as raw integer lane bits.
    pub(super) fn expand(self, c: [f32; 4]) -> [f32; 4] {
        let zero = f32::from_bits(0);
        let one = f32::from_bits(1);
        match self {
            Self::Red => [c[0], 0.0, 0.0, 1.0],
            Self::Rg => [c[0], c[1], 0.0, 1.0],
            Self::Rgb => [c[0], c[1], c[2], 1.0],
            Self::Rgba => c,
            Self::Alpha => [0.0, 0.0, 0.0, c[0]],
            Self::Luminance => [c[0], c[0], c[0], 1.0],
            Self::LuminanceAlpha => [c[0], c[0], c[0], c[1]],
            Self::Depth | Self::DepthStencil => [c[0], c[0], c[0], 1.0],
            Self::RedInteger => [c[0], zero, zero, one],
            Self::RgInteger => [c[0], c[1], zero, one],
            Self::RgbInteger => [c[0], c[1], c[2], one],
            Self::RgbaInteger => c,
        }
    }
}

pub(super) fn type_layout(comps: usize, ty: TexDataType) -> (usize, usize, bool) {
    match ty {
        TexDataType::UnsignedByte | TexDataType::Byte => (comps, 1, false),
        TexDataType::UnsignedShort | TexDataType::Short | TexDataType::HalfFloat => {
            (comps, 2, false)
        }
        TexDataType::Float
        | TexDataType::UnsignedInt
        | TexDataType::Int
        | TexDataType::UnsignedInt248 => (comps, 4, false),
        TexDataType::UnsignedShort565
        | TexDataType::UnsignedShort4444
        | TexDataType::UnsignedShort5551 => (1, 2, true),
        TexDataType::UnsignedInt2101010Rev
        | TexDataType::UnsignedInt10F11F11FRev
        | TexDataType::UnsignedInt5999Rev => (1, 4, true),
        TexDataType::Float32UnsignedInt248Rev => (1, 8, true),
    }
}

pub(super) fn packed_rgba(ty: TexDataType, v: u16) -> [f32; 4] {
    match ty {
        TexDataType::UnsignedShort565 => {
            let r = (v >> 11) & 0x1f;
            let g = (v >> 5) & 0x3f;
            let b = v & 0x1f;
            [r as f32 / 31.0, g as f32 / 63.0, b as f32 / 31.0, 1.0]
        }
        TexDataType::UnsignedShort4444 => {
            let r = (v >> 12) & 0xf;
            let g = (v >> 8) & 0xf;
            let b = (v >> 4) & 0xf;
            let a = v & 0xf;
            [
                r as f32 / 15.0,
                g as f32 / 15.0,
                b as f32 / 15.0,
                a as f32 / 15.0,
            ]
        }
        _ => {
            let r = (v >> 11) & 0x1f;
            let g = (v >> 6) & 0x1f;
            let b = (v >> 1) & 0x1f;
            let a = v & 0x1;
            [r as f32 / 31.0, g as f32 / 31.0, b as f32 / 31.0, a as f32]
        }
    }
}

/// Decodes an unsigned 11-bit float: 5 exponent bits (bias 15) and 6 mantissa bits.
fn decode_float11(bits: u32) -> f32 {
    let e = (bits >> 6) & 0x1f;
    let m = bits & 0x3f;
    if e == 0 {
        return m as f32 * f32::from_bits((127 - 20) << 23);
    }
    if e == 31 {
        return if m == 0 { f32::INFINITY } else { f32::NAN };
    }
    f32::from_bits(((e + 112) << 23) | (m << 17))
}

/// Decodes an unsigned 10-bit float: 5 exponent bits (bias 15) and 5 mantissa bits.
fn decode_float10(bits: u32) -> f32 {
    let e = (bits >> 5) & 0x1f;
    let m = bits & 0x1f;
    if e == 0 {
        return m as f32 * f32::from_bits((127 - 19) << 23);
    }
    if e == 31 {
        return if m == 0 { f32::INFINITY } else { f32::NAN };
    }
    f32::from_bits(((e + 112) << 23) | (m << 18))
}

/// Reads one packed client texel of any width, zero-padding missing bytes.
pub(super) fn read_packed_rgba(
    ty: TexDataType,
    bytes: &[u8],
    offset: usize,
    integer: bool,
) -> [f32; 4] {
    match ty {
        TexDataType::UnsignedInt2101010Rev => {
            let v = read_u32(bytes, offset);
            let r = v & 0x3ff;
            let g = (v >> 10) & 0x3ff;
            let b = (v >> 20) & 0x3ff;
            let a = (v >> 30) & 0x3;
            if integer {
                [
                    f32::from_bits(r),
                    f32::from_bits(g),
                    f32::from_bits(b),
                    f32::from_bits(a),
                ]
            } else {
                [
                    r as f32 / 1023.0,
                    g as f32 / 1023.0,
                    b as f32 / 1023.0,
                    a as f32 / 3.0,
                ]
            }
        }
        TexDataType::UnsignedInt10F11F11FRev => {
            let v = read_u32(bytes, offset);
            [
                decode_float11(v & 0x7ff),
                decode_float11((v >> 11) & 0x7ff),
                decode_float10((v >> 22) & 0x3ff),
                1.0,
            ]
        }
        TexDataType::UnsignedInt5999Rev => {
            let v = read_u32(bytes, offset);
            let r = (v & 0x1ff) as f32;
            let g = ((v >> 9) & 0x1ff) as f32;
            let b = ((v >> 18) & 0x1ff) as f32;
            let exp = (v >> 27) & 0x1f;
            let scale = f32::from_bits((exp + 103) << 23);
            [r * scale, g * scale, b * scale, 1.0]
        }
        TexDataType::Float32UnsignedInt248Rev => {
            let d = f32::from_bits(read_u32(bytes, offset));
            [d, d, d, 1.0]
        }
        _ => packed_rgba(ty, read_u16(bytes, offset)),
    }
}

/// Reads one component of a normalized source type, mapping integer ranges to `[0, 1]`.
pub(super) fn read_component(
    bytes: Option<&[u8]>,
    offset: usize,
    comp_bytes: usize,
    ty: TexDataType,
) -> f32 {
    let Some(bytes) = bytes else {
        return 0.0;
    };
    match (ty, comp_bytes) {
        (TexDataType::UnsignedByte, 1) => from_u8(bytes.get(offset).copied().unwrap_or(0)),
        (TexDataType::Byte, 1) => {
            (bytes.get(offset).copied().unwrap_or(0) as i8 as f32 / 127.0).clamp(-1.0, 1.0)
        }
        (TexDataType::UnsignedShort, 2) => read_u16(bytes, offset) as f32 / 65535.0,
        (TexDataType::Short, 2) => {
            (read_u16(bytes, offset) as i16 as f32 / 32767.0).clamp(-1.0, 1.0)
        }
        (TexDataType::UnsignedInt, 4) => read_u32(bytes, offset) as f32 / 4_294_967_295.0,
        (TexDataType::Int, 4) => {
            (read_u32(bytes, offset) as i32 as f32 / 2_147_483_647.0).clamp(-1.0, 1.0)
        }
        (TexDataType::HalfFloat, 2) => f16_to_f32(read_u16(bytes, offset)),
        _ => f32::from_bits(read_u32(bytes, offset)),
    }
}

/// Reads one integer component as a raw 32-bit two's-complement lane for
/// `isampler`/`usampler` storage.
pub(super) fn read_component_raw(
    bytes: Option<&[u8]>,
    offset: usize,
    comp_bytes: usize,
    ty: TexDataType,
) -> f32 {
    let Some(bytes) = bytes else {
        return f32::from_bits(0);
    };
    match (ty, comp_bytes) {
        (TexDataType::UnsignedByte, 1) => {
            f32::from_bits(u32::from(bytes.get(offset).copied().unwrap_or(0)))
        }
        (TexDataType::Byte, 1) => {
            f32::from_bits(bytes.get(offset).copied().unwrap_or(0) as i8 as i32 as u32)
        }
        (TexDataType::UnsignedShort, 2) => f32::from_bits(u32::from(read_u16(bytes, offset))),
        (TexDataType::Short, 2) => f32::from_bits(read_u16(bytes, offset) as i16 as i32 as u32),
        (TexDataType::UnsignedInt, 4) | (TexDataType::Int, 4) => {
            f32::from_bits(read_u32(bytes, offset))
        }
        (TexDataType::HalfFloat, 2) => f16_to_f32(read_u16(bytes, offset)),
        _ => f32::from_bits(read_u32(bytes, offset)),
    }
}

/// Decodes a client pixel array into RGBA texels, padding short buffers with zero bytes.
pub(super) fn decode_texels(
    width: u32,
    height: u32,
    format: TexFormat,
    ty: TexDataType,
    bytes: Option<&[u8]>,
    unpack: UnpackParams,
) -> TexelData {
    decode_src_texels(
        width,
        height,
        1,
        SrcFormat::from_internal(format),
        ty,
        format,
        bytes,
        unpack,
        false,
        false,
    )
    .unwrap_or_else(|_| {
        let texels = (width as usize).saturating_mul(height as usize);
        if format == TexFormat::R32F {
            TexelData::R32F(vec![0.0; texels])
        } else if format == TexFormat::Rg32F {
            TexelData::Rg32F(vec![0.0; texels * 2])
        } else if format.stores_f16() {
            TexelData::F16(Rc::new(vec![0; texels * 4]))
        } else if format.is_u8_integer() {
            zeroed_for_format(width, height, 1, format)
        } else {
            zeroed_texels(width, height, format.is_float() || format.is_integer())
        }
    })
}

impl SrcFormat {
    /// The client-side channel layout implied by an internal format, for legacy uploads.
    pub(super) fn from_internal(format: TexFormat) -> Self {
        match format {
            TexFormat::Rgba8 | TexFormat::Rgba16F | TexFormat::Rgba32F | TexFormat::Srgb8Alpha8 => {
                Self::Rgba
            }
            TexFormat::Rgba8I
            | TexFormat::Rgba8Ui
            | TexFormat::Rgba16I
            | TexFormat::Rgba16Ui
            | TexFormat::Rgba32I
            | TexFormat::Rgba32Ui => Self::RgbaInteger,
            TexFormat::Rgb8 | TexFormat::Srgb8 => Self::Rgb,
            TexFormat::Alpha8 => Self::Alpha,
            TexFormat::Luminance8 => Self::Luminance,
            TexFormat::LuminanceAlpha8 => Self::LuminanceAlpha,
            TexFormat::R8 | TexFormat::R32F => Self::Red,
            TexFormat::R8I
            | TexFormat::R8Ui
            | TexFormat::R16I
            | TexFormat::R16Ui
            | TexFormat::R32I
            | TexFormat::R32Ui => Self::RedInteger,
            TexFormat::Rg8 | TexFormat::Rg32F => Self::Rg,
            TexFormat::Rg8I
            | TexFormat::Rg8Ui
            | TexFormat::Rg16I
            | TexFormat::Rg16Ui
            | TexFormat::Rg32I
            | TexFormat::Rg32Ui => Self::RgInteger,
            TexFormat::Depth32F => Self::Depth,
            TexFormat::Depth24Stencil8 => Self::DepthStencil,
            TexFormat::Compressed(_) => Self::Rgba,
        }
    }
}

/// True when a client `format` enum names one of the GLES 3.0 integer channel layouts.
pub(super) fn is_integer_client_format(src_format: u32) -> bool {
    SrcFormat::from_gl(src_format).is_some_and(SrcFormat::is_integer)
}

/// True when decoded texels are stored as `f32` (16 B each) instead of `u8` (4 B each).
pub(super) fn decode_stores_f32(internal: TexFormat, integer_src: bool, ty: TexDataType) -> bool {
    if internal.is_u8_integer() {
        return false;
    }
    internal.is_float()
        || internal.is_integer()
        || integer_src
        || matches!(
            ty,
            TexDataType::Float
                | TexDataType::HalfFloat
                | TexDataType::UnsignedInt10F11F11FRev
                | TexDataType::UnsignedInt5999Rev
                | TexDataType::Float32UnsignedInt248Rev
        )
}

/// True when an `Rgba32F` upload stores normalized RGBA/RGB bytes as compact `U8` texels.
pub(super) fn compact_rgba32f_source(
    internal: TexFormat,
    src_format: u32,
    ty: TexDataType,
) -> bool {
    internal == TexFormat::Rgba32F
        && ty == TexDataType::UnsignedByte
        && matches!(
            SrcFormat::from_gl(src_format),
            Some(SrcFormat::Rgba | SrcFormat::Rgb)
        )
}

/// Client bytes that already are the stored RGBA texels, with no unpack transform applied.
/// Only a plain top-down `RGBA` upload of `RGBA8`/`RGBA32F` qualifies: `flip_y`,
/// `premultiply_alpha`, a row length or any skip would move bytes, and a padded row stride
/// means the source is not one contiguous image.
#[allow(clippy::too_many_arguments)]
pub(super) fn direct_upload(
    width: u32,
    height: u32,
    internal: TexFormat,
    src: SrcFormat,
    ty: TexDataType,
    data: Option<&[u8]>,
    unpack: UnpackParams,
    is_3d: bool,
) -> Option<TexelData> {
    if unpack.flip_y
        || unpack.premultiply_alpha
        || unpack.row_length != 0
        || unpack.skip_pixels != 0
        || unpack.skip_rows != 0
        || (is_3d && (unpack.image_height != 0 || unpack.skip_images != 0))
    {
        return None;
    }
    let bytes = data?;
    let texel_bytes = match (internal, src, ty) {
        (TexFormat::Rgba8, SrcFormat::Rgba, TexDataType::UnsignedByte) => 4,
        (TexFormat::Rgba16F, SrcFormat::Rgba, TexDataType::HalfFloat) => 8,
        (TexFormat::Rgba32F, SrcFormat::Rgba, TexDataType::Float) => 16,
        _ => return None,
    };
    let row_bytes = (width as usize).checked_mul(texel_bytes)?;
    // A row padded for `GL_UNPACK_ALIGNMENT` is not contiguous, so the general decoder runs.
    if aligned_stride(row_bytes, unpack.alignment) != row_bytes {
        return None;
    }
    let len = row_bytes.checked_mul(height as usize)?;
    if bytes.len() != len {
        return None;
    }
    Some(match texel_bytes {
        4 => TexelData::U8(Rc::new(bytes.to_vec())),
        8 => TexelData::F16(Rc::new(
            bytes
                .chunks_exact(2)
                .map(|c| u16::from_le_bytes([c[0], c[1]]))
                .collect(),
        )),
        // `Float` storage is a raw bit copy of each 32-bit component, so no decode is needed.
        _ => TexelData::F32(Rc::new(
            bytes
                .chunks_exact(4)
                .map(|c| f32::from_le_bytes([c[0], c[1], c[2], c[3]]))
                .collect(),
        )),
    })
}

const fn build_unorm_lut<const N: usize>() -> [u8; N] {
    let mut lut = [0u8; N];
    let max = (N - 1) as u32;
    let half = max / 2;
    let mut i = 0;
    while i < N {
        lut[i] = ((i as u32 * 255 + half) / max) as u8;
        i += 1;
    }
    lut
}

static U5_TO_U8: [u8; 32] = build_unorm_lut::<32>();
static U6_TO_U8: [u8; 64] = build_unorm_lut::<64>();

#[allow(clippy::too_many_arguments)]
pub(super) fn validate_unpack_bounds(
    width: u32,
    height: u32,
    depth: u32,
    texel_bytes: usize,
    stride: usize,
    image_stride: usize,
    skip_images: u32,
    is_3d: bool,
    unpack: UnpackParams,
    bytes_len: usize,
) -> Result<(), u32> {
    let effective_row_len = if unpack.row_length > 0 {
        unpack.row_length
    } else {
        width as usize
    };
    if unpack.skip_pixels.saturating_add(width as usize) > effective_row_len {
        return Err(GL_INVALID_OPERATION);
    }
    if is_3d {
        let effective_img_h = if unpack.image_height > 0 {
            unpack.image_height as usize
        } else {
            height as usize
        };
        if unpack.skip_rows.saturating_add(height as usize) > effective_img_h {
            return Err(GL_INVALID_OPERATION);
        }
    }
    if width > 0 && height > 0 && depth > 0 {
        let last_image = skip_images as usize + depth as usize - 1;
        let last_row = unpack
            .skip_rows
            .saturating_add((height as usize).saturating_sub(1));
        let required = last_image
            .saturating_mul(image_stride)
            .saturating_add(last_row.saturating_mul(stride))
            .saturating_add(unpack.skip_pixels.saturating_mul(texel_bytes))
            .saturating_add(width as usize * texel_bytes);
        if bytes_len < required {
            return Err(GL_INVALID_OPERATION);
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn decode_fast_rows(
    out: &mut TexelData,
    internal: TexFormat,
    src: SrcFormat,
    ty: TexDataType,
    bytes: &[u8],
    width: usize,
    height: usize,
    depth: usize,
    skip_images: usize,
    stride: usize,
    image_stride: usize,
    texel_bytes: usize,
    unpack: UnpackParams,
) -> bool {
    let skip_bytes = unpack.skip_pixels.saturating_mul(texel_bytes);
    let src_row_bytes = width.saturating_mul(texel_bytes);

    match out {
        TexelData::U8(out_bytes) if !internal.is_u8_integer() => {
            let out_bytes = Rc::make_mut(out_bytes);
            if ty == TexDataType::UnsignedByte && !unpack.premultiply_alpha {
                if !matches!(
                    src,
                    SrcFormat::Rgba
                        | SrcFormat::Rgb
                        | SrcFormat::Red
                        | SrcFormat::Rg
                        | SrcFormat::Alpha
                        | SrcFormat::Luminance
                        | SrcFormat::LuminanceAlpha
                ) {
                    return false;
                }
                let row_out_bytes = width.saturating_mul(4);
                let image_out_bytes = row_out_bytes.saturating_mul(height);
                for image in 0..depth {
                    let src_image = skip_images + image;
                    let dst_image = image.saturating_mul(image_out_bytes);
                    for row in 0..height {
                        let src_row = if unpack.flip_y { height - 1 - row } else { row };
                        let row_start = src_image
                            .saturating_mul(image_stride)
                            .saturating_add(
                                unpack
                                    .skip_rows
                                    .saturating_add(src_row)
                                    .saturating_mul(stride),
                            )
                            .saturating_add(skip_bytes);
                        let dst_start = dst_image.saturating_add(row.saturating_mul(row_out_bytes));
                        let Some(dst_row) = out_bytes.get_mut(dst_start..dst_start + row_out_bytes)
                        else {
                            continue;
                        };
                        if src == SrcFormat::Rgba {
                            let copy = row_out_bytes.min(bytes.len().saturating_sub(row_start));
                            if copy > 0 {
                                dst_row[..copy]
                                    .copy_from_slice(&bytes[row_start..row_start + copy]);
                            }
                            continue;
                        }
                        let avail = bytes.len().saturating_sub(row_start);
                        let full = (avail / texel_bytes).min(width);
                        let src_slice = &bytes[row_start..row_start + full * texel_bytes];
                        let (dst_chunks, _) = dst_row[..full * 4].as_chunks_mut::<4>();
                        match src {
                            SrcFormat::Rgb => {
                                let (s3, _) = src_slice.as_chunks::<3>();
                                for (d, s) in dst_chunks.iter_mut().zip(s3) {
                                    *d = [s[0], s[1], s[2], 255];
                                }
                            }
                            SrcFormat::Red => {
                                for (d, &r) in dst_chunks.iter_mut().zip(src_slice) {
                                    *d = [r, 0, 0, 255];
                                }
                            }
                            SrcFormat::Rg => {
                                let (s2, _) = src_slice.as_chunks::<2>();
                                for (d, s) in dst_chunks.iter_mut().zip(s2) {
                                    *d = [s[0], s[1], 0, 255];
                                }
                            }
                            SrcFormat::Alpha => {
                                for (d, &a) in dst_chunks.iter_mut().zip(src_slice) {
                                    *d = [0, 0, 0, a];
                                }
                            }
                            SrcFormat::Luminance => {
                                for (d, &l) in dst_chunks.iter_mut().zip(src_slice) {
                                    *d = [l, l, l, 255];
                                }
                            }
                            SrcFormat::LuminanceAlpha => {
                                let (s2, _) = src_slice.as_chunks::<2>();
                                for (d, s) in dst_chunks.iter_mut().zip(s2) {
                                    *d = [s[0], s[0], s[0], s[1]];
                                }
                            }
                            _ => unreachable!(),
                        }
                        if full < width {
                            for col in full..width {
                                let off = row_start + col * texel_bytes;
                                let b = |i| bytes.get(off + i).copied().unwrap_or(0);
                                let px = match src {
                                    SrcFormat::Rgb => [b(0), b(1), b(2), 255],
                                    SrcFormat::Red => [b(0), 0, 0, 255],
                                    SrcFormat::Rg => [b(0), b(1), 0, 255],
                                    SrcFormat::Alpha => [0, 0, 0, b(0)],
                                    SrcFormat::Luminance => {
                                        let l = b(0);
                                        [l, l, l, 255]
                                    }
                                    SrcFormat::LuminanceAlpha => {
                                        let l = b(0);
                                        [l, l, l, b(1)]
                                    }
                                    _ => unreachable!(),
                                };
                                dst_row[col * 4..col * 4 + 4].copy_from_slice(&px);
                            }
                        }
                    }
                }
                return true;
            }
            if ty == TexDataType::UnsignedByte && unpack.premultiply_alpha && src == SrcFormat::Rgba
            {
                let row_out_bytes = width.saturating_mul(4);
                let image_out_bytes = row_out_bytes.saturating_mul(height);
                for image in 0..depth {
                    let src_image = skip_images + image;
                    let dst_image = image.saturating_mul(image_out_bytes);
                    for row in 0..height {
                        let src_row = if unpack.flip_y { height - 1 - row } else { row };
                        let row_start = src_image
                            .saturating_mul(image_stride)
                            .saturating_add(
                                unpack
                                    .skip_rows
                                    .saturating_add(src_row)
                                    .saturating_mul(stride),
                            )
                            .saturating_add(skip_bytes);
                        let dst_start = dst_image.saturating_add(row.saturating_mul(row_out_bytes));
                        let Some(dst_row) = out_bytes.get_mut(dst_start..dst_start + row_out_bytes)
                        else {
                            continue;
                        };
                        let avail = bytes.len().saturating_sub(row_start);
                        let full = (avail / 4).min(width);
                        let (s4, _) = bytes[row_start..row_start + full * 4].as_chunks::<4>();
                        let (d4, _) = dst_row[..full * 4].as_chunks_mut::<4>();
                        for (d, s) in d4.iter_mut().zip(s4) {
                            let a = u32::from(s[3]);
                            *d = [
                                ((u32::from(s[0]) * a + 127) / 255) as u8,
                                ((u32::from(s[1]) * a + 127) / 255) as u8,
                                ((u32::from(s[2]) * a + 127) / 255) as u8,
                                s[3],
                            ];
                        }
                        for col in full..width {
                            let off = row_start + col * 4;
                            let r = bytes.get(off).copied().unwrap_or(0);
                            let g = bytes.get(off + 1).copied().unwrap_or(0);
                            let b = bytes.get(off + 2).copied().unwrap_or(0);
                            let a = bytes.get(off + 3).copied().unwrap_or(0);
                            let au = u32::from(a);
                            dst_row[col * 4..col * 4 + 4].copy_from_slice(&[
                                ((u32::from(r) * au + 127) / 255) as u8,
                                ((u32::from(g) * au + 127) / 255) as u8,
                                ((u32::from(b) * au + 127) / 255) as u8,
                                a,
                            ]);
                        }
                    }
                }
                return true;
            }
            if !unpack.premultiply_alpha
                && matches!(
                    ty,
                    TexDataType::UnsignedShort565
                        | TexDataType::UnsignedShort4444
                        | TexDataType::UnsignedShort5551
                )
            {
                let row_out_bytes = width.saturating_mul(4);
                let image_out_bytes = row_out_bytes.saturating_mul(height);
                for image in 0..depth {
                    let src_image = skip_images + image;
                    let dst_image = image.saturating_mul(image_out_bytes);
                    for row in 0..height {
                        let src_row = if unpack.flip_y { height - 1 - row } else { row };
                        let row_start = src_image
                            .saturating_mul(image_stride)
                            .saturating_add(
                                unpack
                                    .skip_rows
                                    .saturating_add(src_row)
                                    .saturating_mul(stride),
                            )
                            .saturating_add(skip_bytes);
                        let dst_start = dst_image.saturating_add(row.saturating_mul(row_out_bytes));
                        let Some(dst_row) = out_bytes.get_mut(dst_start..dst_start + row_out_bytes)
                        else {
                            continue;
                        };
                        let avail = bytes.len().saturating_sub(row_start);
                        let full = (avail / 2).min(width);
                        let (s2, _) = bytes[row_start..row_start + full * 2].as_chunks::<2>();
                        let (d4, _) = dst_row[..full * 4].as_chunks_mut::<4>();
                        match ty {
                            TexDataType::UnsignedShort565 => {
                                for (d, s) in d4.iter_mut().zip(s2) {
                                    let v = u16::from_le_bytes(*s) as usize;
                                    *d = [
                                        U5_TO_U8[(v >> 11) & 0x1f],
                                        U6_TO_U8[(v >> 5) & 0x3f],
                                        U5_TO_U8[v & 0x1f],
                                        255,
                                    ];
                                }
                            }
                            TexDataType::UnsignedShort4444 => {
                                for (d, s) in d4.iter_mut().zip(s2) {
                                    let v = u16::from_le_bytes(*s);
                                    *d = [
                                        (((v >> 12) & 0xf) * 17) as u8,
                                        (((v >> 8) & 0xf) * 17) as u8,
                                        (((v >> 4) & 0xf) * 17) as u8,
                                        ((v & 0xf) * 17) as u8,
                                    ];
                                }
                            }
                            TexDataType::UnsignedShort5551 => {
                                for (d, s) in d4.iter_mut().zip(s2) {
                                    let v = u16::from_le_bytes(*s) as usize;
                                    *d = [
                                        U5_TO_U8[(v >> 11) & 0x1f],
                                        U5_TO_U8[(v >> 6) & 0x1f],
                                        U5_TO_U8[(v >> 1) & 0x1f],
                                        if (v & 1) != 0 { 255 } else { 0 },
                                    ];
                                }
                            }
                            _ => unreachable!(),
                        }
                        for col in full..width {
                            let v = read_u16(bytes, row_start + col * 2) as usize;
                            let px = match ty {
                                TexDataType::UnsignedShort565 => [
                                    U5_TO_U8[(v >> 11) & 0x1f],
                                    U6_TO_U8[(v >> 5) & 0x3f],
                                    U5_TO_U8[v & 0x1f],
                                    255,
                                ],
                                TexDataType::UnsignedShort4444 => [
                                    (((v >> 12) & 0xf) * 17) as u8,
                                    (((v >> 8) & 0xf) * 17) as u8,
                                    (((v >> 4) & 0xf) * 17) as u8,
                                    ((v & 0xf) * 17) as u8,
                                ],
                                _ => [
                                    U5_TO_U8[(v >> 11) & 0x1f],
                                    U5_TO_U8[(v >> 6) & 0x1f],
                                    U5_TO_U8[(v >> 1) & 0x1f],
                                    if (v & 1) != 0 { 255 } else { 0 },
                                ],
                            };
                            dst_row[col * 4..col * 4 + 4].copy_from_slice(&px);
                        }
                    }
                }
                return true;
            }
            false
        }
        TexelData::F16(out_f16)
            if ty == TexDataType::HalfFloat
                && !unpack.premultiply_alpha
                && matches!(
                    src,
                    SrcFormat::Red | SrcFormat::Rg | SrcFormat::Rgb | SrcFormat::Rgba
                ) =>
        {
            let out_f16 = Rc::make_mut(out_f16);
            const HALF_ONE: u16 = 0x3c00;
            let row_out = width.saturating_mul(4);
            let image_out = row_out.saturating_mul(height);
            for image in 0..depth {
                let src_image = skip_images + image;
                let dst_image = image.saturating_mul(image_out);
                for row in 0..height {
                    let src_row = if unpack.flip_y { height - 1 - row } else { row };
                    let row_start = src_image
                        .saturating_mul(image_stride)
                        .saturating_add(
                            unpack
                                .skip_rows
                                .saturating_add(src_row)
                                .saturating_mul(stride),
                        )
                        .saturating_add(skip_bytes);
                    let dst_start = dst_image.saturating_add(row.saturating_mul(row_out));
                    let Some(dst_row) = out_f16.get_mut(dst_start..dst_start + row_out) else {
                        continue;
                    };
                    let avail = bytes.len().saturating_sub(row_start);
                    let full = (avail / texel_bytes).min(width);
                    let src_slice = &bytes[row_start..row_start + full * texel_bytes];
                    let (d4, _) = dst_row[..full * 4].as_chunks_mut::<4>();
                    match src {
                        SrcFormat::Red => {
                            let (s2, _) = src_slice.as_chunks::<2>();
                            for (d, s) in d4.iter_mut().zip(s2) {
                                *d = [u16::from_le_bytes(*s), 0, 0, HALF_ONE];
                            }
                        }
                        SrcFormat::Rg => {
                            let (s4, _) = src_slice.as_chunks::<4>();
                            for (d, s) in d4.iter_mut().zip(s4) {
                                *d = [
                                    u16::from_le_bytes([s[0], s[1]]),
                                    u16::from_le_bytes([s[2], s[3]]),
                                    0,
                                    HALF_ONE,
                                ];
                            }
                        }
                        SrcFormat::Rgb => {
                            let (s6, _) = src_slice.as_chunks::<6>();
                            for (d, s) in d4.iter_mut().zip(s6) {
                                *d = [
                                    u16::from_le_bytes([s[0], s[1]]),
                                    u16::from_le_bytes([s[2], s[3]]),
                                    u16::from_le_bytes([s[4], s[5]]),
                                    HALF_ONE,
                                ];
                            }
                        }
                        SrcFormat::Rgba => {
                            let (s8, _) = src_slice.as_chunks::<8>();
                            for (d, s) in d4.iter_mut().zip(s8) {
                                *d = [
                                    u16::from_le_bytes([s[0], s[1]]),
                                    u16::from_le_bytes([s[2], s[3]]),
                                    u16::from_le_bytes([s[4], s[5]]),
                                    u16::from_le_bytes([s[6], s[7]]),
                                ];
                            }
                        }
                        _ => unreachable!(),
                    }
                    for col in full..width {
                        let off = row_start + col * texel_bytes;
                        let px = match src {
                            SrcFormat::Red => [read_u16(bytes, off), 0, 0, HALF_ONE],
                            SrcFormat::Rg => {
                                [read_u16(bytes, off), read_u16(bytes, off + 2), 0, HALF_ONE]
                            }
                            SrcFormat::Rgb => [
                                read_u16(bytes, off),
                                read_u16(bytes, off + 2),
                                read_u16(bytes, off + 4),
                                HALF_ONE,
                            ],
                            SrcFormat::Rgba => [
                                read_u16(bytes, off),
                                read_u16(bytes, off + 2),
                                read_u16(bytes, off + 4),
                                read_u16(bytes, off + 6),
                            ],
                            _ => unreachable!(),
                        };
                        dst_row[col * 4..col * 4 + 4].copy_from_slice(&px);
                    }
                }
            }
            true
        }
        TexelData::F32(out_f32)
            if ty == TexDataType::Float
                && !unpack.premultiply_alpha
                && matches!(
                    src,
                    SrcFormat::Red | SrcFormat::Rg | SrcFormat::Rgb | SrcFormat::Rgba
                ) =>
        {
            let out_f32 = std::rc::Rc::make_mut(out_f32);
            let row_out = width.saturating_mul(4);
            let image_out = row_out.saturating_mul(height);
            for image in 0..depth {
                let src_image = skip_images + image;
                let dst_image = image.saturating_mul(image_out);
                for row in 0..height {
                    let src_row = if unpack.flip_y { height - 1 - row } else { row };
                    let row_start = src_image
                        .saturating_mul(image_stride)
                        .saturating_add(
                            unpack
                                .skip_rows
                                .saturating_add(src_row)
                                .saturating_mul(stride),
                        )
                        .saturating_add(skip_bytes);
                    let dst_start = dst_image.saturating_add(row.saturating_mul(row_out));
                    let Some(dst_row) = out_f32.get_mut(dst_start..dst_start + row_out) else {
                        continue;
                    };
                    if row_start + src_row_bytes > bytes.len() {
                        return false;
                    }
                    let src_slice = &bytes[row_start..row_start + src_row_bytes];
                    let (d4, _) = dst_row.as_chunks_mut::<4>();
                    match src {
                        SrcFormat::Red => {
                            let (s4, _) = src_slice.as_chunks::<4>();
                            for (d, s) in d4.iter_mut().zip(s4) {
                                *d = [f32::from_le_bytes(*s), 0.0, 0.0, 1.0];
                            }
                        }
                        SrcFormat::Rg => {
                            let (s8, _) = src_slice.as_chunks::<8>();
                            for (d, s) in d4.iter_mut().zip(s8) {
                                *d = [
                                    f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                                    f32::from_le_bytes([s[4], s[5], s[6], s[7]]),
                                    0.0,
                                    1.0,
                                ];
                            }
                        }
                        SrcFormat::Rgb => {
                            let (s12, _) = src_slice.as_chunks::<12>();
                            for (d, s) in d4.iter_mut().zip(s12) {
                                *d = [
                                    f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                                    f32::from_le_bytes([s[4], s[5], s[6], s[7]]),
                                    f32::from_le_bytes([s[8], s[9], s[10], s[11]]),
                                    1.0,
                                ];
                            }
                        }
                        SrcFormat::Rgba => {
                            let (s16, _) = src_slice.as_chunks::<16>();
                            for (d, s) in d4.iter_mut().zip(s16) {
                                *d = [
                                    f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                                    f32::from_le_bytes([s[4], s[5], s[6], s[7]]),
                                    f32::from_le_bytes([s[8], s[9], s[10], s[11]]),
                                    f32::from_le_bytes([s[12], s[13], s[14], s[15]]),
                                ];
                            }
                        }
                        _ => unreachable!(),
                    }
                }
            }
            true
        }
        _ => false,
    }
}

/// Decodes `depth` client images into RGBA texels in the storage `internal` asks for.
/// `is_3d` gates `UNPACK_SKIP_IMAGES`/`UNPACK_IMAGE_HEIGHT`, which ES 3.0 defines only for
/// `texImage3D`/`texSubImage3D` transfers and ignores for 2D and cube uploads.
#[allow(clippy::too_many_arguments)]
pub(super) fn decode_src_texels(
    width: u32,
    height: u32,
    depth: u32,
    src: SrcFormat,
    ty: TexDataType,
    internal: TexFormat,
    bytes: Option<&[u8]>,
    unpack: UnpackParams,
    require_full: bool,
    is_3d: bool,
) -> Result<TexelData, u32> {
    let depth = depth.max(1);
    let integer = src.is_integer() || internal.is_integer();
    let depth_src = src.is_depth();
    let compact_u8_float = internal == TexFormat::Rgba32F
        && (bytes.is_none()
            || (ty == TexDataType::UnsignedByte
                && matches!(src, SrcFormat::Rgba | SrcFormat::Rgb)));
    let float_out = !compact_u8_float && decode_stores_f32(internal, src.is_integer(), ty);
    let comps = src.channels();
    let (_, comp_bytes, packed) = type_layout(comps, ty);
    // A packed 24:8 `DEPTH_STENCIL` texel is one 32-bit word, not four channels.
    let packed_depth = src == SrcFormat::DepthStencil && ty == TexDataType::UnsignedInt248;
    let texel_bytes = if packed_depth {
        4
    } else if packed {
        comp_bytes
    } else {
        comps * comp_bytes
    };
    let row_texels = if unpack.row_length > 0 {
        unpack.row_length
    } else {
        width as usize
    };
    let stride = aligned_stride(row_texels.saturating_mul(texel_bytes), unpack.alignment);
    let (image_height, skip_images) = if is_3d {
        (unpack.image_height, unpack.skip_images)
    } else {
        (0, 0)
    };
    let image_rows = if image_height > 0 {
        image_height as usize
    } else {
        height as usize
    };
    let image_stride = stride.saturating_mul(image_rows);
    if require_full {
        if let Some(bytes) = bytes {
            validate_unpack_bounds(
                width,
                height,
                depth,
                texel_bytes,
                stride,
                image_stride,
                skip_images,
                is_3d,
                unpack,
                bytes.len(),
            )?;
        }
    }
    let texels = (width as usize)
        .saturating_mul(height as usize)
        .saturating_mul(depth as usize);
    if internal == TexFormat::Rgba32F && bytes.is_none() {
        return Ok(TexelData::U8(Rc::new(vec![0; texels.saturating_mul(4)])));
    }
    let mut out = if internal == TexFormat::R32F {
        TexelData::R32F(vec![0.0; texels])
    } else if internal == TexFormat::Rg32F {
        TexelData::Rg32F(vec![0.0; texels * 2])
    } else if internal.stores_f16() {
        TexelData::F16(Rc::new(vec![0; texels * 4]))
    } else if internal.is_u8_integer() {
        zeroed_for_format(width, height, depth, internal)
    } else {
        zeroed_texels_depth(width, height, depth, float_out)
    };
    let Some(bytes) = bytes else {
        let rgba = if packed_depth {
            src.expand([0.0, 0.0, 0.0, 1.0])
        } else if packed {
            read_packed_rgba(ty, &[], 0, integer)
        } else {
            src.expand([0.0; 4])
        };
        if rgba == [0.0, 0.0, 0.0, 0.0] {
            return Ok(out);
        }
        if internal.is_u8_integer() {
            if let TexelData::U8(d) = &mut out {
                let d = Rc::make_mut(d);
                let signed = internal.is_signed_integer();
                let px = [
                    super::convert::lane_to_u8_int(rgba[0], signed),
                    super::convert::lane_to_u8_int(rgba[1], signed),
                    super::convert::lane_to_u8_int(rgba[2], signed),
                    super::convert::lane_to_u8_int(rgba[3], signed),
                ];
                if px != [0, 0, 0, 0] {
                    for s in d.chunks_exact_mut(4) {
                        s.copy_from_slice(&px);
                    }
                }
            }
            return Ok(out);
        }
        match &mut out {
            TexelData::U8(d) => {
                let d = Rc::make_mut(d);
                let px = [
                    to_u8(rgba[0]),
                    to_u8(rgba[1]),
                    to_u8(rgba[2]),
                    to_u8(rgba[3]),
                ];
                if px != [0, 0, 0, 0] {
                    for s in d.chunks_exact_mut(4) {
                        s.copy_from_slice(&px);
                    }
                }
                return Ok(out);
            }
            TexelData::F16(d) => {
                let px = [
                    f32_to_f16(rgba[0]),
                    f32_to_f16(rgba[1]),
                    f32_to_f16(rgba[2]),
                    f32_to_f16(rgba[3]),
                ];
                if px != [0, 0, 0, 0] {
                    for s in Rc::make_mut(d).chunks_exact_mut(4) {
                        s.copy_from_slice(&px);
                    }
                }
                return Ok(out);
            }
            TexelData::F32(d) => {
                for s in std::rc::Rc::make_mut(d).chunks_exact_mut(4) {
                    s.copy_from_slice(&rgba);
                }
                return Ok(out);
            }
            TexelData::R32F(d) => {
                if rgba[0] != 0.0 {
                    d.fill(rgba[0]);
                }
                return Ok(out);
            }
            TexelData::Depth(d) => {
                if rgba[0] != 0.0 {
                    std::rc::Rc::make_mut(d).fill(rgba[0]);
                }
                return Ok(out);
            }
            TexelData::Rg32F(d) => {
                if rgba[0] != 0.0 || rgba[1] != 0.0 {
                    for s in d.chunks_exact_mut(2) {
                        s[0] = rgba[0];
                        s[1] = rgba[1];
                    }
                }
                return Ok(out);
            }
            TexelData::R8(d) => {
                let v = to_u8(rgba[0]);
                if v != 0 {
                    d.fill(v);
                }
                return Ok(out);
            }
            TexelData::Rg8(d) => {
                let px = [to_u8(rgba[0]), to_u8(rgba[1])];
                if px != [0, 0] {
                    for s in d.chunks_exact_mut(2) {
                        s.copy_from_slice(&px);
                    }
                }
                return Ok(out);
            }
            _ => {
                for index in 0..texels {
                    write_texel_fmt(&mut out, internal, index, rgba);
                }
                return Ok(out);
            }
        }
    };
    if !integer
        && !depth_src
        && decode_fast_rows(
            &mut out,
            internal,
            src,
            ty,
            bytes,
            width as usize,
            height as usize,
            depth as usize,
            skip_images as usize,
            stride,
            image_stride,
            texel_bytes,
            unpack,
        )
    {
        return Ok(out);
    }
    for image in 0..depth as usize {
        let src_image = skip_images as usize + image;
        for row in 0..height as usize {
            let src_row = if unpack.flip_y {
                height as usize - 1 - row
            } else {
                row
            };
            let row_start = src_image.saturating_mul(image_stride).saturating_add(
                unpack
                    .skip_rows
                    .saturating_add(src_row)
                    .saturating_mul(stride),
            );
            for col in 0..width as usize {
                let offset = row_start.saturating_add(
                    unpack
                        .skip_pixels
                        .saturating_add(col)
                        .saturating_mul(texel_bytes),
                );
                let rgba = if packed_depth {
                    let v = read_u32(bytes, offset);
                    let d = (v >> 8) as f32 * (1.0 / 16_777_215.0);
                    src.expand([d, 0.0, 0.0, 1.0])
                } else if packed {
                    read_packed_rgba(ty, bytes, offset, integer)
                } else {
                    let mut c = [0.0f32; 4];
                    for (i, slot) in c.iter_mut().take(comps).enumerate() {
                        let at = offset.saturating_add(i * comp_bytes);
                        *slot = if integer {
                            read_component_raw(Some(bytes), at, comp_bytes, ty)
                        } else {
                            read_component(Some(bytes), at, comp_bytes, ty)
                        };
                    }
                    src.expand(c)
                };
                let mut rgba = rgba;
                if unpack.premultiply_alpha && !integer && !depth_src {
                    rgba[0] *= rgba[3];
                    rgba[1] *= rgba[3];
                    rgba[2] *= rgba[3];
                }
                let index = (image * height as usize + row) * width as usize + col;
                write_texel_fmt(&mut out, internal, index, rgba);
            }
        }
    }
    Ok(out)
}

/// Reads one texel, expanding a compact payload through `format` so the result matches the
/// RGBA texels the equivalent `U8`/`F32` storage would have held.
/// Default zeroed texel for deferred (unallocated) 2D levels: formats without an alpha
/// channel expand to opaque alpha `1.0`, matching an eagerly zero-filled texture.
#[inline]
fn deferred_zero_texel(format: TexFormat) -> [f32; 4] {
    match format {
        TexFormat::Rgba8
        | TexFormat::Srgb8Alpha8
        | TexFormat::Rgba16F
        | TexFormat::Rgba32F
        | TexFormat::Rgba8Ui
        | TexFormat::Rgba8I
        | TexFormat::Alpha8
        | TexFormat::LuminanceAlpha8 => [0.0; 4],
        _ => [0.0, 0.0, 0.0, 1.0],
    }
}

pub(super) fn read_texel_fmt(data: &TexelData, format: TexFormat, index: usize) -> [f32; 4] {
    match data {
        TexelData::U8(d) => {
            let base = index * 4;
            match d.get(base..base + 4) {
                Some(s) if format.is_u8_integer() => {
                    let signed = format.is_signed_integer();
                    [
                        u8_int_to_lane(s[0], signed),
                        u8_int_to_lane(s[1], signed),
                        u8_int_to_lane(s[2], signed),
                        u8_int_to_lane(s[3], signed),
                    ]
                }
                Some(s) => [from_u8(s[0]), from_u8(s[1]), from_u8(s[2]), from_u8(s[3])],
                None => deferred_zero_texel(format),
            }
        }
        TexelData::F32(d) => {
            let base = index * 4;
            match d.get(base..base + 4) {
                Some(s) => [s[0], s[1], s[2], s[3]],
                None => deferred_zero_texel(format),
            }
        }
        TexelData::F16(d) => {
            let base = index * 4;
            match d.get(base..base + 4) {
                Some(s) => [
                    f16_to_f32(s[0]),
                    f16_to_f32(s[1]),
                    f16_to_f32(s[2]),
                    f16_to_f32(s[3]),
                ],
                None => deferred_zero_texel(format),
            }
        }
        TexelData::Depth(d) => match d.get(index) {
            Some(&v) => [v, v, v, 1.0],
            None => [0.0, 0.0, 0.0, 1.0],
        },
        TexelData::R32F(d) => match d.get(index) {
            Some(&v) => [v, 0.0, 0.0, 1.0],
            None => [0.0, 0.0, 0.0, 1.0],
        },
        TexelData::Rg32F(d) => {
            let base = index * 2;
            match d.get(base..base + 2) {
                Some(s) => [s[0], s[1], 0.0, 1.0],
                None => [0.0, 0.0, 0.0, 1.0],
            }
        }
        TexelData::R8(d) => match d.get(index) {
            Some(&v) => {
                let v = from_u8(v);
                match format {
                    TexFormat::Alpha8 => [0.0, 0.0, 0.0, v],
                    TexFormat::Luminance8 => [v, v, v, 1.0],
                    _ => [v, 0.0, 0.0, 1.0],
                }
            }
            None => deferred_zero_texel(format),
        },
        TexelData::Rg8(d) => {
            let base = index * 2;
            match d.get(base..base + 2) {
                Some(s) => {
                    let (r, g) = (from_u8(s[0]), from_u8(s[1]));
                    if format == TexFormat::LuminanceAlpha8 {
                        [r, r, r, g]
                    } else {
                        [r, g, 0.0, 1.0]
                    }
                }
                None => deferred_zero_texel(format),
            }
        }
        TexelData::Rgb8(d) => {
            let base = index * 3;
            match d.get(base..base + 3) {
                Some(s) => [from_u8(s[0]), from_u8(s[1]), from_u8(s[2]), 1.0],
                None => [0.0, 0.0, 0.0, 1.0],
            }
        }
        TexelData::Rgb565(d) => match d.get(index) {
            Some(&v) => [
                from_u8(expand565_r(v)),
                from_u8(expand565_g(v)),
                from_u8(expand565_b(v)),
                1.0,
            ],
            None => [0.0, 0.0, 0.0, 1.0],
        },
        TexelData::Compressed(b) => b.decode_texel(index),
    }
}

/// Reads one texel of `level`, applying the channel expansion its format needs.
pub(super) fn read_level_texel(level: &MipLevel, index: usize) -> [f32; 4] {
    read_texel_fmt(&level.data, level.format, index)
}

/// Reads one texel of `level` as linear RGBA when its format is sRGB.
pub(super) fn read_level_srgb_texel(level: &MipLevel, index: usize) -> [f32; 4] {
    let c = read_level_texel(level, index);
    if level.format.is_srgb() {
        srgb_rgba(c)
    } else {
        c
    }
}

/// Reads one texel of `level` as a register-returned `Lane4`, so callers avoid the
/// stack-returned `[f32; 4]` ABI and its XMM stack traffic.
#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
pub(super) fn read_level_texel_lane_inline(level: &MipLevel, index: usize) -> Lane4 {
    match &level.data {
        TexelData::U8(d) => {
            let base = index * 4;
            match d.get(base..base + 4) {
                Some(s) if level.format.is_u8_integer() => {
                    let signed = level.format.is_signed_integer();
                    Lane4::from_f32s(
                        u8_int_to_lane(s[0], signed),
                        u8_int_to_lane(s[1], signed),
                        u8_int_to_lane(s[2], signed),
                        u8_int_to_lane(s[3], signed),
                    )
                }
                Some(s) => {
                    Lane4::from_f32s(from_u8(s[0]), from_u8(s[1]), from_u8(s[2]), from_u8(s[3]))
                }
                None => Lane4::zero(),
            }
        }
        TexelData::F32(d) => {
            let base = index * 4;
            match d.get(base..base + 4) {
                Some(s) => Lane4::from_f32s(s[0], s[1], s[2], s[3]),
                None => Lane4::zero(),
            }
        }
        TexelData::F16(d) => {
            let base = index * 4;
            match d.get(base..base + 4) {
                Some(s) => Lane4::from_f32s(
                    f16_to_f32(s[0]),
                    f16_to_f32(s[1]),
                    f16_to_f32(s[2]),
                    f16_to_f32(s[3]),
                ),
                None => Lane4::zero(),
            }
        }
        TexelData::Depth(d) => match d.get(index) {
            Some(&v) => Lane4::from_f32s(v, v, v, 1.0),
            None => Lane4::zero(),
        },
        TexelData::R32F(d) => match d.get(index) {
            Some(&v) => Lane4::from_f32s(v, 0.0, 0.0, 1.0),
            None => Lane4::zero(),
        },
        TexelData::Rg32F(d) => {
            let base = index * 2;
            match d.get(base..base + 2) {
                Some(s) => Lane4::from_f32s(s[0], s[1], 0.0, 1.0),
                None => Lane4::zero(),
            }
        }
        TexelData::R8(d) => match d.get(index) {
            Some(&v) => {
                let v = from_u8(v);
                match level.format {
                    TexFormat::Alpha8 => Lane4::from_f32s(0.0, 0.0, 0.0, v),
                    TexFormat::Luminance8 => Lane4::from_f32s(v, v, v, 1.0),
                    _ => Lane4::from_f32s(v, 0.0, 0.0, 1.0),
                }
            }
            None => Lane4::zero(),
        },
        TexelData::Rg8(d) => {
            let base = index * 2;
            match d.get(base..base + 2) {
                Some(s) => {
                    let (r, g) = (from_u8(s[0]), from_u8(s[1]));
                    if level.format == TexFormat::LuminanceAlpha8 {
                        Lane4::from_f32s(r, r, r, g)
                    } else {
                        Lane4::from_f32s(r, g, 0.0, 1.0)
                    }
                }
                None => Lane4::zero(),
            }
        }
        TexelData::Rgb8(d) => {
            let base = index * 3;
            match d.get(base..base + 3) {
                Some(s) => Lane4::from_f32s(from_u8(s[0]), from_u8(s[1]), from_u8(s[2]), 1.0),
                None => Lane4::zero(),
            }
        }
        TexelData::Rgb565(d) => match d.get(index) {
            Some(&v) => Lane4::from_f32s(
                from_u8(expand565_r(v)),
                from_u8(expand565_g(v)),
                from_u8(expand565_b(v)),
                1.0,
            ),
            None => Lane4::zero(),
        },
        TexelData::Compressed(b) => {
            let c = b.decode_texel(index);
            Lane4::from_f32s(c[0], c[1], c[2], c[3])
        }
    }
}

/// Host replay of [`read_level_texel_lane_inline`].
#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
pub(super) fn read_level_texel_lane_inline(level: &MipLevel, index: usize) -> Lane4 {
    let c = read_level_texel(level, index);
    Lane4::from_f32s(c[0], c[1], c[2], c[3])
}

/// Outlined register-returned texel fetch, so callers keep its format match out of their
/// frame and receive the four channels in one XMM register instead of a stack buffer.
#[inline(never)]
pub(super) fn read_level_texel_lane(level: &MipLevel, index: usize) -> Lane4 {
    read_level_texel_lane_inline(level, index)
}

/// The four 32-bit channel words of a `Lane4`, without a stack array.
#[inline(always)]
pub(super) fn lane_bits(l: Lane4) -> (u32, u32, u32, u32) {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        (
            i32x4_extract_lane::<0>(l.0) as u32,
            i32x4_extract_lane::<1>(l.0) as u32,
            i32x4_extract_lane::<2>(l.0) as u32,
            i32x4_extract_lane::<3>(l.0) as u32,
        )
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        (l.0[0], l.0[1], l.0[2], l.0[3])
    }
}

/// Outlined register-word texel fetch, so callers keep only GPRs live across fetches.
#[inline(never)]
pub(super) fn read_level_bits(level: &MipLevel, index: usize) -> (u32, u32, u32, u32) {
    lane_bits(read_level_texel_lane(level, index))
}

/// Outlined first-channel texel bits for depth sampling.
#[inline(never)]
pub(super) fn read_depth_bits(level: &MipLevel, index: usize) -> u32 {
    lane0_f32(read_level_texel_lane(level, index)).to_bits()
}

/// Reads one texel of an sRGB level as linear RGBA, zero when out of bounds.
#[inline(always)]
pub(super) fn read_level_srgb_lane(level: &MipLevel, index: usize) -> Lane4 {
    if level.is_srgb() {
        if let TexelData::U8(bytes) = &level.data {
            if let Some(px) = bytes.as_chunks::<4>().0.get(index) {
                return srgb_u8_to_lane4(*px);
            }
            return Lane4::zero();
        }
        return srgb_lane(read_level_texel_lane_inline(level, index));
    }
    read_level_texel_lane_inline(level, index)
}

/// Outlined sRGB-decoding texel fetch returning bit-encoded channels.
#[inline(never)]
pub(super) fn read_level_srgb_bits(level: &MipLevel, index: usize) -> (u32, u32, u32, u32) {
    lane_bits(read_level_srgb_lane(level, index))
}

/// Outlined `wrap_coord` that carries the fraction as bits, keeping callers off XMM state.
#[inline(never)]
pub(super) fn wrap_coord_bits(t_bits: u32, size: u32, mode: WrapMode) -> (usize, usize, u32) {
    let (a, b, frac) = wrap_coord(f32::from_bits(t_bits), size, mode);
    (a, b, frac.to_bits())
}

/// Outlined nearest wrap for a bit-encoded coordinate.
#[inline(never)]
pub(super) fn wrap_nearest_bits(t_bits: u32, size: u32, mode: WrapMode) -> usize {
    let t = f32::from_bits(t_bits);
    wrap_index((t * size as f32).floor() as i64, size, mode)
}

/// Outlined reference-depth clamp returning f32 bits.
#[inline(never)]
pub(super) fn clamp_ref_bits(bits: u32) -> u32 {
    let z = f32::from_bits(bits);
    let z = if !z.is_finite() {
        0.0
    } else {
        z.clamp(0.0, 1.0)
    };
    z.to_bits()
}

/// Outlined bilinear blend of four bit-encoded texels; exact match to `lerp4`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_layer_bits(
    a0: u32,
    a1: u32,
    a2: u32,
    a3: u32,
    b0: u32,
    b1: u32,
    b2: u32,
    b3: u32,
    c0: u32,
    c1: u32,
    c2: u32,
    c3: u32,
    d0: u32,
    d1: u32,
    d2: u32,
    d3: u32,
    fx_bits: u32,
    fy_bits: u32,
) -> [f32; 4] {
    let fx = f32::from_bits(fx_bits);
    let fy = f32::from_bits(fy_bits);
    let lerp = |a: u32, b: u32, c: u32, d: u32| {
        let (a, b, c, d) = (
            f32::from_bits(a),
            f32::from_bits(b),
            f32::from_bits(c),
            f32::from_bits(d),
        );
        let top = a + (b - a) * fx;
        let bot = c + (d - c) * fx;
        top + (bot - top) * fy
    };
    [
        lerp(a0, b0, c0, d0),
        lerp(a1, b1, c1, d1),
        lerp(a2, b2, c2, d2),
        lerp(a3, b3, c3, d3),
    ]
}

/// Outlined bilinear blend of four bit-encoded texels, returning a register `Lane4`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn blend_layer_lane_bits(
    a0: u32,
    a1: u32,
    a2: u32,
    a3: u32,
    b0: u32,
    b1: u32,
    b2: u32,
    b3: u32,
    c0: u32,
    c1: u32,
    c2: u32,
    c3: u32,
    d0: u32,
    d1: u32,
    d2: u32,
    d3: u32,
    fx_bits: u32,
    fy_bits: u32,
) -> Lane4 {
    let out = blend_layer_bits(
        a0, a1, a2, a3, b0, b1, b2, b3, c0, c1, c2, c3, d0, d1, d2, d3, fx_bits, fy_bits,
    );
    Lane4::from_f32s(out[0], out[1], out[2], out[3])
}

/// Lane-wise `a + (b - a) * f`, matching scalar `lerp4` bit for bit.
#[inline(always)]
pub(super) fn lerp_lane4(a: Lane4, b: Lane4, f: f32) -> Lane4 {
    a.add(b.sub(a).mul(Lane4::splat_f32(f)))
}

/// `lerp_lane4` with `f` already broadcast per lane.
#[inline(always)]
pub(super) fn lerp_lane4_splat(a: Lane4, b: Lane4, f: Lane4) -> Lane4 {
    a.add(b.sub(a).mul(f))
}

/// Clamps a fetched float depth to `[0, 1]` before a shadow compare; NaN stays NaN.
#[inline(always)]
pub(super) fn clamp_depth_for_compare(depth: f32) -> f32 {
    if depth.is_nan() {
        depth
    } else {
        depth.clamp(0.0, 1.0)
    }
}

/// Outlined texel compare on bit-encoded inputs; `clamp` is false for floating-point
/// depth formats, whose operands are compared unclamped (ES 3.0 §3.8.15).
#[inline(never)]
pub(super) fn compare_depth_bits(func: u32, depth_bits: u32, ref_bits: u32, clamp: bool) -> u32 {
    let depth = f32::from_bits(depth_bits);
    let depth = if clamp {
        clamp_depth_for_compare(depth)
    } else {
        depth
    };
    (compare_pass(func, depth, f32::from_bits(ref_bits)) != 0.0) as u32
}

/// Outlined 2x2 shadow PCF blend on bit-encoded inputs.
#[inline(never)]
pub(super) fn pcf_bits(c00: u32, c10: u32, c01: u32, c11: u32, fx_bits: u32, fy_bits: u32) -> f32 {
    let (c00, c10, c01, c11) = (c00 as f32, c10 as f32, c01 as f32, c11 as f32);
    let (fx, fy) = (f32::from_bits(fx_bits), f32::from_bits(fy_bits));
    let top = c00 + (c10 - c00) * fx;
    let bot = c01 + (c11 - c01) * fx;
    top + (bot - top) * fy
}

/// First lane of a `Lane4` without routing through a stack array.
#[inline(always)]
pub(super) fn lane0_f32(l: Lane4) -> f32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        f32x4_extract_lane::<0>(l.0)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        l.to_f32s()[0]
    }
}

/// Applies the sRGB decode to all RGB channels of one texel.
#[inline(always)]
pub(super) fn srgb_lane(c: Lane4) -> Lane4 {
    let v = c.to_f32s();
    Lane4::from_f32s(
        srgb_channel(v[0]),
        srgb_channel(v[1]),
        srgb_channel(v[2]),
        v[3],
    )
}

pub(super) fn write_texel(data: &mut TexelData, index: usize, rgba: [f32; 4]) {
    let base = index * 4;
    match data {
        TexelData::U8(d) => {
            if let Some(s) = Rc::make_mut(d).get_mut(base..base + 4) {
                for (slot, v) in s.iter_mut().zip(rgba) {
                    *slot = to_u8(v);
                }
            }
        }
        TexelData::F32(d) => {
            if let Some(s) = Rc::make_mut(d).get_mut(base..base + 4) {
                for (slot, v) in s.iter_mut().zip(rgba) {
                    *slot = v;
                }
            }
        }
        TexelData::F16(d) => {
            if let Some(s) = Rc::make_mut(d).get_mut(base..base + 4) {
                for (slot, v) in s.iter_mut().zip(rgba) {
                    *slot = f32_to_f16(v);
                }
            }
        }
        TexelData::R32F(d) => {
            if let Some(slot) = d.get_mut(index) {
                *slot = rgba[0];
            }
        }
        TexelData::Rg32F(d) => {
            let dst = index * 2;
            if let Some(s) = d.get_mut(dst..dst + 2) {
                s[0] = rgba[0];
                s[1] = rgba[1];
            }
        }
        // Every write path calls `MipLevel::ensure_writable` first; a compact payload here
        // would mean a caller skipped that step, so the write is a no-op rather than a panic.
        TexelData::Depth(_)
        | TexelData::R8(_)
        | TexelData::Rg8(_)
        | TexelData::Rgb8(_)
        | TexelData::Rgb565(_)
        | TexelData::Compressed(_) => {}
    }
}

#[cfg(test)]
mod fast_decode_tests {
    use super::*;

    #[test]
    fn unorm_luts_and_premul_match_float_path_exactly() {
        for v in 0..32u16 {
            assert_eq!(U5_TO_U8[v as usize], to_u8(v as f32 / 31.0), "u5 {v}");
        }
        for v in 0..64u16 {
            assert_eq!(U6_TO_U8[v as usize], to_u8(v as f32 / 63.0), "u6 {v}");
        }
        for v in 0..16u16 {
            assert_eq!((v * 17) as u8, to_u8(v as f32 / 15.0), "u4 {v}");
        }
        for c in 0..=255u8 {
            for a in 0..=255u8 {
                let fast = ((u32::from(c) * u32::from(a) + 127) / 255) as u8;
                let exact = to_u8(from_u8(c) * from_u8(a));
                assert_eq!(fast, exact, "premul c={c} a={a}");
            }
        }
    }

    #[test]
    fn sub_image_fast_path_respects_flip_y_and_rejects_short_buffer() {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d_src(
            0,
            0,
            2,
            2,
            TexFormat::Rgba8,
            crate::gl_enums::RGBA,
            TexDataType::UnsignedByte,
            Some(&[10; 16]),
            UnpackParams::default(),
        )
        .expect("initial upload");

        // Negative control: short buffer returns GL_INVALID_OPERATION and leaves texels untouched.
        let err = tex
            .sub_image_2d_src(
                0,
                0,
                0,
                0,
                2,
                2,
                crate::gl_enums::RGBA,
                TexDataType::UnsignedByte,
                &[99; 12],
                UnpackParams::default(),
            )
            .unwrap_err();
        assert_eq!(err, GL_INVALID_OPERATION);
        let lvl = &tex.faces[0][0];
        assert_eq!(read_texel_fmt(&lvl.data, lvl.format, 0), [from_u8(10); 4]);

        // Positive control: flip_y swaps rows cleanly in place.
        let rows = [
            1, 2, 3, 255, 4, 5, 6, 255, // row 0
            7, 8, 9, 255, 10, 11, 12, 255, // row 1
        ];
        tex.sub_image_2d_src(
            0,
            0,
            0,
            0,
            2,
            2,
            crate::gl_enums::RGBA,
            TexDataType::UnsignedByte,
            &rows,
            UnpackParams {
                flip_y: true,
                ..UnpackParams::default()
            },
        )
        .expect("flip_y sub_image");
        let lvl = &tex.faces[0][0];
        assert_eq!(
            read_texel_fmt(&lvl.data, lvl.format, 0),
            [from_u8(7), from_u8(8), from_u8(9), 1.0]
        );
        assert_eq!(
            read_texel_fmt(&lvl.data, lvl.format, 2),
            [from_u8(1), from_u8(2), from_u8(3), 1.0]
        );
    }
}
