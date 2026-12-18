// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! RGBA8 image-source uploads for `texImage*` and `texSubImage*`.

use super::prelude::*;
use crate::texture::f32_to_f16;

/// Top-down RGBA8 pixels plus the `GL_UNPACK_*` geometry that selects from them.
struct Rgba8Source<'a> {
    pixels: &'a [u8],
    src_w: usize,
    src_h: usize,
    skip_pixels: usize,
    skip_rows: usize,
    image_height: usize,
    skip_images: usize,
    flip_y: bool,
    premultiply: bool,
}

impl Rgba8Source<'_> {
    /// Fetches one source pixel, zero-filling coordinates outside the source image.
    fn pixel(&self, col: usize, row: usize, slice: usize, height: usize, is_3d: bool) -> [u8; 4] {
        let Some(src_x) = self.skip_pixels.checked_add(col) else {
            return [0; 4];
        };
        let logical_y = if is_3d {
            let img_h = if self.image_height > 0 {
                self.image_height
            } else {
                height
            };
            let Some(slice_index) = self.skip_images.checked_add(slice) else {
                return [0; 4];
            };
            let Some(y) = slice_index
                .checked_mul(img_h)
                .and_then(|v| v.checked_add(self.skip_rows))
                .and_then(|v| v.checked_add(row))
            else {
                return [0; 4];
            };
            y
        } else {
            let Some(y) = self.skip_rows.checked_add(row) else {
                return [0; 4];
            };
            y
        };
        let src_y = if self.flip_y {
            let Some(y) = self
                .src_h
                .checked_sub(1)
                .and_then(|v| v.checked_sub(logical_y))
            else {
                return [0; 4];
            };
            y
        } else {
            logical_y
        };
        if src_x >= self.src_w || src_y >= self.src_h {
            return [0; 4];
        }
        let Some(index) = src_y
            .checked_mul(self.src_w)
            .and_then(|v| v.checked_add(src_x))
            .and_then(|v| v.checked_mul(4))
        else {
            return [0; 4];
        };
        match self.pixels.get(index..index + 4) {
            Some(px) => [px[0], px[1], px[2], px[3]],
            None => [0; 4],
        }
    }
}

/// True for the GLES 3.0 integer client formats.
fn is_integer_format(format: u32) -> bool {
    matches!(
        format,
        constants::RED_INTEGER
            | constants::RG_INTEGER
            | constants::RGB_INTEGER
            | constants::RGBA_INTEGER
    )
}

/// True for a client pixel format this module can encode from RGBA8.
fn is_supported_format(format: u32) -> bool {
    matches!(
        format,
        constants::RED
            | constants::RG
            | constants::RGB
            | constants::RGBA
            | constants::ALPHA
            | constants::LUMINANCE
            | constants::LUMINANCE_ALPHA
            | constants::RED_INTEGER
            | constants::RG_INTEGER
            | constants::RGB_INTEGER
            | constants::RGBA_INTEGER
            | constants::SRGB_EXT
            | constants::SRGB_ALPHA_EXT
    )
}

/// True when an 8-bit RGBA/RGB source uploads into compact U8-backed float storage.
fn is_compact_rgba32f_source(internal_fmt: u32, format: u32, ty: u32) -> bool {
    ty == constants::FLOAT
        && matches!(format, constants::RGBA | constants::RGB)
        && matches!(
            internal_fmt,
            constants::RGBA32F | constants::RGB32F | constants::RGBA | constants::RGB
        )
}

/// Components written for one client format, plus their count.
fn selected_channels(format: u32, px: [u8; 4]) -> ([u8; 4], usize) {
    let [r, g, b, a] = px;
    match format {
        constants::RED | constants::RED_INTEGER | constants::LUMINANCE => ([r, 0, 0, 0], 1),
        constants::RG | constants::RG_INTEGER => ([r, g, 0, 0], 2),
        constants::RGB | constants::RGB_INTEGER | constants::SRGB_EXT => ([r, g, b, 0], 3),
        constants::RGBA | constants::RGBA_INTEGER | constants::SRGB_ALPHA_EXT => ([r, g, b, a], 4),
        constants::ALPHA => ([a, 0, 0, 0], 1),
        constants::LUMINANCE_ALPHA => ([r, a, 0, 0], 2),
        _ => ([0; 4], 0),
    }
}

/// Client bytes one texel of `ty` occupies for a `format` channel count.
fn client_texel_bytes(format: u32, ty: TexDataType) -> usize {
    match ty {
        TexDataType::UnsignedShort565
        | TexDataType::UnsignedShort4444
        | TexDataType::UnsignedShort5551 => 2,
        TexDataType::UnsignedInt2101010Rev
        | TexDataType::UnsignedInt10F11F11FRev
        | TexDataType::UnsignedInt5999Rev => 4,
        TexDataType::Float32UnsignedInt248Rev => 8,
        TexDataType::UnsignedByte | TexDataType::Byte => selected_channels(format, [0; 4]).1,
        TexDataType::UnsignedShort | TexDataType::Short | TexDataType::HalfFloat => {
            selected_channels(format, [0; 4]).1 * 2
        }
        TexDataType::UnsignedInt
        | TexDataType::Int
        | TexDataType::Float
        | TexDataType::UnsignedInt248 => selected_channels(format, [0; 4]).1 * 4,
    }
}

/// True for types that pack a whole texel instead of one value per component.
fn is_packed_type(ty: TexDataType) -> bool {
    matches!(
        ty,
        TexDataType::UnsignedShort565
            | TexDataType::UnsignedShort4444
            | TexDataType::UnsignedShort5551
            | TexDataType::UnsignedInt2101010Rev
            | TexDataType::UnsignedInt10F11F11FRev
            | TexDataType::UnsignedInt5999Rev
            | TexDataType::Float32UnsignedInt248Rev
    )
}

/// Encodes one source pixel into tightly packed client bytes for `(format, ty)`.
fn encode_pixel(format: u32, ty: TexDataType, px: [u8; 4], integer: bool, out: &mut Vec<u8>) {
    if is_packed_type(ty) {
        encode_packed(ty, px, integer, out);
        return;
    }
    let (channels, count) = selected_channels(format, px);
    for &value in &channels[..count] {
        encode_component(ty, value, integer, out);
    }
}

/// Encodes one component of a non-packed client type.
fn encode_component(ty: TexDataType, value: u8, integer: bool, out: &mut Vec<u8>) {
    match ty {
        TexDataType::UnsignedByte => out.push(value),
        TexDataType::Byte => {
            let byte = if integer {
                value.min(i8::MAX as u8) as i8
            } else {
                ((value as u32 * 127 + 127) / 255) as i8
            };
            out.extend_from_slice(&byte.to_le_bytes());
        }
        TexDataType::UnsignedShort => {
            let short = if integer {
                value as u16
            } else {
                value as u16 * 257
            };
            out.extend_from_slice(&short.to_le_bytes());
        }
        TexDataType::Short => {
            let short = if integer {
                value.min(i16::MAX as u8) as i16
            } else {
                ((value as u32 * 32767 + 127) / 255) as i16
            };
            out.extend_from_slice(&short.to_le_bytes());
        }
        TexDataType::UnsignedInt => {
            let int = if integer {
                value as u32
            } else {
                value as u32 * 16_843_009
            };
            out.extend_from_slice(&int.to_le_bytes());
        }
        TexDataType::Int => {
            let int = if integer {
                value as i32
            } else {
                ((value as u64 * 2_147_483_647 + 127) / 255) as i32
            };
            out.extend_from_slice(&int.to_le_bytes());
        }
        TexDataType::HalfFloat => {
            let float = if integer {
                value as f32
            } else {
                value as f32 / 255.0
            };
            out.extend_from_slice(&f32_to_f16(float).to_le_bytes());
        }
        TexDataType::Float | TexDataType::UnsignedInt248 => {
            let float = if integer {
                value as f32
            } else {
                value as f32 / 255.0
            };
            out.extend_from_slice(&float.to_le_bytes());
        }
        TexDataType::UnsignedShort565
        | TexDataType::UnsignedShort4444
        | TexDataType::UnsignedShort5551
        | TexDataType::UnsignedInt2101010Rev
        | TexDataType::UnsignedInt10F11F11FRev
        | TexDataType::UnsignedInt5999Rev
        | TexDataType::Float32UnsignedInt248Rev => {
            debug_assert!(false, "packed type encoded as separate components");
        }
    }
}

/// Rounds a normalized byte into a `bits`-wide unsigned fixed-point field.
fn pack_bits(value: u8, bits: u32, integer: bool) -> u32 {
    let max = (1u32 << bits) - 1;
    if integer {
        (value as u32).min(max)
    } else {
        (value as u32 * max + 127) / 255
    }
}

/// Encodes one source pixel into a packed client texel.
fn encode_packed(ty: TexDataType, px: [u8; 4], integer: bool, out: &mut Vec<u8>) {
    let [r, g, b, a] = px;
    match ty {
        TexDataType::UnsignedShort565 => {
            let word = ((pack_bits(r, 5, integer) << 11)
                | (pack_bits(g, 6, integer) << 5)
                | pack_bits(b, 5, integer)) as u16;
            out.extend_from_slice(&word.to_le_bytes());
        }
        TexDataType::UnsignedShort4444 => {
            let word = ((pack_bits(r, 4, integer) << 12)
                | (pack_bits(g, 4, integer) << 8)
                | (pack_bits(b, 4, integer) << 4)
                | pack_bits(a, 4, integer)) as u16;
            out.extend_from_slice(&word.to_le_bytes());
        }
        TexDataType::UnsignedShort5551 => {
            let word = ((pack_bits(r, 5, integer) << 11)
                | (pack_bits(g, 5, integer) << 6)
                | (pack_bits(b, 5, integer) << 1)
                | pack_bits(a, 1, integer)) as u16;
            out.extend_from_slice(&word.to_le_bytes());
        }
        TexDataType::UnsignedInt2101010Rev => {
            let word = pack_bits(r, 10, integer)
                | (pack_bits(g, 10, integer) << 10)
                | (pack_bits(b, 10, integer) << 20)
                | (pack_bits(a, 2, integer) << 30);
            out.extend_from_slice(&word.to_le_bytes());
        }
        TexDataType::UnsignedInt10F11F11FRev => {
            let convert = |c: u8| if integer { c as f32 } else { c as f32 / 255.0 };
            let word = encode_float11(convert(r))
                | (encode_float11(convert(g)) << 11)
                | (encode_float10(convert(b)) << 22);
            out.extend_from_slice(&word.to_le_bytes());
        }
        TexDataType::UnsignedInt5999Rev => {
            let convert = |c: u8| if integer { c as f32 } else { c as f32 / 255.0 };
            let word = encode_rgb9e5(convert(r), convert(g), convert(b));
            out.extend_from_slice(&word.to_le_bytes());
        }
        TexDataType::Float32UnsignedInt248Rev => {
            let depth = if integer { r as f32 } else { r as f32 / 255.0 };
            out.extend_from_slice(&depth.to_le_bytes());
            out.extend_from_slice(&0u32.to_le_bytes());
        }
        _ => {
            debug_assert!(false, "non-packed type encoded as a packed texel");
        }
    }
}

/// Encodes an unsigned 11-bit float: 5 exponent bits (bias 15) and 6 mantissa bits.
fn encode_float11(value: f32) -> u32 {
    encode_unsigned_float(value, 6)
}

/// Encodes an unsigned 10-bit float: 5 exponent bits (bias 15) and 5 mantissa bits.
fn encode_float10(value: f32) -> u32 {
    encode_unsigned_float(value, 5)
}

/// Converts a nonnegative float into the shared 5-bit-exponent packed float layout.
fn encode_unsigned_float(value: f32, mant_bits: u32) -> u32 {
    if value.is_nan() || value <= 0.0 {
        return 0;
    }
    let max_finite_exp = 30u32;
    let bits = value.to_bits();
    let exp_field = ((bits >> 23) & 0xff) as i32;
    let mantissa = bits & 0x7f_ffff;
    let stored_exp = exp_field - 127 + 15;
    if stored_exp > max_finite_exp as i32 {
        return (max_finite_exp << mant_bits) | ((1 << mant_bits) - 1);
    }
    if stored_exp <= 0 {
        let scale = f32::from_bits((127 + 14 + mant_bits) << 23);
        let scaled = (value * scale + 0.5).floor() as u32;
        if scaled >= (1 << mant_bits) {
            return 1 << mant_bits;
        }
        return scaled;
    }
    let shift = 23 - mant_bits;
    let rounded = (mantissa + (1 << (shift - 1))) >> shift;
    let mut mant = rounded;
    let mut exp = stored_exp as u32;
    if mant >= (1 << mant_bits) {
        mant = 0;
        exp += 1;
        if exp > max_finite_exp {
            return (max_finite_exp << mant_bits) | ((1 << mant_bits) - 1);
        }
    }
    (exp << mant_bits) | mant
}

/// Encodes RGB into the shared-exponent 5/9/9/9 format with bias 15.
fn encode_rgb9e5(r: f32, g: f32, b: f32) -> u32 {
    let max = r.max(g).max(b);
    if max.is_nan() || max <= 0.0 {
        return 0;
    }
    let exp_field = ((max.to_bits() >> 23) & 0xff) as i32;
    if exp_field == 0 {
        return 0;
    }
    let mut exp = exp_field - 127 + 16;
    if exp <= 0 {
        return 0;
    }
    if exp > 31 {
        exp = 31;
    }
    let scale = |exp: i32| f32::from_bits(((151 - exp) as u32) << 23);
    let quantize = |c: f32, exp: i32| (c * scale(exp) + 0.5).floor() as u32;
    let mut r9 = quantize(r, exp);
    let mut g9 = quantize(g, exp);
    let mut b9 = quantize(b, exp);
    if r9.max(g9).max(b9) > 511 && exp < 31 {
        exp += 1;
        r9 = quantize(r, exp);
        g9 = quantize(g, exp);
        b9 = quantize(b, exp);
    }
    let r9 = r9.min(511);
    let g9 = g9.min(511);
    let b9 = b9.min(511);
    r9 | (g9 << 9) | (b9 << 18) | ((exp as u32) << 27)
}

/// Multiplies RGB channels by alpha with the WebGL 8-bit rounding rule.
fn premultiply_pixel(px: [u8; 4]) -> [u8; 4] {
    let [r, g, b, a] = px;
    let scale = |c: u8| ((c as u16 * a as u16 + 127) / 255) as u8;
    [scale(r), scale(g), scale(b), a]
}

/// Encodes a tightly packed client buffer from a top-down RGBA8 source region, or returns
/// `None` when the transient client buffer would exceed the context's memory or size cap.
#[allow(clippy::too_many_arguments)]
fn encode_region_bounded(
    format: u32,
    ty: TexDataType,
    width: usize,
    height: usize,
    depth: usize,
    source: &Rgba8Source<'_>,
    is_3d: bool,
    max_bytes: usize,
) -> Option<Vec<u8>> {
    if width > MAX_TEXTURE_DIM as usize
        || height > MAX_TEXTURE_DIM as usize
        || depth > MAX_TEXTURE_DIM as usize
    {
        return None;
    }
    let integer = is_integer_format(format);
    let texel_bytes = client_texel_bytes(format, ty);
    let total_bytes = width
        .checked_mul(height)?
        .checked_mul(depth)?
        .checked_mul(texel_bytes)?;
    if total_bytes > max_bytes {
        return None;
    }
    let mut out = Vec::with_capacity(total_bytes);
    for slice in 0..depth {
        for row in 0..height {
            for col in 0..width {
                let mut px = source.pixel(col, row, slice, height, is_3d);
                if source.premultiply {
                    px = premultiply_pixel(px);
                }
                encode_pixel(format, ty, px, integer, &mut out);
            }
        }
    }
    Some(out)
}

/// Byte length when a 2D upload is an exact, tightly packed RGBA8 copy.
#[allow(clippy::too_many_arguments)]
fn plain_2d_copy_len(
    width: i32,
    height: i32,
    format: u32,
    ty: u32,
    src_w: u32,
    src_h: u32,
    rgba8_len: usize,
    is_image_bitmap: bool,
    unpack: &UnpackParams,
) -> Option<usize> {
    if is_image_bitmap
        || format != constants::RGBA
        || ty != constants::UNSIGNED_BYTE
        || width as u32 != src_w
        || height as u32 != src_h
        || unpack.skip_pixels != 0
        || unpack.skip_rows != 0
    {
        return None;
    }
    let needed = (src_w as usize)
        .checked_mul(src_h as usize)?
        .checked_mul(4)?;
    (rgba8_len >= needed).then_some(needed)
}

/// Minimal unpack state for the encoded tightly packed buffer.
fn tight_unpack() -> UnpackParams {
    UnpackParams {
        alignment: 1,
        ..UnpackParams::default()
    }
}

impl GlContext {
    /// GL format recorded on the bound 2D/cube destination level, if any.
    fn destination_level_gl_format_2d(&self, target_gl: u32, level: i32) -> Option<(u32, u32)> {
        if level < 0 {
            return None;
        }
        let (face, _) = self.resolve_face(target_gl)?;
        let id = self.bound_texture_for(target_gl);
        self.textures
            .get(&id)?
            .level_gl_format(face, level as usize)
    }

    /// GL format recorded on the bound 3D/array destination level, if any.
    fn destination_level_gl_format_3d(&self, target_gl: u32, level: i32) -> Option<(u32, u32)> {
        if level < 0 {
            return None;
        }
        let id = self.bound_texture_for(target_gl);
        self.textures.get(&id)?.level_gl_format(0, level as usize)
    }

    /// Uploads a top-down RGBA8 image source into a 2D texture level.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image_2d_from_rgba8(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        src_w: u32,
        src_h: u32,
        rgba8: &[u8],
        is_image_bitmap: bool,
    ) {
        if self.lost() {
            return;
        }
        if level < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(data_type) = TexDataType::from_gl(ty) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if !is_supported_format(format) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if let Err(code) = format_validation::validate_dom_tex_image_format(
            self.api,
            &self.enabled_extensions,
            internal_fmt,
            format,
            ty,
        ) {
            self.set_error(code);
            return;
        }
        let compact_u8_float = is_compact_rgba32f_source(internal_fmt, format, ty);
        if let Some(needed) = plain_2d_copy_len(
            width,
            height,
            format,
            ty,
            src_w,
            src_h,
            rgba8.len(),
            is_image_bitmap,
            &self.unpack,
        ) {
            let prev = self.unpack;
            self.unpack.alignment = 1;
            self.unpack.row_length = 0;
            self.tex_image_2d(
                target_gl,
                level,
                internal_fmt,
                width,
                height,
                format,
                ty,
                Some(&rgba8[..needed]),
            );
            self.unpack = prev;
            return;
        }
        let unpack = self.unpack;
        let source = Rgba8Source {
            pixels: rgba8,
            src_w: src_w as usize,
            src_h: src_h as usize,
            skip_pixels: unpack.skip_pixels,
            skip_rows: unpack.skip_rows,
            image_height: unpack.image_height as usize,
            skip_images: unpack.skip_images as usize,
            flip_y: !is_image_bitmap && unpack.flip_y,
            premultiply: !is_image_bitmap && unpack.premultiply_alpha,
        };
        let encoded_ty = if compact_u8_float {
            TexDataType::UnsignedByte
        } else {
            data_type
        };
        let Some(bytes) = encode_region_bounded(
            format,
            encoded_ty,
            width as usize,
            height as usize,
            1,
            &source,
            false,
            self.max_memory_bytes,
        ) else {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        };
        let prev = self.unpack;
        self.unpack = tight_unpack();
        if compact_u8_float {
            self.tex_image_2d_compact_u8_float(
                target_gl,
                level,
                internal_fmt,
                width,
                height,
                format,
                ty,
                &bytes,
            );
        } else {
            self.tex_image_2d(
                target_gl,
                level,
                internal_fmt,
                width,
                height,
                format,
                ty,
                Some(&bytes),
            );
        }
        self.unpack = prev;
    }

    /// Replaces a 2D texture sub-rectangle from a top-down RGBA8 image source.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_2d_from_rgba8(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        format: u32,
        ty: u32,
        src_w: u32,
        src_h: u32,
        rgba8: &[u8],
        is_image_bitmap: bool,
    ) {
        if self.lost() {
            return;
        }
        if level < 0 || x < 0 || y < 0 || width < 0 || height < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(data_type) = TexDataType::from_gl(ty) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if !is_supported_format(format) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let level_gl_format = self.destination_level_gl_format_2d(target_gl, level);
        if let Some((lvl_ifmt, lvl_ty)) = level_gl_format {
            if let Err(code) = format_validation::validate_level_upload_format(
                self.api,
                &self.enabled_extensions,
                lvl_ifmt,
                lvl_ty,
                format,
                ty,
                true,
            ) {
                self.set_error(code);
                return;
            }
        }
        let compact_u8_float = level_gl_format
            .is_some_and(|(lvl_ifmt, _)| is_compact_rgba32f_source(lvl_ifmt, format, ty));
        if let Some(needed) = plain_2d_copy_len(
            width,
            height,
            format,
            ty,
            src_w,
            src_h,
            rgba8.len(),
            is_image_bitmap,
            &self.unpack,
        ) {
            let prev = self.unpack;
            self.unpack.alignment = 1;
            self.unpack.row_length = 0;
            self.tex_sub_image_2d(
                target_gl,
                level,
                x,
                y,
                width,
                height,
                format,
                ty,
                &rgba8[..needed],
            );
            self.unpack = prev;
            return;
        }
        let unpack = self.unpack;
        let source = Rgba8Source {
            pixels: rgba8,
            src_w: src_w as usize,
            src_h: src_h as usize,
            skip_pixels: unpack.skip_pixels,
            skip_rows: unpack.skip_rows,
            image_height: unpack.image_height as usize,
            skip_images: unpack.skip_images as usize,
            flip_y: !is_image_bitmap && unpack.flip_y,
            premultiply: !is_image_bitmap && unpack.premultiply_alpha,
        };
        let encoded_ty = if compact_u8_float {
            TexDataType::UnsignedByte
        } else {
            data_type
        };
        let Some(bytes) = encode_region_bounded(
            format,
            encoded_ty,
            width as usize,
            height as usize,
            1,
            &source,
            false,
            self.max_memory_bytes,
        ) else {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        };
        let prev = self.unpack;
        self.unpack = tight_unpack();
        if compact_u8_float {
            self.tex_sub_image_2d_compact_u8_float(
                target_gl, level, x, y, width, height, format, ty, &bytes,
            );
        } else {
            self.tex_sub_image_2d(target_gl, level, x, y, width, height, format, ty, &bytes);
        }
        self.unpack = prev;
    }

    /// Uploads a top-down RGBA8 image source into a 3D texture or 2D array level.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_image_3d_from_rgba8(
        &mut self,
        target_gl: u32,
        level: i32,
        internal_fmt: u32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        ty: u32,
        src_w: u32,
        src_h: u32,
        rgba8: &[u8],
        is_image_bitmap: bool,
    ) {
        if self.lost() {
            return;
        }
        if level < 0 || width < 0 || height < 0 || depth < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(data_type) = TexDataType::from_gl(ty) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if !is_supported_format(format) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        if let Err(code) = format_validation::validate_dom_tex_image_format(
            self.api,
            &self.enabled_extensions,
            internal_fmt,
            format,
            ty,
        ) {
            self.set_error(code);
            return;
        }
        let compact_u8_float = is_compact_rgba32f_source(internal_fmt, format, ty);
        if depth == 0 {
            return;
        }
        let unpack = self.unpack;
        let source = Rgba8Source {
            pixels: rgba8,
            src_w: src_w as usize,
            src_h: src_h as usize,
            skip_pixels: unpack.skip_pixels,
            skip_rows: unpack.skip_rows,
            image_height: unpack.image_height as usize,
            skip_images: unpack.skip_images as usize,
            flip_y: !is_image_bitmap && unpack.flip_y,
            premultiply: !is_image_bitmap && unpack.premultiply_alpha,
        };
        let encoded_ty = if compact_u8_float {
            TexDataType::UnsignedByte
        } else {
            data_type
        };
        let Some(bytes) = encode_region_bounded(
            format,
            encoded_ty,
            width as usize,
            height as usize,
            depth as usize,
            &source,
            true,
            self.max_memory_bytes,
        ) else {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        };
        let prev = self.unpack;
        self.unpack = tight_unpack();
        if compact_u8_float {
            self.tex_image_3d_compact_u8_float(
                target_gl,
                level,
                internal_fmt,
                width,
                height,
                depth,
                format,
                ty,
                &bytes,
            );
        } else {
            self.tex_image_3d(
                target_gl,
                level,
                internal_fmt,
                width,
                height,
                depth,
                format,
                ty,
                Some(&bytes),
            );
        }
        self.unpack = prev;
    }

    /// Replaces a 3D texture or 2D array sub-box from a top-down RGBA8 image source.
    #[allow(clippy::too_many_arguments)]
    pub fn tex_sub_image_3d_from_rgba8(
        &mut self,
        target_gl: u32,
        level: i32,
        x: i32,
        y: i32,
        z: i32,
        width: i32,
        height: i32,
        depth: i32,
        format: u32,
        ty: u32,
        src_w: u32,
        src_h: u32,
        rgba8: &[u8],
        is_image_bitmap: bool,
    ) {
        if self.lost() {
            return;
        }
        if level < 0 || x < 0 || y < 0 || z < 0 || width < 0 || height < 0 || depth < 0 {
            self.set_error(constants::INVALID_VALUE);
            return;
        }
        let Some(data_type) = TexDataType::from_gl(ty) else {
            self.set_error(constants::INVALID_ENUM);
            return;
        };
        if !is_supported_format(format) {
            self.set_error(constants::INVALID_ENUM);
            return;
        }
        let level_gl_format = self.destination_level_gl_format_3d(target_gl, level);
        if let Some((lvl_ifmt, lvl_ty)) = level_gl_format {
            if let Err(code) = format_validation::validate_level_upload_format(
                self.api,
                &self.enabled_extensions,
                lvl_ifmt,
                lvl_ty,
                format,
                ty,
                true,
            ) {
                self.set_error(code);
                return;
            }
        }
        let compact_u8_float = level_gl_format
            .is_some_and(|(lvl_ifmt, _)| is_compact_rgba32f_source(lvl_ifmt, format, ty));
        if depth == 0 {
            return;
        }
        let unpack = self.unpack;
        let source = Rgba8Source {
            pixels: rgba8,
            src_w: src_w as usize,
            src_h: src_h as usize,
            skip_pixels: unpack.skip_pixels,
            skip_rows: unpack.skip_rows,
            image_height: unpack.image_height as usize,
            skip_images: unpack.skip_images as usize,
            flip_y: !is_image_bitmap && unpack.flip_y,
            premultiply: !is_image_bitmap && unpack.premultiply_alpha,
        };
        let encoded_ty = if compact_u8_float {
            TexDataType::UnsignedByte
        } else {
            data_type
        };
        let Some(bytes) = encode_region_bounded(
            format,
            encoded_ty,
            width as usize,
            height as usize,
            depth as usize,
            &source,
            true,
            self.max_memory_bytes,
        ) else {
            self.set_error(constants::OUT_OF_MEMORY);
            return;
        };
        let prev = self.unpack;
        self.unpack = tight_unpack();
        if compact_u8_float {
            self.tex_sub_image_3d_compact_u8_float(
                target_gl, level, x, y, z, width, height, depth, format, ty, &bytes,
            );
        } else {
            self.tex_sub_image_3d(
                target_gl, level, x, y, z, width, height, depth, format, ty, &bytes,
            );
        }
        self.unpack = prev;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::gl::{ContextConfig, DEFAULT_MAX_MEMORY_BYTES};
    use crate::shader::ir::GlApi;
    use crate::texture::{f16_to_f32, u8_int_to_lane, TexelData};

    fn context() -> GlContext {
        GlContext::new(ContextConfig {
            width: 4,
            height: 4,
            api: GlApi::WebGl2,
            depth: false,
            stencil: false,
            alpha: true,
            premultiplied_alpha: false,
            preserve_drawing_buffer: false,
            max_memory_bytes: DEFAULT_MAX_MEMORY_BYTES,
        })
        .expect("context")
    }

    fn bind_2d(ctx: &mut GlContext) -> u32 {
        let id = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, id);
        id
    }

    fn stored(ctx: &GlContext, id: u32) -> Vec<[f32; 4]> {
        let level = ctx
            .textures
            .get(&id)
            .expect("texture")
            .test_level(0, 0)
            .expect("level 0");
        match &level.data {
            TexelData::U8(d) => {
                let integer = level.format.is_u8_integer();
                let signed = level.format.is_signed_integer();
                d.chunks_exact(4)
                    .map(|p| {
                        if integer {
                            [
                                u8_int_to_lane(p[0], signed),
                                u8_int_to_lane(p[1], signed),
                                u8_int_to_lane(p[2], signed),
                                u8_int_to_lane(p[3], signed),
                            ]
                        } else {
                            [
                                p[0] as f32 / 255.0,
                                p[1] as f32 / 255.0,
                                p[2] as f32 / 255.0,
                                p[3] as f32 / 255.0,
                            ]
                        }
                    })
                    .collect()
            }
            TexelData::F32(d) => d
                .chunks_exact(4)
                .map(|c| [c[0], c[1], c[2], c[3]])
                .collect(),
            TexelData::F16(d) => d
                .chunks_exact(4)
                .map(|c| {
                    [
                        f16_to_f32(c[0]),
                        f16_to_f32(c[1]),
                        f16_to_f32(c[2]),
                        f16_to_f32(c[3]),
                    ]
                })
                .collect(),
            TexelData::R32F(d) => d.iter().map(|&v| [v, 0.0, 0.0, 1.0]).collect(),
            TexelData::Rg32F(d) => d.chunks_exact(2).map(|c| [c[0], c[1], 0.0, 1.0]).collect(),
            other => panic!("unexpected storage: {other:?}"),
        }
    }

    fn u8f(v: u8) -> f32 {
        v as f32 / 255.0
    }

    fn assert_close(actual: [f32; 4], expected: [f32; 4], tolerance: f32) {
        for i in 0..4 {
            assert!(
                (actual[i] - expected[i]).abs() <= tolerance,
                "channel {i}: {} != {} (actual {actual:?}, expected {expected:?})",
                actual[i],
                expected[i]
            );
        }
    }

    #[test]
    fn rgb_unsigned_byte_forces_alpha_to_one() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGB8,
            1,
            1,
            constants::RGB,
            constants::UNSIGNED_BYTE,
            1,
            1,
            &[200, 100, 50, 7],
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_close(
            stored(&ctx, id)[0],
            [u8f(200), u8f(100), u8f(50), 1.0],
            1e-6,
        );
    }

    #[test]
    fn luminance_uses_red_and_alpha_uses_alpha() {
        let mut ctx = context();
        let lum = bind_2d(&mut ctx);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::LUMINANCE,
            1,
            1,
            constants::LUMINANCE,
            constants::UNSIGNED_BYTE,
            1,
            1,
            &[120, 200, 50, 77],
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_close(
            stored(&ctx, lum)[0],
            [u8f(120), u8f(120), u8f(120), 1.0],
            1e-6,
        );

        let alpha = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, alpha);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::ALPHA,
            1,
            1,
            constants::ALPHA,
            constants::UNSIGNED_BYTE,
            1,
            1,
            &[120, 200, 50, 77],
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_close(stored(&ctx, alpha)[0], [0.0, 0.0, 0.0, u8f(77)], 1e-6);
    }

    #[test]
    fn r11f_g11f_b10f_uploads_from_rgb_float() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::R11F_G11F_B10F,
            1,
            1,
            constants::RGB,
            constants::FLOAT,
            1,
            1,
            &[255, 128, 64, 0],
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_close(stored(&ctx, id)[0], [1.0, u8f(128), u8f(64), 1.0], 1e-3);
    }

    #[test]
    fn r11f_g11f_b10f_uploads_from_packed_float() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        let source = [255, 128, 0, 255, 0, 0, 0, 255];
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::R11F_G11F_B10F,
            2,
            1,
            constants::RGB,
            constants::UNSIGNED_INT_10F_11F_11F_REV,
            2,
            1,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = stored(&ctx, id);
        assert_close(pixels[0], [1.0, u8f(128), 0.0, 1.0], 0.01);
        assert_close(pixels[1], [0.0, 0.0, 0.0, 1.0], 1e-6);
    }

    #[test]
    fn rgb9_e5_uploads_from_packed_shared_exponent() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        let source = [255, 0, 0, 255, 128, 64, 32, 255];
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGB9_E5,
            2,
            1,
            constants::RGB,
            constants::UNSIGNED_INT_5_9_9_9_REV,
            2,
            1,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = stored(&ctx, id);
        assert_close(pixels[0], [1.0, 0.0, 0.0, 1.0], 1e-6);
        assert_close(pixels[1], [u8f(128), u8f(64), u8f(32), 1.0], 0.002);
    }

    #[test]
    fn rgb10_a2_uploads_from_packed_2_10_10_10_rev() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        let source = [255, 0, 0, 255, 128, 64, 32, 128];
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGB10_A2,
            2,
            1,
            constants::RGBA,
            constants::UNSIGNED_INT_2_10_10_10_REV,
            2,
            1,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = stored(&ctx, id);
        assert_close(pixels[0], [1.0, 0.0, 0.0, 1.0], 1e-6);
        assert_close(
            pixels[1],
            [514.0 / 1023.0, 257.0 / 1023.0, 128.0 / 1023.0, 2.0 / 3.0],
            5e-4,
        );
    }

    #[test]
    fn rgba16f_uploads_from_half_float_components() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGBA16F,
            1,
            1,
            constants::RGBA,
            constants::HALF_FLOAT,
            1,
            1,
            &[255, 128, 64, 32],
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_close(
            stored(&ctx, id)[0],
            [1.0, u8f(128), u8f(64), u8f(32)],
            0.002,
        );
    }

    #[test]
    fn packed_16_bit_types_pack_their_fields() {
        let mut ctx = context();
        let rgb565 = bind_2d(&mut ctx);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGB565,
            3,
            1,
            constants::RGB,
            constants::UNSIGNED_SHORT_5_6_5,
            3,
            1,
            &[255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255],
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = stored(&ctx, rgb565);
        assert_close(pixels[0], [1.0, 0.0, 0.0, 1.0], 1e-6);
        assert_close(pixels[1], [0.0, 1.0, 0.0, 1.0], 1e-6);
        assert_close(pixels[2], [0.0, 0.0, 1.0, 1.0], 1e-6);

        let rgba4 = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, rgba4);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGBA4,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_SHORT_4_4_4_4,
            1,
            1,
            &[255, 136, 51, 17],
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_close(
            stored(&ctx, rgba4)[0],
            [u8f(255), u8f(136), u8f(51), u8f(17)],
            1e-6,
        );

        let rgb5_a1 = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, rgb5_a1);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGB5_A1,
            2,
            1,
            constants::RGBA,
            constants::UNSIGNED_SHORT_5_5_5_1,
            2,
            1,
            &[255, 0, 0, 255, 0, 255, 0, 0],
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = stored(&ctx, rgb5_a1);
        assert_close(pixels[0], [1.0, 0.0, 0.0, 1.0], 1e-6);
        assert_close(pixels[1], [0.0, 1.0, 0.0, 0.0], 1e-6);
    }

    #[test]
    fn rgba8ui_reads_integer_channels_without_normalizing() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8UI,
            1,
            1,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_BYTE,
            1,
            1,
            &[10, 20, 30, 40],
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_eq!(stored(&ctx, id)[0].map(f32::to_bits), [10, 20, 30, 40]);
    }

    #[test]
    fn r8_snorm_signs_the_byte_component() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::R8_SNORM,
            2,
            1,
            constants::RED,
            constants::BYTE,
            Some(&[127, 0]),
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = stored(&ctx, id);
        assert_close(pixels[0], [1.0, 0.0, 0.0, 1.0], 1e-6);
        assert_close(pixels[1], [0.0, 0.0, 0.0, 1.0], 1e-6);
    }

    #[test]
    fn flip_y_reverses_source_rows() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        ctx.pixel_storei(constants::UNPACK_FLIP_Y_WEBGL, 1);
        let source = [
            255, 0, 0, 255, 255, 0, 0, 255, 0, 255, 0, 255, 0, 255, 0, 255,
        ];
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            2,
            2,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = stored(&ctx, id);
        assert_close(pixels[0], [0.0, 1.0, 0.0, 1.0], 1e-6);
        assert_close(pixels[1], [0.0, 1.0, 0.0, 1.0], 1e-6);
        assert_close(pixels[2], [1.0, 0.0, 0.0, 1.0], 1e-6);
        assert_close(pixels[3], [1.0, 0.0, 0.0, 1.0], 1e-6);

        let rgb = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, rgb);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGB8,
            2,
            1,
            constants::RGB,
            constants::UNSIGNED_BYTE,
            2,
            2,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = stored(&ctx, rgb);
        assert_close(pixels[0], [0.0, 1.0, 0.0, 1.0], 1e-6);
        assert_close(pixels[1], [0.0, 1.0, 0.0, 1.0], 1e-6);
    }

    #[test]
    fn premultiply_alpha_scales_rgb_including_integer_formats() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        ctx.pixel_storei(constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL, 1);
        let source = [255, 128, 64, 128, 255, 0, 0, 0];
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            2,
            1,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_close(
            stored(&ctx, id)[0],
            [u8f(128), u8f(64), u8f(32), u8f(128)],
            1e-6,
        );

        let ui = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, ui);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8UI,
            2,
            1,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_BYTE,
            2,
            1,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let ui_pixels = stored(&ctx, ui);
        assert_eq!(ui_pixels[0].map(f32::to_bits), [128, 64, 32, 128]);
        assert_eq!(ui_pixels[1].map(f32::to_bits), [0, 0, 0, 0]);

        ctx.pixel_storei(constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL, 0);
        let unpremult = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, unpremult);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8UI,
            2,
            1,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_BYTE,
            2,
            1,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let raw_pixels = stored(&ctx, unpremult);
        assert_eq!(raw_pixels[0].map(f32::to_bits), [255, 128, 64, 128]);
        assert_eq!(raw_pixels[1].map(f32::to_bits), [255, 0, 0, 0]);
    }

    #[test]
    fn image_bitmap_ignores_flip_y_and_premultiply_alpha() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        ctx.pixel_storei(constants::UNPACK_FLIP_Y_WEBGL, 1);
        ctx.pixel_storei(constants::UNPACK_PREMULTIPLY_ALPHA_WEBGL, 1);
        let source = [
            255, 100, 50, 128, 255, 100, 50, 128, 10, 20, 30, 128, 10, 20, 30, 128,
        ];
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            2,
            2,
            &source,
            true,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = stored(&ctx, id);
        let first = [u8f(255), u8f(100), u8f(50), u8f(128)];
        let second = [u8f(10), u8f(20), u8f(30), u8f(128)];
        assert_close(pixels[0], first, 1e-6);
        assert_close(pixels[1], first, 1e-6);
        assert_close(pixels[2], second, 1e-6);
        assert_close(pixels[3], second, 1e-6);
    }

    #[test]
    fn skip_pixels_and_rows_zero_fill_outside_the_source() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        ctx.pixel_storei(constants::UNPACK_SKIP_PIXELS, 1);
        ctx.pixel_storei(constants::UNPACK_SKIP_ROWS, 1);
        let source = [1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16];
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            2,
            2,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = stored(&ctx, id);
        assert_close(pixels[0], [u8f(13), u8f(14), u8f(15), u8f(16)], 1e-6);
        assert_close(pixels[1], [0.0; 4], 1e-6);
        assert_close(pixels[2], [0.0; 4], 1e-6);
        assert_close(pixels[3], [0.0; 4], 1e-6);
    }

    #[test]
    fn sub_image_2d_updates_only_the_target_rectangle() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        let initial = [9, 19, 29, 255].repeat(6);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            3,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            Some(&initial),
        );
        let source = [255, 0, 0, 255, 0, 255, 0, 255];
        ctx.tex_sub_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            1,
            1,
            2,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            2,
            1,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let base = [u8f(9), u8f(19), u8f(29), 1.0];
        let pixels = stored(&ctx, id);
        assert_close(pixels[0], base, 1e-6);
        assert_close(pixels[1], base, 1e-6);
        assert_close(pixels[2], base, 1e-6);
        assert_close(pixels[3], base, 1e-6);
        assert_close(pixels[4], [1.0, 0.0, 0.0, 1.0], 1e-6);
        assert_close(pixels[5], [0.0, 1.0, 0.0, 1.0], 1e-6);

        let rgb = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D, rgb);
        let rgb_initial = [9, 19, 29, 9, 9, 19, 29, 9].to_vec();
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGB8,
            2,
            1,
            constants::RGB,
            constants::UNSIGNED_BYTE,
            2,
            1,
            &rgb_initial,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let rgb_source = [0, 0, 255, 0];
        ctx.tex_sub_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            0,
            0,
            1,
            1,
            constants::RGB,
            constants::UNSIGNED_BYTE,
            1,
            1,
            &rgb_source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert_close(stored(&ctx, rgb)[0], [0.0, 0.0, 1.0, 1.0], 1e-6);
    }

    #[test]
    fn invalid_format_type_and_dimensions_report_errors() {
        let mut ctx = context();
        bind_2d(&mut ctx);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            1,
            1,
            0x1234,
            constants::UNSIGNED_BYTE,
            1,
            1,
            &[0; 4],
            false,
        );
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            1,
            1,
            constants::RGBA,
            0x1234,
            1,
            1,
            &[0; 4],
            false,
        );
        assert_eq!(ctx.get_error(), constants::INVALID_ENUM);
        ctx.tex_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            constants::RGBA8,
            -1,
            1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            1,
            1,
            &[0; 4],
            false,
        );
        assert_eq!(ctx.get_error(), constants::INVALID_VALUE);
    }

    #[test]
    fn image_3d_uploads_consecutive_source_rows_as_slices() {
        let mut ctx = context();
        let id = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_3D, id);
        let source = [255, 0, 0, 255, 0, 255, 0, 255];
        ctx.tex_image_3d_from_rgba8(
            constants::TEXTURE_3D,
            0,
            constants::RGBA8,
            1,
            1,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            1,
            2,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = stored(&ctx, id);
        assert_eq!(pixels.len(), 2);
        assert_close(pixels[0], [1.0, 0.0, 0.0, 1.0], 1e-6);
        assert_close(pixels[1], [0.0, 1.0, 0.0, 1.0], 1e-6);
    }

    #[test]
    fn image_3d_flip_y_flips_whole_source_before_slicing() {
        let mut ctx = context();
        let id = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_3D, id);
        // 1x4 top-down source: rows 0..2 red, rows 2..4 blue.
        let source = [
            255, 0, 0, 255, 255, 0, 0, 255, 0, 0, 255, 255, 0, 0, 255, 255,
        ];
        ctx.pixel_storei(constants::UNPACK_FLIP_Y_WEBGL, 1);
        ctx.tex_image_3d_from_rgba8(
            constants::TEXTURE_3D,
            0,
            constants::RGBA8,
            1,
            2,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            1,
            4,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let pixels = stored(&ctx, id);
        assert_eq!(pixels.len(), 4);
        assert_close(pixels[0], [0.0, 0.0, 1.0, 1.0], 1e-6);
        assert_close(pixels[1], [0.0, 0.0, 1.0, 1.0], 1e-6);
        assert_close(pixels[2], [1.0, 0.0, 0.0, 1.0], 1e-6);
        assert_close(pixels[3], [1.0, 0.0, 0.0, 1.0], 1e-6);

        let strided = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_3D, strided);
        ctx.pixel_storei(constants::UNPACK_IMAGE_HEIGHT, 2);
        ctx.tex_image_3d_from_rgba8(
            constants::TEXTURE_3D,
            0,
            constants::RGBA8,
            1,
            1,
            2,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
            1,
            4,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let strided_pixels = stored(&ctx, strided);
        assert_eq!(strided_pixels.len(), 2);
        assert_close(strided_pixels[0], [0.0, 0.0, 1.0, 1.0], 1e-6);
        assert_close(strided_pixels[1], [1.0, 0.0, 0.0, 1.0], 1e-6);
    }

    fn copied_rgba32f(ctx: &GlContext, id: u32) -> Vec<[f32; 4]> {
        let texture = ctx.textures.get(&id).expect("texture");
        let (w, h) = texture.level_dims(0, 0).expect("dims");
        let mut out = vec![0.0f32; w as usize * h as usize * 4];
        assert!(texture.copy_level_rgba32f(0, 0, &mut out));
        out.chunks_exact(4)
            .map(|c| [c[0], c[1], c[2], c[3]])
            .collect()
    }

    #[test]
    fn rgba32f_null_and_rgba8_sub_image_stay_compact_u8() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA32F,
            256,
            256,
            constants::RGBA,
            constants::FLOAT,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        {
            let tex = ctx.textures.get(&id).expect("texture");
            assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rgba32F));
            assert_eq!(
                tex.level_gl_format(0, 0),
                Some((constants::RGBA32F, constants::FLOAT))
            );
            assert_eq!(tex.level_bytes(0, 0), 256 * 256 * 4);
            assert!(matches!(
                tex.test_level(0, 0).expect("level").data,
                TexelData::U8(_)
            ));
        }
        let mut source = Vec::with_capacity(256 * 256 * 4);
        for i in 0..256 * 256u32 {
            source.extend_from_slice(&[
                (i % 256) as u8,
                ((i * 7) % 256) as u8,
                ((i * 13) % 256) as u8,
                ((i * 29) % 256) as u8,
            ]);
        }
        ctx.tex_sub_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            0,
            0,
            256,
            256,
            constants::RGBA,
            constants::FLOAT,
            256,
            256,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let tex = ctx.textures.get(&id).expect("texture");
        assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rgba32F));
        assert_eq!(
            tex.level_gl_format(0, 0),
            Some((constants::RGBA32F, constants::FLOAT))
        );
        assert_eq!(tex.level_bytes(0, 0), 256 * 256 * 4);
        assert!(matches!(
            tex.test_level(0, 0).expect("level").data,
            TexelData::U8(_)
        ));
        let sampled = copied_rgba32f(&ctx, id);
        for index in [0usize, 1, 127, 255, 256, 65535] {
            let px = &source[index * 4..index * 4 + 4];
            assert_close(
                sampled[index],
                [u8f(px[0]), u8f(px[1]), u8f(px[2]), u8f(px[3])],
                1e-6,
            );
        }
    }

    #[test]
    fn rgb32f_and_3d_uploads_stay_compact_u8() {
        let mut ctx = context();
        let rgb = bind_2d(&mut ctx);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGB32F,
            2,
            1,
            constants::RGB,
            constants::FLOAT,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let source = [10, 20, 30, 99, 40, 50, 60, 7];
        ctx.tex_sub_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            0,
            0,
            2,
            1,
            constants::RGB,
            constants::FLOAT,
            2,
            1,
            &source,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let tex = ctx.textures.get(&rgb).expect("rgb texture");
        assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rgba32F));
        assert_eq!(
            tex.level_gl_format(0, 0),
            Some((constants::RGB32F, constants::FLOAT))
        );
        assert_eq!(tex.level_bytes(0, 0), 2 * 4);
        assert!(matches!(
            tex.test_level(0, 0).expect("level").data,
            TexelData::U8(_)
        ));
        let sampled = copied_rgba32f(&ctx, rgb);
        assert_close(sampled[0], [u8f(10), u8f(20), u8f(30), 1.0], 1e-6);
        assert_close(sampled[1], [u8f(40), u8f(50), u8f(60), 1.0], 1e-6);

        let source3d = [
            1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24,
            25, 26, 27, 28, 29, 30, 31, 32,
        ];
        let vol = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_3D, vol);
        ctx.tex_image_3d(
            constants::TEXTURE_3D,
            0,
            constants::RGBA32F,
            2,
            2,
            2,
            constants::RGBA,
            constants::FLOAT,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.tex_sub_image_3d_from_rgba8(
            constants::TEXTURE_3D,
            0,
            0,
            0,
            0,
            2,
            2,
            2,
            constants::RGBA,
            constants::FLOAT,
            2,
            4,
            &source3d,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        {
            let tex = ctx.textures.get(&vol).expect("3d texture");
            assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rgba32F));
            assert_eq!(
                tex.level_gl_format(0, 0),
                Some((constants::RGBA32F, constants::FLOAT))
            );
            assert_eq!(tex.level_depth(0, 0), 2);
            assert_eq!(tex.level_bytes(0, 0), 8 * 4);
            assert!(matches!(
                tex.test_level(0, 0).expect("level").data,
                TexelData::U8(_)
            ));
        }
        let vol_pixels = stored(&ctx, vol);
        assert_eq!(vol_pixels.len(), 8);
        for (i, px) in vol_pixels.iter().enumerate() {
            let s = &source3d[i * 4..i * 4 + 4];
            assert_close(*px, [u8f(s[0]), u8f(s[1]), u8f(s[2]), u8f(s[3])], 1e-6);
        }

        let arr = ctx.create_texture();
        ctx.bind_texture(constants::TEXTURE_2D_ARRAY, arr);
        ctx.tex_image_3d_from_rgba8(
            constants::TEXTURE_2D_ARRAY,
            0,
            constants::RGB32F,
            2,
            2,
            2,
            constants::RGB,
            constants::FLOAT,
            2,
            4,
            &source3d,
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let tex = ctx.textures.get(&arr).expect("array texture");
        assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rgba32F));
        assert_eq!(
            tex.level_gl_format(0, 0),
            Some((constants::RGB32F, constants::FLOAT))
        );
        assert_eq!(tex.level_depth(0, 0), 2);
        assert_eq!(tex.level_bytes(0, 0), 8 * 4);
        assert!(matches!(
            tex.test_level(0, 0).expect("level").data,
            TexelData::U8(_)
        ));
        let arr_pixels = stored(&ctx, arr);
        assert_eq!(arr_pixels.len(), 8);
        for (i, px) in arr_pixels.iter().enumerate() {
            let s = &source3d[i * 4..i * 4 + 4];
            assert_close(*px, [u8f(s[0]), u8f(s[1]), u8f(s[2]), 1.0], 1e-6);
        }
    }

    #[test]
    fn compact_rgba32f_promotes_on_non_byte_sub_image() {
        let mut ctx = context();
        let id = bind_2d(&mut ctx);
        ctx.tex_image_2d(
            constants::TEXTURE_2D,
            0,
            constants::RGBA32F,
            2,
            1,
            constants::RGBA,
            constants::FLOAT,
            None,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        ctx.tex_sub_image_2d_from_rgba8(
            constants::TEXTURE_2D,
            0,
            0,
            0,
            2,
            1,
            constants::RGBA,
            constants::FLOAT,
            2,
            1,
            &[10, 20, 30, 255, 40, 50, 60, 128],
            false,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        assert!(matches!(
            ctx.textures
                .get(&id)
                .expect("texture")
                .test_level(0, 0)
                .expect("level")
                .data,
            TexelData::U8(_)
        ));
        let mut floats = Vec::new();
        for v in [2.5f32, -1.25, 0.75, 1.0] {
            floats.extend_from_slice(&v.to_le_bytes());
        }
        ctx.tex_sub_image_2d(
            constants::TEXTURE_2D,
            0,
            1,
            0,
            1,
            1,
            constants::RGBA,
            constants::FLOAT,
            &floats,
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
        let tex = ctx.textures.get(&id).expect("texture");
        assert_eq!(tex.level_format(0, 0), Some(TexFormat::Rgba32F));
        assert_eq!(
            tex.level_gl_format(0, 0),
            Some((constants::RGBA32F, constants::FLOAT))
        );
        assert_eq!(tex.level_bytes(0, 0), 2 * 16);
        assert!(matches!(
            tex.test_level(0, 0).expect("level").data,
            TexelData::F32(_)
        ));
        let sampled = copied_rgba32f(&ctx, id);
        assert_close(sampled[0], [u8f(10), u8f(20), u8f(30), 1.0], 1e-6);
        assert_eq!(sampled[1], [2.5, -1.25, 0.75, 1.0]);
    }

    #[test]
    fn compact_rgba32f_stress_stays_under_ten_mib() {
        let mut ctx = context();
        let side = 384usize;
        let mut source = Vec::with_capacity(side * side * 4);
        for i in 0..side * side {
            source.extend_from_slice(&[
                (i % 256) as u8,
                ((i * 3) % 256) as u8,
                ((i * 5) % 256) as u8,
                ((i * 7) % 256) as u8,
            ]);
        }
        for i in 0..12 {
            let tex = ctx.create_texture();
            ctx.bind_texture(constants::TEXTURE_2D, tex);
            if i % 2 == 0 {
                ctx.tex_image_2d_from_rgba8(
                    constants::TEXTURE_2D,
                    0,
                    constants::RGBA32F,
                    side as i32,
                    side as i32,
                    constants::RGBA,
                    constants::FLOAT,
                    side as u32,
                    side as u32,
                    &source,
                    false,
                );
            } else {
                ctx.tex_image_2d(
                    constants::TEXTURE_2D,
                    0,
                    constants::RGBA32F,
                    side as i32,
                    side as i32,
                    constants::RGBA,
                    constants::FLOAT,
                    None,
                );
                assert_eq!(ctx.get_error(), constants::NO_ERROR);
                ctx.tex_sub_image_2d_from_rgba8(
                    constants::TEXTURE_2D,
                    0,
                    0,
                    0,
                    side as i32,
                    side as i32,
                    constants::RGBA,
                    constants::FLOAT,
                    side as u32,
                    side as u32,
                    &source,
                    false,
                );
            }
            assert_eq!(ctx.get_error(), constants::NO_ERROR, "texture {i}");
            let texture = ctx.textures.get(&tex).expect("texture");
            assert_eq!(
                texture.level_bytes(0, 0),
                side * side * 4,
                "texture {i} is 4 B/texel"
            );
            assert!(matches!(
                texture.test_level(0, 0).expect("level").data,
                TexelData::U8(_)
            ));
        }
        assert!(
            ctx.memory_used_bytes() < 10 * 1024 * 1024,
            "12 compact RGBA32F textures retain {} bytes",
            ctx.memory_used_bytes()
        );
        assert_eq!(ctx.get_error(), constants::NO_ERROR);
    }
}
