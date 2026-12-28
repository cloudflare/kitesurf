// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Texture and framebuffer format validation tables for WebGL 1 and WebGL 2.

use super::prelude::*;

/// Short alias for the GL enum constants referenced by the tables below.
use super::constants as c;

/// Component type class shared by the CopyTexImage2D compatibility rules.
#[derive(Clone, Copy, PartialEq, Eq)]
enum ColorClass {
    Normalized,
    SignedNormalized,
    Srgb,
    Float,
    SignedInteger,
    UnsignedInteger,
    Depth,
    DepthStencil,
}

/// Component widths and class of one internal format, for copy compatibility.
#[derive(Clone, Copy)]
struct FormatInfo {
    /// Component bit widths for R, G, B, A; zero marks an absent component.
    sizes: [u8; 4],
    class: ColorClass,
    /// True for the unsized WebGL 1 base formats.
    is_unsized: bool,
}

/// One table row: GL enum, component widths, and component class.
type FormatRow = (u32, [u8; 4], ColorClass);

/// The unsized WebGL 1 base formats.
const UNSIZED_FORMATS: &[FormatRow] = &[
    (c::ALPHA, [0, 0, 0, 8], ColorClass::Normalized),
    (c::LUMINANCE, [8, 0, 0, 0], ColorClass::Normalized),
    (c::LUMINANCE_ALPHA, [8, 0, 0, 8], ColorClass::Normalized),
    (c::RGB, [8, 8, 8, 0], ColorClass::Normalized),
    (c::RGBA, [8, 8, 8, 8], ColorClass::Normalized),
    (c::SRGB_EXT, [8, 8, 8, 0], ColorClass::Srgb),
    (c::SRGB_ALPHA_EXT, [8, 8, 8, 8], ColorClass::Srgb),
    (c::DEPTH_COMPONENT, [0, 0, 0, 0], ColorClass::Depth),
    (c::DEPTH_STENCIL, [0, 0, 0, 0], ColorClass::DepthStencil),
];

/// Sized vector formats in R, RG, RGB, RGBA order, one row per class and width.
#[rustfmt::skip]
const VECTOR_FORMATS: &[([u32; 4], u8, ColorClass)] = &[
    ([c::R8, c::RG8, c::RGB8, c::RGBA8], 8, ColorClass::Normalized),
    ([c::R16F, c::RG16F, c::RGB16F, c::RGBA16F], 16, ColorClass::Float),
    ([c::R32F, c::RG32F, c::RGB32F, c::RGBA32F], 32, ColorClass::Float),
    ([c::R8I, c::RG8I, c::RGB8I, c::RGBA8I], 8, ColorClass::SignedInteger),
    ([c::R16I, c::RG16I, c::RGB16I, c::RGBA16I], 16, ColorClass::SignedInteger),
    ([c::R32I, c::RG32I, c::RGB32I, c::RGBA32I], 32, ColorClass::SignedInteger),
    ([c::R8UI, c::RG8UI, c::RGB8UI, c::RGBA8UI], 8, ColorClass::UnsignedInteger),
    ([c::R16UI, c::RG16UI, c::RGB16UI, c::RGBA16UI], 16, ColorClass::UnsignedInteger),
    ([c::R32UI, c::RG32UI, c::RGB32UI, c::RGBA32UI], 32, ColorClass::UnsignedInteger),
    ([c::R8_SNORM, c::RG8_SNORM, c::RGB8_SNORM, c::RGBA8_SNORM], 8, ColorClass::SignedNormalized),
];

/// Sized formats that are packed, sRGB, or depth, plus the depth formats.
const SPECIAL_SIZED_FORMATS: &[FormatRow] = &[
    (c::RGB565, [5, 6, 5, 0], ColorClass::Normalized),
    (c::RGBA4, [4, 4, 4, 4], ColorClass::Normalized),
    (c::RGB5_A1, [5, 5, 5, 1], ColorClass::Normalized),
    (c::RGB10_A2, [10, 10, 10, 2], ColorClass::Normalized),
    (c::RGB10_A2UI, [10, 10, 10, 2], ColorClass::UnsignedInteger),
    (c::SRGB8, [8, 8, 8, 0], ColorClass::Srgb),
    (c::SRGB8_ALPHA8, [8, 8, 8, 8], ColorClass::Srgb),
    (c::R11F_G11F_B10F, [11, 11, 10, 0], ColorClass::Float),
    (c::RGB9_E5, [9, 9, 9, 0], ColorClass::Float),
    (c::DEPTH_COMPONENT16, [0, 0, 0, 0], ColorClass::Depth),
    (c::DEPTH_COMPONENT24, [0, 0, 0, 0], ColorClass::Depth),
    (c::DEPTH_COMPONENT32F, [0, 0, 0, 0], ColorClass::Depth),
    (c::DEPTH24_STENCIL8, [0, 0, 0, 0], ColorClass::DepthStencil),
    (c::DEPTH32F_STENCIL8, [0, 0, 0, 0], ColorClass::DepthStencil),
];

/// Looks one GL enum up in a table of explicit format rows.
fn table_info(table: &[FormatRow], fmt: u32) -> Option<FormatInfo> {
    let (_, sizes, class) = table.iter().find(|&&(gl, _, _)| gl == fmt)?;
    Some(FormatInfo {
        sizes: *sizes,
        class: *class,
        is_unsized: false,
    })
}

/// Looks one GL enum up in the sized vector table, deriving its component widths.
fn vector_info(fmt: u32) -> Option<FormatInfo> {
    for &(enums, bits, class) in VECTOR_FORMATS {
        let Some(channels) = enums.iter().position(|&gl| gl == fmt) else {
            continue;
        };
        let mut sizes = [0u8; 4];
        sizes[..=channels].fill(bits);
        return Some(FormatInfo {
            sizes,
            class,
            is_unsized: false,
        });
    }
    None
}

/// Returns the component layout and class of an internal format.
fn format_info(fmt: u32) -> Option<FormatInfo> {
    if let Some(mut info) = table_info(UNSIZED_FORMATS, fmt) {
        info.is_unsized = true;
        return Some(info);
    }
    table_info(SPECIAL_SIZED_FORMATS, fmt).or_else(|| vector_info(fmt))
}

/// True for color internal formats that need wide (RGBA32F) storage.
pub(super) fn gl_internal_format_is_wide(fmt: u32) -> bool {
    match format_info(fmt) {
        Some(info) => match info.class {
            ColorClass::Float | ColorClass::SignedInteger | ColorClass::UnsignedInteger => true,
            // RGB8_SNORM stays on RGBA8 storage; the other signed-normalized formats are wide.
            ColorClass::SignedNormalized => fmt != c::RGB8_SNORM,
            ColorClass::Normalized => fmt == c::RGB10_A2,
            ColorClass::Srgb | ColorClass::Depth | ColorClass::DepthStencil => false,
        },
        None => false,
    }
}

/// Component class of a color internal format for blitFramebuffer compatibility checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InternalFormatClass {
    SignedInt,
    UnsignedInt,
    FloatOrNorm,
}

/// blitFramebuffer class of a color internal format; unknown formats read as normalized.
pub(super) fn gl_internal_format_class(fmt: u32) -> InternalFormatClass {
    match format_info(fmt).map(|info| info.class) {
        Some(ColorClass::SignedInteger) => InternalFormatClass::SignedInt,
        Some(ColorClass::UnsignedInteger) => InternalFormatClass::UnsignedInt,
        _ => InternalFormatClass::FloatOrNorm,
    }
}

/// True when a color internal format stores floating-point components.
pub(super) fn gl_internal_format_is_float(fmt: u32) -> bool {
    matches!(
        format_info(fmt).map(|info| info.class),
        Some(ColorClass::Float)
    )
}

/// True when a color internal format stores sRGB-encoded components.
pub(super) fn gl_internal_format_is_srgb(fmt: u32) -> bool {
    matches!(
        format_info(fmt).map(|info| info.class),
        Some(ColorClass::Srgb)
    )
}

/// FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE value for one internal format.
pub(super) fn gl_internal_format_component_type(fmt: u32) -> Option<u32> {
    const SIGNED_NORMALIZED: u32 = 0x8F9C;
    let class = format_info(fmt)?.class;
    Some(match class {
        ColorClass::Normalized | ColorClass::Srgb => c::UNSIGNED_NORMALIZED,
        ColorClass::SignedNormalized => SIGNED_NORMALIZED,
        ColorClass::Float => c::FLOAT,
        ColorClass::SignedInteger => c::INT,
        ColorClass::UnsignedInteger => c::UNSIGNED_INT,
        ColorClass::Depth | ColorClass::DepthStencil => c::UNSIGNED_NORMALIZED,
    })
}

/// Client format enums glReadPixels accepts in WebGL 1 and 2.
#[rustfmt::skip]
const READ_PIXEL_FORMATS: &[u32] = &[
    c::ALPHA, c::RED, c::RG, c::RGB, c::RGBA, c::RED_INTEGER, c::RG_INTEGER, c::RGB_INTEGER,
    c::RGBA_INTEGER,
];

/// Client formats that select integer channels in glReadPixels.
#[rustfmt::skip]
const READ_INTEGER_FORMATS: &[u32] = &[
    c::RED_INTEGER, c::RG_INTEGER, c::RGB_INTEGER, c::RGBA_INTEGER,
];

/// Client type enums glReadPixels accepts as valid GL enums.
#[rustfmt::skip]
const READ_PIXEL_TYPES: &[u32] = &[
    c::UNSIGNED_BYTE, c::BYTE, c::UNSIGNED_SHORT, c::SHORT, c::UNSIGNED_INT, c::INT,
    c::HALF_FLOAT, c::HALF_FLOAT_OES, c::FLOAT, c::UNSIGNED_SHORT_5_6_5,
    c::UNSIGNED_SHORT_4_4_4_4, c::UNSIGNED_SHORT_5_5_5_1, c::UNSIGNED_INT_2_10_10_10_REV,
    c::UNSIGNED_INT_10F_11F_11F_REV, c::UNSIGNED_INT_5_9_9_9_REV,
];

/// True for the client format enums glReadPixels accepts in WebGL 1 and 2.
pub(super) fn is_valid_read_pixel_format(format: u32) -> bool {
    READ_PIXEL_FORMATS.contains(&format)
}

/// True when a glReadPixels format selects integer channels.
pub(super) fn read_pixel_format_is_integer(format: u32) -> bool {
    READ_INTEGER_FORMATS.contains(&format)
}

/// True for the client type enums glReadPixels accepts as valid GL enums.
pub(super) fn is_valid_read_pixel_type(ty: u32) -> bool {
    READ_PIXEL_TYPES.contains(&ty)
}

/// WebGL 1 base formats plus the formats its extensions enable.
fn is_webgl1_base_or_ext_format(format: u32, ext: &EnabledExtensions) -> bool {
    match format {
        c::ALPHA | c::LUMINANCE | c::LUMINANCE_ALPHA | c::RGB | c::RGBA => true,
        c::DEPTH_COMPONENT | c::DEPTH_STENCIL => ext.webgl_depth_texture,
        c::SRGB_EXT | c::SRGB_ALPHA_EXT => ext.ext_srgb,
        _ => false,
    }
}

/// WebGL 1 base types plus the types its extensions enable.
fn is_webgl1_type(ty: u32, ext: &EnabledExtensions) -> bool {
    const DEPTH_TYPES: &[u32] = &[c::UNSIGNED_SHORT, c::UNSIGNED_INT, c::UNSIGNED_INT_24_8];
    matches!(
        ty,
        c::UNSIGNED_BYTE
            | c::UNSIGNED_SHORT_5_6_5
            | c::UNSIGNED_SHORT_4_4_4_4
            | c::UNSIGNED_SHORT_5_5_5_1
    ) || (DEPTH_TYPES.contains(&ty) && ext.webgl_depth_texture)
        || (ty == c::FLOAT && ext.oes_texture_float)
        || (ty == c::HALF_FLOAT_OES && ext.oes_texture_half_float)
}

/// GLES 2.0 format/type pair validity, including the float texture extensions.
fn is_webgl1_format_type_pair(format: u32, ty: u32, ext: &EnabledExtensions) -> bool {
    let float_ty = (ty == c::FLOAT && ext.oes_texture_float)
        || (ty == c::HALF_FLOAT_OES && ext.oes_texture_half_float);
    match format {
        c::ALPHA | c::LUMINANCE | c::LUMINANCE_ALPHA => ty == c::UNSIGNED_BYTE || float_ty,
        c::RGB => matches!(ty, c::UNSIGNED_BYTE | c::UNSIGNED_SHORT_5_6_5) || float_ty,
        c::RGBA => {
            matches!(
                ty,
                c::UNSIGNED_BYTE | c::UNSIGNED_SHORT_4_4_4_4 | c::UNSIGNED_SHORT_5_5_5_1
            ) || float_ty
        }
        c::SRGB_EXT | c::SRGB_ALPHA_EXT => ty == c::UNSIGNED_BYTE,
        c::DEPTH_COMPONENT => matches!(ty, c::UNSIGNED_SHORT | c::UNSIGNED_INT),
        c::DEPTH_STENCIL => ty == c::UNSIGNED_INT_24_8,
        _ => false,
    }
}

fn validate_webgl1_tex_image_format(
    ext: &EnabledExtensions,
    internal_fmt: u32,
    format: u32,
    ty: u32,
) -> Result<(), u32> {
    if !is_webgl1_base_or_ext_format(internal_fmt, ext)
        || !is_webgl1_base_or_ext_format(format, ext)
    {
        return Err(c::INVALID_ENUM);
    }
    if !is_webgl1_type(ty, ext) {
        return Err(c::INVALID_ENUM);
    }
    if internal_fmt != format {
        return Err(c::INVALID_OPERATION);
    }
    if !is_webgl1_format_type_pair(format, ty, ext) {
        return Err(c::INVALID_OPERATION);
    }
    Ok(())
}

/// ES 3.0 unsized texture formats, which are the WebGL 1 base color formats.
#[rustfmt::skip]
const ES3_UNSIZED_FORMATS: &[u32] =
    &[c::ALPHA, c::LUMINANCE, c::LUMINANCE_ALPHA, c::RGB, c::RGBA];

/// Client format enums ES 3.0 texImage* accepts.
#[rustfmt::skip]
const ES3_FORMATS: &[u32] = &[
    c::ALPHA, c::LUMINANCE, c::LUMINANCE_ALPHA, c::RGB, c::RGBA, c::RED, c::RG,
    c::RED_INTEGER, c::RG_INTEGER, c::RGB_INTEGER, c::RGBA_INTEGER, c::DEPTH_COMPONENT,
    c::DEPTH_STENCIL,
];

/// Client type enums ES 3.0 texImage* accepts.
#[rustfmt::skip]
const ES3_TYPES: &[u32] = &[
    c::BYTE, c::UNSIGNED_BYTE, c::SHORT, c::UNSIGNED_SHORT, c::INT, c::UNSIGNED_INT, c::FLOAT,
    c::HALF_FLOAT, c::UNSIGNED_SHORT_4_4_4_4, c::UNSIGNED_SHORT_5_5_5_1, c::UNSIGNED_SHORT_5_6_5,
    c::UNSIGNED_INT_2_10_10_10_REV, c::UNSIGNED_INT_24_8, c::UNSIGNED_INT_10F_11F_11F_REV,
    c::UNSIGNED_INT_5_9_9_9_REV, c::FLOAT_32_UNSIGNED_INT_24_8_REV,
];

fn is_es3_unsized_tex_format(fmt: u32) -> bool {
    ES3_UNSIZED_FORMATS.contains(&fmt)
}

fn is_es3_sized_internal_format(fmt: u32) -> bool {
    format_info(fmt).is_some_and(|info| !info.is_unsized)
}

fn is_es3_internal_format(fmt: u32) -> bool {
    is_es3_unsized_tex_format(fmt) || is_es3_sized_internal_format(fmt)
}

fn is_es3_format(format: u32) -> bool {
    ES3_FORMATS.contains(&format)
}

fn is_es3_type(ty: u32) -> bool {
    ES3_TYPES.contains(&ty)
}

const ES3_COLOR_FORMATS: [u32; 4] = [c::RED, c::RG, c::RGB, c::RGBA];

const ES3_INTEGER_FORMATS: [u32; 4] = [
    c::RED_INTEGER,
    c::RG_INTEGER,
    c::RGB_INTEGER,
    c::RGBA_INTEGER,
];

/// Client format enum for a sized color format, from its non-zero component widths.
fn es3_channel_format(sizes: [u8; 4], integer: bool) -> u32 {
    let channels = sizes.iter().filter(|&&size| size != 0).count().max(1);
    let table = if integer {
        ES3_INTEGER_FORMATS
    } else {
        ES3_COLOR_FORMATS
    };
    table[channels - 1]
}

/// Accepted client type enums for the packed and depth internal formats.
fn es3_special_type_set(internal_fmt: u32) -> Option<&'static [u32]> {
    Some(match internal_fmt {
        c::RGB565 => &[c::UNSIGNED_BYTE, c::UNSIGNED_SHORT_5_6_5],
        c::RGBA4 => &[c::UNSIGNED_BYTE, c::UNSIGNED_SHORT_4_4_4_4],
        c::RGB5_A1 => &[
            c::UNSIGNED_BYTE,
            c::UNSIGNED_SHORT_5_5_5_1,
            c::UNSIGNED_INT_2_10_10_10_REV,
        ],
        c::RGB10_A2 | c::RGB10_A2UI => &[c::UNSIGNED_INT_2_10_10_10_REV],
        c::R11F_G11F_B10F => &[c::UNSIGNED_INT_10F_11F_11F_REV, c::HALF_FLOAT, c::FLOAT],
        c::RGB9_E5 => &[c::UNSIGNED_INT_5_9_9_9_REV, c::HALF_FLOAT, c::FLOAT],
        c::DEPTH_COMPONENT16 => &[c::UNSIGNED_SHORT, c::UNSIGNED_INT],
        c::DEPTH_COMPONENT24 => &[c::UNSIGNED_INT],
        c::DEPTH_COMPONENT32F => &[c::FLOAT],
        c::DEPTH24_STENCIL8 => &[c::UNSIGNED_INT_24_8],
        c::DEPTH32F_STENCIL8 => &[c::FLOAT_32_UNSIGNED_INT_24_8_REV],
        _ => return None,
    })
}

/// Accepted client type enums for the unsized WebGL 1 base formats.
fn es3_unsized_type_set(internal_fmt: u32) -> &'static [u32] {
    match internal_fmt {
        c::RGB => &[c::UNSIGNED_BYTE, c::UNSIGNED_SHORT_5_6_5],
        c::RGBA => &[
            c::UNSIGNED_BYTE,
            c::UNSIGNED_SHORT_4_4_4_4,
            c::UNSIGNED_SHORT_5_5_5_1,
        ],
        c::ALPHA | c::LUMINANCE | c::LUMINANCE_ALPHA => &[c::UNSIGNED_BYTE],
        _ => &[],
    }
}

/// Signed integer client type for one component width.
fn signed_int_type(bits: u8) -> u32 {
    match bits {
        8 => c::BYTE,
        16 => c::SHORT,
        _ => c::INT,
    }
}

/// Unsigned integer client type for one component width.
fn unsigned_int_type(bits: u8) -> u32 {
    match bits {
        8 => c::UNSIGNED_BYTE,
        16 => c::UNSIGNED_SHORT,
        _ => c::UNSIGNED_INT,
    }
}

/// GLES 3.0 texImage* format/type pair of one internal format, from format_info.
fn is_es3_format_type_pair(internal_fmt: u32, format: u32, ty: u32) -> bool {
    use ColorClass::*;
    let Some(info) = format_info(internal_fmt) else {
        return false;
    };
    if info.is_unsized {
        return format == internal_fmt && es3_unsized_type_set(internal_fmt).contains(&ty);
    }
    let integer = matches!(info.class, SignedInteger | UnsignedInteger);
    let expected = match info.class {
        Depth => c::DEPTH_COMPONENT,
        DepthStencil => c::DEPTH_STENCIL,
        _ => es3_channel_format(info.sizes, integer),
    };
    if format != expected {
        return false;
    }
    if let Some(types) = es3_special_type_set(internal_fmt) {
        return types.contains(&ty);
    }
    match info.class {
        SignedNormalized => ty == c::BYTE,
        Srgb | Normalized => ty == c::UNSIGNED_BYTE,
        Float => match info.sizes[0] {
            16 => matches!(ty, c::HALF_FLOAT | c::FLOAT),
            _ => ty == c::FLOAT,
        },
        SignedInteger => ty == signed_int_type(info.sizes[0]),
        UnsignedInteger => ty == unsigned_int_type(info.sizes[0]),
        Depth | DepthStencil => false,
    }
}

fn validate_webgl2_tex_image_format(internal_fmt: u32, format: u32, ty: u32) -> Result<(), u32> {
    // GLES 3.0 §3.8.3: texImage* reports INVALID_VALUE for an unaccepted internalformat,
    // while an unaccepted format or type reports INVALID_ENUM.
    if !is_es3_internal_format(internal_fmt) {
        return Err(c::INVALID_VALUE);
    }
    if !is_es3_format(format) || !is_es3_type(ty) {
        return Err(c::INVALID_ENUM);
    }
    if !is_es3_format_type_pair(internal_fmt, format, ty) {
        return Err(c::INVALID_OPERATION);
    }
    Ok(())
}

/// Validates texImage2D/texImage3D internal format, format, and type.
#[optimize(size)]
pub(super) fn validate_tex_image_format(
    api: GlApi,
    ext: &EnabledExtensions,
    internal_fmt: u32,
    format: u32,
    ty: u32,
) -> Result<(), u32> {
    match api {
        GlApi::WebGl1 => validate_webgl1_tex_image_format(ext, internal_fmt, format, ty),
        GlApi::WebGl2 => validate_webgl2_tex_image_format(internal_fmt, format, ty),
    }
}

/// Internal formats a WebGL 2 texImage2D DOM upload accepts.
#[rustfmt::skip]
const WEBGL2_DOM_INTERNAL_FORMATS: &[u32] = &[
    c::RGB, c::RGBA, c::LUMINANCE_ALPHA, c::LUMINANCE, c::ALPHA, c::R8, c::R16F, c::R32F,
    c::R8UI, c::RG8, c::RG16F, c::RG32F, c::RG8UI, c::RGB8, c::SRGB8, c::RGB565,
    c::R11F_G11F_B10F, c::RGB9_E5, c::RGB16F, c::RGB32F, c::RGB8UI, c::RGBA8, c::SRGB8_ALPHA8,
    c::RGB5_A1, c::RGBA4, c::RGB10_A2, c::RGBA16F, c::RGBA32F, c::RGBA8UI,
];

/// Validates a texImage2D upload whose source is a DOM element or image.
pub(super) fn validate_dom_tex_image_format(
    api: GlApi,
    ext: &EnabledExtensions,
    internal_fmt: u32,
    format: u32,
    ty: u32,
) -> Result<(), u32> {
    match api {
        GlApi::WebGl1 => {
            validate_tex_image_format(api, ext, internal_fmt, format, ty)?;
            if matches!(internal_fmt, c::DEPTH_COMPONENT | c::DEPTH_STENCIL) {
                return Err(c::INVALID_OPERATION);
            }
            Ok(())
        }
        GlApi::WebGl2 => {
            if !WEBGL2_DOM_INTERNAL_FORMATS.contains(&internal_fmt) {
                return Err(c::INVALID_ENUM);
            }
            validate_tex_image_format(api, ext, internal_fmt, format, ty)
        }
    }
}

/// Validates texSubImage* format/type against the destination level's stored format.
pub(super) fn validate_level_upload_format(
    api: GlApi,
    ext: &EnabledExtensions,
    dst_internal_fmt: u32,
    dst_type: u32,
    format: u32,
    ty: u32,
    dom: bool,
) -> Result<(), u32> {
    if dst_internal_fmt == 0 {
        return Ok(());
    }
    match api {
        GlApi::WebGl1 => {
            let check = if dom {
                validate_dom_tex_image_format(api, ext, format, format, ty)
            } else {
                validate_tex_image_format(api, ext, format, format, ty)
            };
            check?;
            if format != dst_internal_fmt || (dst_type != 0 && ty != dst_type) {
                return Err(c::INVALID_OPERATION);
            }
            Ok(())
        }
        GlApi::WebGl2 => {
            if dom {
                validate_dom_tex_image_format(api, ext, dst_internal_fmt, format, ty)
            } else {
                validate_tex_image_format(api, ext, dst_internal_fmt, format, ty)
            }
        }
    }
}

/// True only for the ES 3.0 sized internal formats accepted by texStorage2D/3D.
#[cfg(test)]
pub(super) fn is_valid_tex_storage_internal_format(internal_fmt: u32) -> bool {
    is_es3_sized_internal_format(internal_fmt)
}

/// True when fmt is a compressed format enabled by its WebGL extension.
pub(super) fn is_compressed_format_enabled(ext: &EnabledExtensions, fmt: u32) -> bool {
    use CompressedFormat::*;
    let Some(format) = CompressedFormat::from_gl(fmt) else {
        return false;
    };
    match format {
        SrgbS3tcDxt1 | SrgbAlphaS3tcDxt1 | SrgbAlphaS3tcDxt3 | SrgbAlphaS3tcDxt5 => {
            ext.webgl_compressed_texture_s3tc_srgb
        }
        RgbS3tcDxt1 | RgbaS3tcDxt1 | RgbaS3tcDxt3 | RgbaS3tcDxt5 => {
            ext.webgl_compressed_texture_s3tc
        }
        RedRgtc1 | SignedRedRgtc1 | RedGreenRgtc2 | SignedRedGreenRgtc2 => {
            ext.ext_texture_compression_rgtc
        }
    }
}

/// True for ES 3.0 sized formats and compressed formats with their extension enabled.
pub(super) fn is_valid_tex_storage_internal_format_for(
    ext: &EnabledExtensions,
    internal_fmt: u32,
) -> bool {
    is_es3_sized_internal_format(internal_fmt) || is_compressed_format_enabled(ext, internal_fmt)
}

/// WebGL 1 internal formats that are color-renderable without an extension.
const WEBGL1_RENDERABLE: &[u32] = &[c::RGBA, c::RGB, c::RGBA4, c::RGB5_A1, c::RGB565];

/// WebGL 2 internal formats that are color-renderable without an extension.
#[rustfmt::skip]
const WEBGL2_RENDERABLE: &[u32] = &[
    c::RGB, c::RGBA, c::R8, c::RG8, c::RGB8, c::RGB565, c::RGBA4, c::RGB5_A1, c::RGBA8,
    c::RGB10_A2, c::RGB10_A2UI, c::SRGB8_ALPHA8, c::R8I, c::R8UI, c::R16I, c::R16UI, c::R32I,
    c::R32UI, c::RG8I, c::RG8UI, c::RG16I, c::RG16UI, c::RG32I, c::RG32UI, c::RGBA8I,
    c::RGBA8UI, c::RGBA16I, c::RGBA16UI, c::RGBA32I, c::RGBA32UI,
];

/// WebGL 2 float formats gated by EXT_color_buffer_half_float or EXT_color_buffer_float.
const WEBGL2_HALF_FLOAT_FORMATS: &[u32] = &[c::R16F, c::RG16F, c::RGBA16F];

/// WebGL 2 float formats gated by EXT_color_buffer_float only.
const WEBGL2_FLOAT_FORMATS: &[u32] = &[c::R32F, c::RG32F, c::RGBA32F, c::R11F_G11F_B10F];

/// WebGL 2 signed-normalized formats gated by EXT_render_snorm.
const WEBGL2_SNORM_FORMATS: &[u32] = &[c::R8_SNORM, c::RG8_SNORM, c::RGBA8_SNORM];

fn is_webgl1_color_renderable(
    ext: &EnabledExtensions,
    internal_fmt: u32,
    allow_float_render: bool,
) -> bool {
    if WEBGL1_RENDERABLE.contains(&internal_fmt)
        || (internal_fmt == c::SRGB_ALPHA_EXT && ext.ext_srgb)
    {
        return true;
    }
    match internal_fmt {
        c::RGBA16F | c::RGB16F => allow_float_render || ext.ext_color_buffer_half_float,
        c::RGBA32F | c::RGB32F => allow_float_render || ext.ext_color_buffer_float,
        _ => false,
    }
}

fn is_webgl2_color_renderable(
    ext: &EnabledExtensions,
    internal_fmt: u32,
    allow_float_render: bool,
) -> bool {
    if WEBGL2_RENDERABLE.contains(&internal_fmt) {
        return true;
    }
    if WEBGL2_HALF_FLOAT_FORMATS.contains(&internal_fmt) {
        return allow_float_render || ext.ext_color_buffer_float || ext.ext_color_buffer_half_float;
    }
    if WEBGL2_FLOAT_FORMATS.contains(&internal_fmt) {
        return allow_float_render || ext.ext_color_buffer_float;
    }
    if WEBGL2_SNORM_FORMATS.contains(&internal_fmt) {
        return ext.ext_render_snorm;
    }
    internal_fmt == c::RGB9_E5 && ext.webgl_render_shared_exponent
}

/// True when a texture with this internal format can attach as a color target.
pub(super) fn is_color_renderable_texture_format(
    api: GlApi,
    ext: &EnabledExtensions,
    gl_internal_fmt: u32,
    allow_float_render: bool,
) -> bool {
    match api {
        GlApi::WebGl1 => is_webgl1_color_renderable(ext, gl_internal_fmt, allow_float_render),
        GlApi::WebGl2 => is_webgl2_color_renderable(ext, gl_internal_fmt, allow_float_render),
    }
}

/// WebGL 1 renderbufferStorage support for one internal format.
fn webgl1_renderbuffer_supported(ext: &EnabledExtensions, fmt: u32) -> bool {
    if matches!(fmt, c::SRGB_EXT | c::SRGB_ALPHA_EXT) {
        return false;
    }
    if fmt == c::SRGB8_ALPHA8 {
        return ext.ext_srgb;
    }
    // WebGL 1 exposes the half-float renderbuffer formats through
    // EXT_color_buffer_half_float and RGBA32F through WEBGL_color_buffer_float;
    // sized ES 3.0 integer and signed-normalized formats stay invalid.
    if matches!(fmt, c::RGBA16F | c::RGB16F) {
        return ext.ext_color_buffer_half_float || ext.ext_color_buffer_float;
    }
    if matches!(fmt, c::RGBA32F | c::RGB32F) {
        return ext.ext_color_buffer_float;
    }
    !is_wide_color_internal_format(fmt) && renderbuffer_format(fmt).is_some()
}

/// WebGL 2 renderbufferStorage support for one internal format.
fn webgl2_renderbuffer_supported(ext: &EnabledExtensions, fmt: u32) -> bool {
    if matches!(fmt, c::RGB16F | c::RGB32F) {
        return false;
    }
    if WEBGL2_HALF_FLOAT_FORMATS.contains(&fmt) {
        return ext.ext_color_buffer_float || ext.ext_color_buffer_half_float;
    }
    if WEBGL2_FLOAT_FORMATS.contains(&fmt) {
        return ext.ext_color_buffer_float;
    }
    if WEBGL2_SNORM_FORMATS.contains(&fmt) {
        return ext.ext_render_snorm;
    }
    if fmt == c::RGB9_E5 {
        return ext.webgl_render_shared_exponent;
    }
    renderbuffer_format(fmt).is_some()
}

/// Validates a renderbufferStorage internal format against the API and enabled extensions.
pub(super) fn validate_renderbuffer_internal_format(
    api: GlApi,
    ext: &EnabledExtensions,
    internal_fmt: u32,
) -> Result<(), u32> {
    let supported = if api == GlApi::WebGl1 {
        webgl1_renderbuffer_supported(ext, internal_fmt)
    } else {
        webgl2_renderbuffer_supported(ext, internal_fmt)
    };
    if supported {
        Ok(())
    } else {
        Err(c::INVALID_ENUM)
    }
}

/// Component bit widths [R, G, B, A] of one GL internal format.
pub(super) fn gl_internal_format_component_bits(fmt: u32) -> [u8; 4] {
    match format_info(fmt) {
        Some(info) => info.sizes,
        None if fmt == c::STENCIL_INDEX8 => [0, 0, 0, 0],
        None => [8, 8, 8, 8],
    }
}

/// Depth bits of a depth or depth-stencil attachment internal format.
pub(super) fn depth_bits_for_internal_format(fmt: u32) -> i32 {
    match fmt {
        c::DEPTH_COMPONENT16 => 16,
        c::DEPTH_COMPONENT | c::DEPTH_COMPONENT24 | c::DEPTH24_STENCIL8 | c::DEPTH_STENCIL => 24,
        c::DEPTH_COMPONENT32F | c::DEPTH32F_STENCIL8 => 32,
        _ => 0,
    }
}

/// Stencil bits of a stencil or depth-stencil attachment internal format.
pub(super) fn stencil_bits_for_internal_format(fmt: u32) -> i32 {
    match fmt {
        c::STENCIL_INDEX8 | c::DEPTH24_STENCIL8 | c::DEPTH32F_STENCIL8 | c::DEPTH_STENCIL => 8,
        _ => 0,
    }
}

/// True when the internal format carries a distinct alpha channel.
pub(super) fn gl_internal_format_has_alpha(fmt: u32) -> bool {
    format_info(fmt).is_some_and(|info| info.sizes[3] != 0)
}

/// GL internal-format enum matching one stored TexFormat, for fallbacks.
pub(super) fn gl_internal_format_for_tex_format(fmt: TexFormat) -> u32 {
    use TexFormat as F;
    match fmt {
        F::Rgba8 => c::RGBA8,
        F::Rgb8 => c::RGB8,
        F::Alpha8 => c::ALPHA,
        F::Luminance8 => c::LUMINANCE,
        F::LuminanceAlpha8 => c::LUMINANCE_ALPHA,
        F::R8 => c::R8,
        F::Rg8 => c::RG8,
        F::R32F => c::R32F,
        F::Rg32F => c::RG32F,
        F::Rgba16F => c::RGBA16F,
        F::Rgba32F => c::RGBA32F,
        F::Depth32F => c::DEPTH_COMPONENT32F,
        F::Srgb8 => c::SRGB8,
        F::Srgb8Alpha8 => c::SRGB8_ALPHA8,
        F::Depth24Stencil8 => c::DEPTH24_STENCIL8,
        F::R8I => c::R8I,
        F::R8Ui => c::R8UI,
        F::R16I => c::R16I,
        F::R16Ui => c::R16UI,
        F::R32I => c::R32I,
        F::R32Ui => c::R32UI,
        F::Rg8I => c::RG8I,
        F::Rg8Ui => c::RG8UI,
        F::Rg16I => c::RG16I,
        F::Rg16Ui => c::RG16UI,
        F::Rg32I => c::RG32I,
        F::Rg32Ui => c::RG32UI,
        F::Rgba8I => c::RGBA8I,
        F::Rgba8Ui => c::RGBA8UI,
        F::Rgba16I => c::RGBA16I,
        F::Rgba16Ui => c::RGBA16UI,
        F::Rgba32I => c::RGBA32I,
        F::Rgba32Ui => c::RGBA32UI,
        F::Compressed(cf) => cf.gl_enum(),
    }
}

/// WebGL 1 copyTexImage2D destination formats.
#[rustfmt::skip]
const WEBGL1_COPY_DSTS: &[u32] = &[
    c::ALPHA, c::LUMINANCE, c::LUMINANCE_ALPHA, c::RGB, c::RGBA, c::SRGB_EXT, c::SRGB_ALPHA_EXT,
];

fn is_webgl1_copy_dst(fmt: u32) -> bool {
    WEBGL1_COPY_DSTS.contains(&fmt)
}

fn is_webgl2_copy_dst(fmt: u32) -> bool {
    is_es3_unsized_tex_format(fmt)
        || format_info(fmt).is_some_and(|info| {
            !info.is_unsized && !matches!(info.class, ColorClass::Depth | ColorClass::DepthStencil)
        })
}

fn components_available(src: FormatInfo, dst: FormatInfo) -> bool {
    dst.sizes
        .iter()
        .zip(src.sizes)
        .all(|(&needed, available)| needed == 0 || available != 0)
}

fn copy_format_compatible(src: FormatInfo, dst: FormatInfo) -> bool {
    if !components_available(src, dst) {
        return false;
    }
    if dst.is_unsized {
        return matches!(
            src.class,
            ColorClass::Normalized | ColorClass::Srgb | ColorClass::Float
        );
    }
    if src.class != dst.class {
        return false;
    }
    dst.sizes
        .iter()
        .zip(src.sizes)
        .all(|(&needed, available)| needed == 0 || needed == available)
}

/// Shared copyTexImage2D validation: destination class, source info, and compatibility.
fn validate_copy_tex_image_format_with(
    dst_is_valid: fn(u32) -> bool,
    compatible: fn(FormatInfo, FormatInfo) -> bool,
    src: u32,
    dst: u32,
) -> Result<(), u32> {
    if !dst_is_valid(dst) {
        return Err(c::INVALID_ENUM);
    }
    let Some(src_info) = format_info(src) else {
        return Err(c::INVALID_OPERATION);
    };
    let dst_info = format_info(dst).ok_or(c::INVALID_ENUM)?;
    if !compatible(src_info, dst_info) {
        return Err(c::INVALID_OPERATION);
    }
    Ok(())
}

/// Validates copyTexImage2D destination compatibility against a source format.
pub(super) fn validate_copy_tex_image_format(
    api: GlApi,
    src_internal_fmt: u32,
    dst_internal_fmt: u32,
) -> Result<(), u32> {
    match api {
        GlApi::WebGl1 => validate_copy_tex_image_format_with(
            is_webgl1_copy_dst,
            components_available,
            src_internal_fmt,
            dst_internal_fmt,
        ),
        GlApi::WebGl2 => validate_copy_tex_image_format_with(
            is_webgl2_copy_dst,
            copy_format_compatible,
            src_internal_fmt,
            dst_internal_fmt,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::constants::*;

    /// Short names for the error codes the validation tables return.
    const ENUM: u32 = INVALID_ENUM;
    const OP: u32 = INVALID_OPERATION;
    const VAL: u32 = INVALID_VALUE;

    fn no_ext() -> EnabledExtensions {
        EnabledExtensions::default()
    }

    fn all_webgl1_ext() -> EnabledExtensions {
        EnabledExtensions {
            oes_texture_float: true,
            oes_texture_half_float: true,
            webgl_depth_texture: true,
            ext_srgb: true,
            ..EnabledExtensions::default()
        }
    }

    /// Shorthand for one WebGL 1 texImage2D format validation.
    fn w1(ext: &EnabledExtensions, internal: u32, format: u32, ty: u32) -> Result<(), u32> {
        validate_tex_image_format(GlApi::WebGl1, ext, internal, format, ty)
    }

    /// Shorthand for one WebGL 2 texImage2D format validation.
    fn w2(ext: &EnabledExtensions, internal: u32, format: u32, ty: u32) -> Result<(), u32> {
        validate_tex_image_format(GlApi::WebGl2, ext, internal, format, ty)
    }

    /// Shorthand for one WebGL 1 DOM texImage2D format validation.
    fn d1(ext: &EnabledExtensions, internal: u32, format: u32, ty: u32) -> Result<(), u32> {
        validate_dom_tex_image_format(GlApi::WebGl1, ext, internal, format, ty)
    }

    /// Shorthand for one WebGL 2 DOM texImage2D format validation.
    fn d2(ext: &EnabledExtensions, internal: u32, format: u32, ty: u32) -> Result<(), u32> {
        validate_dom_tex_image_format(GlApi::WebGl2, ext, internal, format, ty)
    }

    /// Shorthand for one copyTexImage2D format validation.
    fn cp(api: GlApi, src: u32, dst: u32) -> Result<(), u32> {
        validate_copy_tex_image_format(api, src, dst)
    }

    /// Shorthand for one color-renderability check.
    fn cr(api: GlApi, ext: &EnabledExtensions, fmt: u32, force: bool) -> bool {
        is_color_renderable_texture_format(api, ext, fmt, force)
    }

    /// GLES 3.0 table 3.2 format/type triples accepted by texImage*.
    #[rustfmt::skip]
    const ES3_VALID_COMBOS: &[(u32, u32, u32)] = &[
        (ALPHA, ALPHA, UNSIGNED_BYTE), (LUMINANCE, LUMINANCE, UNSIGNED_BYTE),
        (LUMINANCE_ALPHA, LUMINANCE_ALPHA, UNSIGNED_BYTE), (RGB, RGB, UNSIGNED_BYTE),
        (RGB, RGB, UNSIGNED_SHORT_5_6_5), (RGBA, RGBA, UNSIGNED_BYTE),
        (RGBA, RGBA, UNSIGNED_SHORT_4_4_4_4), (RGBA, RGBA, UNSIGNED_SHORT_5_5_5_1),
        (R8, RED, UNSIGNED_BYTE), (R8_SNORM, RED, BYTE), (RG8, RG, UNSIGNED_BYTE),
        (RG8_SNORM, RG, BYTE), (RGB8, RGB, UNSIGNED_BYTE), (RGB8_SNORM, RGB, BYTE),
        (RGB565, RGB, UNSIGNED_BYTE), (RGB565, RGB, UNSIGNED_SHORT_5_6_5),
        (RGBA4, RGBA, UNSIGNED_BYTE), (RGBA4, RGBA, UNSIGNED_SHORT_4_4_4_4),
        (RGB5_A1, RGBA, UNSIGNED_BYTE), (RGB5_A1, RGBA, UNSIGNED_SHORT_5_5_5_1),
        (RGB5_A1, RGBA, UNSIGNED_INT_2_10_10_10_REV), (RGBA8, RGBA, UNSIGNED_BYTE),
        (RGBA8_SNORM, RGBA, BYTE), (RGB10_A2, RGBA, UNSIGNED_INT_2_10_10_10_REV),
        (RGB10_A2UI, RGBA_INTEGER, UNSIGNED_INT_2_10_10_10_REV), (SRGB8, RGB, UNSIGNED_BYTE),
        (SRGB8_ALPHA8, RGBA, UNSIGNED_BYTE), (R16F, RED, HALF_FLOAT), (R16F, RED, FLOAT),
        (RG16F, RG, HALF_FLOAT), (RG16F, RG, FLOAT), (RGB16F, RGB, HALF_FLOAT),
        (RGB16F, RGB, FLOAT), (RGBA16F, RGBA, HALF_FLOAT), (RGBA16F, RGBA, FLOAT),
        (R32F, RED, FLOAT), (RG32F, RG, FLOAT), (RGB32F, RGB, FLOAT), (RGBA32F, RGBA, FLOAT),
        (R11F_G11F_B10F, RGB, UNSIGNED_INT_10F_11F_11F_REV), (R11F_G11F_B10F, RGB, HALF_FLOAT),
        (R11F_G11F_B10F, RGB, FLOAT), (RGB9_E5, RGB, UNSIGNED_INT_5_9_9_9_REV),
        (RGB9_E5, RGB, HALF_FLOAT), (RGB9_E5, RGB, FLOAT), (R8I, RED_INTEGER, BYTE),
        (R8UI, RED_INTEGER, UNSIGNED_BYTE), (R16I, RED_INTEGER, SHORT),
        (R16UI, RED_INTEGER, UNSIGNED_SHORT), (R32I, RED_INTEGER, INT),
        (R32UI, RED_INTEGER, UNSIGNED_INT), (RG8I, RG_INTEGER, BYTE),
        (RG8UI, RG_INTEGER, UNSIGNED_BYTE), (RG16I, RG_INTEGER, SHORT),
        (RG16UI, RG_INTEGER, UNSIGNED_SHORT), (RG32I, RG_INTEGER, INT),
        (RG32UI, RG_INTEGER, UNSIGNED_INT), (RGB8I, RGB_INTEGER, BYTE),
        (RGB8UI, RGB_INTEGER, UNSIGNED_BYTE), (RGB16I, RGB_INTEGER, SHORT),
        (RGB16UI, RGB_INTEGER, UNSIGNED_SHORT), (RGB32I, RGB_INTEGER, INT),
        (RGB32UI, RGB_INTEGER, UNSIGNED_INT), (RGBA8I, RGBA_INTEGER, BYTE),
        (RGBA8UI, RGBA_INTEGER, UNSIGNED_BYTE), (RGBA16I, RGBA_INTEGER, SHORT),
        (RGBA16UI, RGBA_INTEGER, UNSIGNED_SHORT), (RGBA32I, RGBA_INTEGER, INT),
        (RGBA32UI, RGBA_INTEGER, UNSIGNED_INT),
        (DEPTH_COMPONENT16, DEPTH_COMPONENT, UNSIGNED_SHORT),
        (DEPTH_COMPONENT16, DEPTH_COMPONENT, UNSIGNED_INT),
        (DEPTH_COMPONENT24, DEPTH_COMPONENT, UNSIGNED_INT),
        (DEPTH_COMPONENT32F, DEPTH_COMPONENT, FLOAT),
        (DEPTH24_STENCIL8, DEPTH_STENCIL, UNSIGNED_INT_24_8),
        (DEPTH32F_STENCIL8, DEPTH_STENCIL, FLOAT_32_UNSIGNED_INT_24_8_REV),
    ];

    /// ES 3.0 sized internal formats, the only formats texStorage* accepts.
    #[rustfmt::skip]
    const ES3_SIZED_FORMATS: &[u32] = &[
        R8, R8_SNORM, RG8, RG8_SNORM, RGB8, RGB8_SNORM, RGB565, RGBA4, RGB5_A1, RGBA8,
        RGBA8_SNORM, RGB10_A2, RGB10_A2UI, SRGB8, SRGB8_ALPHA8, R16F, RG16F, RGB16F, RGBA16F,
        R32F, RG32F, RGB32F, RGBA32F, R11F_G11F_B10F, RGB9_E5, R8I, R8UI, R16I, R16UI, R32I,
        R32UI, RG8I, RG8UI, RG16I, RG16UI, RG32I, RG32UI, RGB8I, RGB8UI, RGB16I, RGB16UI,
        RGB32I, RGB32UI, RGBA8I, RGBA8UI, RGBA16I, RGBA16UI, RGBA32I, RGBA32UI, DEPTH_COMPONENT16,
        DEPTH_COMPONENT24, DEPTH_COMPONENT32F, DEPTH24_STENCIL8, DEPTH32F_STENCIL8,
    ];

    /// WebGL 1 base format/type combos valid without extensions.
    #[rustfmt::skip]
    const WEBGL1_BASE_COMBOS: &[(u32, u32, u32)] = &[
        (ALPHA, ALPHA, UNSIGNED_BYTE), (LUMINANCE, LUMINANCE, UNSIGNED_BYTE),
        (LUMINANCE_ALPHA, LUMINANCE_ALPHA, UNSIGNED_BYTE), (RGB, RGB, UNSIGNED_BYTE),
        (RGB, RGB, UNSIGNED_SHORT_5_6_5), (RGBA, RGBA, UNSIGNED_BYTE),
        (RGBA, RGBA, UNSIGNED_SHORT_4_4_4_4), (RGBA, RGBA, UNSIGNED_SHORT_5_5_5_1),
    ];

    /// WebGL 1 combos enabled only by the depth, sRGB, and float extensions.
    #[rustfmt::skip]
    const WEBGL1_EXT_COMBOS: &[(u32, u32, u32)] = &[
        (DEPTH_COMPONENT, DEPTH_COMPONENT, UNSIGNED_SHORT),
        (DEPTH_COMPONENT, DEPTH_COMPONENT, UNSIGNED_INT),
        (DEPTH_STENCIL, DEPTH_STENCIL, UNSIGNED_INT_24_8),
        (SRGB_EXT, SRGB_EXT, UNSIGNED_BYTE), (SRGB_ALPHA_EXT, SRGB_ALPHA_EXT, UNSIGNED_BYTE),
    ];

    /// WebGL 2 combos whose format/type pair is invalid.
    #[rustfmt::skip]
    const WEBGL2_BAD_COMBOS: &[(u32, u32, u32)] = &[
        (RGBA, RGBA, FLOAT), (RGBA, RGBA, HALF_FLOAT), (RGBA, RGBA, BYTE),
        (LUMINANCE, LUMINANCE, FLOAT), (LUMINANCE_ALPHA, LUMINANCE_ALPHA, HALF_FLOAT),
        (RG8, RG, FLOAT), (RGBA, RGB, UNSIGNED_BYTE), (R8, RED, BYTE),
        (RGBA8, RGBA, FLOAT), (RGBA8, RGBA, UNSIGNED_SHORT_5_5_5_1), (R16F, RED, BYTE),
        (RGB565, RGB, BYTE), (RGB565, RGB, UNSIGNED_SHORT_4_4_4_4),
        (R32I, RED_INTEGER, UNSIGNED_INT), (R32UI, RED_INTEGER, INT),
        (DEPTH_COMPONENT24, DEPTH_COMPONENT, UNSIGNED_SHORT),
    ];

    /// Internal formats that are not accepted by texImage* in WebGL 2.
    #[rustfmt::skip]
    const WEBGL2_BAD_INTERNALS: &[u32] = &[
        RED, RG, RED_INTEGER, RG_INTEGER, RGB_INTEGER, RGBA_INTEGER, DEPTH_COMPONENT,
        DEPTH_STENCIL, STENCIL_INDEX8, 0x8054, SRGB_EXT, SRGB_ALPHA_EXT,
    ];

    /// Internal formats excluded from WebGL 2 DOM texImage2D uploads.
    #[rustfmt::skip]
    const DOM2_BAD_INTERNALS: &[u32] = &[
        RGB10_A2UI, R8_SNORM, RG8_SNORM, RGB8_SNORM, RGBA8_SNORM, R16I, R16UI, R32I, R32UI,
        RG8I, RG16I, RG16UI, RG32I, RG32UI, RGB8I, RGB16I, RGB16UI, RGB32I, RGB32UI, RGBA8I,
        RGBA16I, RGBA16UI, RGBA32I, RGBA32UI, DEPTH_COMPONENT16, DEPTH_COMPONENT24,
        DEPTH_COMPONENT32F, DEPTH24_STENCIL8, DEPTH32F_STENCIL8, STENCIL_INDEX8, 0x8054, RED, RG,
    ];

    /// Internal formats that are never color-renderable in WebGL 1.
    #[rustfmt::skip]
    const WEBGL1_NON_RENDERABLE: &[u32] = &[
        ALPHA, LUMINANCE, LUMINANCE_ALPHA, DEPTH_COMPONENT, DEPTH_STENCIL, SRGB_ALPHA_EXT,
        RGBA16F, RGB16F, RGBA32F, RGB32F, R8,
    ];

    /// Internal formats that are not color-renderable in WebGL 2 without extensions.
    #[rustfmt::skip]
    const WEBGL2_NON_RENDERABLE: &[u32] = &[
        ALPHA, LUMINANCE, LUMINANCE_ALPHA, SRGB8, RGB9_E5, R8_SNORM, RG8_SNORM, RGB8_SNORM,
        RGBA8_SNORM, RGB8I, RGB8UI, RGB16I, RGB16UI, RGB32I, RGB32UI, RGB16F, RGB32F, R16F,
        RG16F, RGBA16F, R32F, RG32F, RGBA32F, R11F_G11F_B10F, DEPTH_COMPONENT16, DEPTH_COMPONENT24,
        DEPTH_COMPONENT32F, DEPTH24_STENCIL8, DEPTH32F_STENCIL8, DEPTH_COMPONENT, DEPTH_STENCIL,
    ];

    /// Internal formats that are never color-renderable in WebGL 2, even when forced.
    #[rustfmt::skip]
    const WEBGL2_NEVER_RENDERABLE: &[u32] = &[
        ALPHA, LUMINANCE, LUMINANCE_ALPHA, SRGB8, RGB9_E5, R8_SNORM, RG8_SNORM, RGB8_SNORM,
        RGBA8_SNORM, RGB8I, RGB8UI, RGB16I, RGB16UI, RGB32I, RGB32UI, RGB16F, RGB32F,
        DEPTH_COMPONENT16, DEPTH_COMPONENT24, DEPTH_COMPONENT32F, DEPTH24_STENCIL8,
        DEPTH32F_STENCIL8, DEPTH_COMPONENT, DEPTH_STENCIL,
    ];

    /// copyTexImage2D source/destination pairs valid in WebGL 2.
    #[rustfmt::skip]
    const WEBGL2_COPY_OK: &[(u32, u32)] = &[
        (RGBA8, RGBA8), (RGBA8, RGB8), (RGBA8, RG8), (RGBA8, R8), (RGBA8, RGBA), (RGBA8, RGB),
        (RGBA8, LUMINANCE), (RGBA8, LUMINANCE_ALPHA), (RGBA8, ALPHA), (RGBA, RGBA8),
        (RGBA, RGB8), (RGBA, RGBA), (SRGB8_ALPHA8, SRGB8_ALPHA8), (SRGB8_ALPHA8, SRGB8),
        (RGBA16F, RGBA16F), (RGBA16F, RGB16F), (RGBA16F, RG16F), (RGBA16F, R16F),
        (RGBA32F, RGBA32F), (RGBA32F, RGB32F), (RGBA32F, RG32F), (RGBA32F, R32F),
        (RGBA16F, RGBA), (RGBA32I, RGBA32I), (RGBA32I, RGB32I), (RGBA32I, RG32I),
        (RGBA32I, R32I), (R32I, R32I), (RGBA32UI, RGBA32UI), (RGBA32UI, RGB32UI),
        (RGBA32UI, RG32UI), (RGBA32UI, R32UI), (R11F_G11F_B10F, R11F_G11F_B10F),
        (RGB9_E5, RGB9_E5), (RGB10_A2UI, RGB10_A2UI), (R8_SNORM, R8_SNORM), (RGB8, RGB),
        (RGB8, RGB8), (RG8, R8),
    ];

    /// copyTexImage2D source/destination pairs rejected in WebGL 2.
    #[rustfmt::skip]
    const WEBGL2_COPY_BAD: &[(u32, u32)] = &[
        (RGBA8, RGB565), (RGBA8, RGBA4), (RGBA8, RGB5_A1), (RGBA8, RGB10_A2),
        (RGBA8, RGBA8_SNORM), (RGBA8, R8_SNORM), (RGBA8, SRGB8_ALPHA8), (SRGB8_ALPHA8, RGBA8),
        (RGBA8, RGBA8I), (RGBA8, RGBA8UI), (RGBA8, RGBA16F), (RGBA8, RGBA32F), (RGB8, RGBA8),
        (RGB8, RGBA), (RG8, RGBA8), (R8, RG8), (RG16F, RGBA16F), (RGBA16F, RGBA32F),
        (RGBA32I, RGBA32UI), (RGBA32I, RGBA16I), (RGBA32I, RGBA8I), (R32I, RGBA32I),
        (RGBA32I, RGBA), (R8_SNORM, RGBA), (RGB10_A2UI, RGBA8UI), (RGBA8, SRGB8), (SRGB8, RGBA8),
        (R8_SNORM, LUMINANCE), (DEPTH_COMPONENT16, RGBA8),
    ];

    /// copyTexImage2D destinations rejected in WebGL 2.
    #[rustfmt::skip]
    const WEBGL2_COPY_BAD_DSTS: &[u32] = &[
        0x8054, DEPTH_COMPONENT, DEPTH_STENCIL, DEPTH_COMPONENT16, DEPTH_COMPONENT24,
        DEPTH_COMPONENT32F, DEPTH24_STENCIL8, DEPTH32F_STENCIL8, STENCIL_INDEX8, RED, RG,
        RED_INTEGER, RG_INTEGER, RGB_INTEGER, RGBA_INTEGER, SRGB_EXT, SRGB_ALPHA_EXT,
    ];

    /// copyTexImage2D destinations rejected in WebGL 1.
    #[rustfmt::skip]
    const WEBGL1_COPY_BAD_DSTS: &[u32] = &[
        0x8054, DEPTH_COMPONENT, DEPTH_STENCIL, DEPTH_COMPONENT16, DEPTH24_STENCIL8,
        SRGB8_ALPHA8, R8, RGB565, RED, RG, STENCIL_INDEX8,
    ];

    #[test]
    fn webgl1_tex_image_validates_base_formats_and_types() {
        let ext = no_ext();
        for &(internal, format, ty) in WEBGL1_BASE_COMBOS {
            assert_eq!(w1(&ext, internal, format, ty), Ok(()), "{internal:#x}");
        }
        assert_eq!(w1(&ext, RGBA, RGB, UNSIGNED_BYTE), Err(OP));
        assert_eq!(w1(&ext, RED, RED, UNSIGNED_BYTE), Err(ENUM));
        assert_eq!(w1(&ext, RGBA, RED, UNSIGNED_BYTE), Err(ENUM));
        assert_eq!(w1(&ext, RGBA, RGBA, SHORT), Err(ENUM));
        assert_eq!(w1(&ext, ALPHA, ALPHA, UNSIGNED_SHORT_4_4_4_4), Err(OP));
        for ty in [UNSIGNED_SHORT_4_4_4_4, UNSIGNED_SHORT_5_5_5_1] {
            assert_eq!(w1(&ext, RGB, RGB, ty), Err(OP), "{ty:#x}");
        }
        assert_eq!(w1(&ext, RGB, RGB, UNSIGNED_INT_2_10_10_10_REV), Err(ENUM));
        assert_eq!(w1(&ext, RGBA, RGBA, UNSIGNED_SHORT_5_6_5), Err(OP));
        assert_eq!(w1(&ext, RGBA, RGBA, UNSIGNED_INT_2_10_10_10_REV), Err(ENUM));
    }

    #[test]
    fn webgl1_tex_image_gates_extensions() {
        let none = no_ext();
        let all = all_webgl1_ext();
        for &(internal, format, ty) in WEBGL1_EXT_COMBOS {
            assert_eq!(w1(&all, internal, format, ty), Ok(()), "{internal:#x}");
            assert_eq!(w1(&none, internal, format, ty), Err(ENUM), "{internal:#x}");
        }
        let srgb = EnabledExtensions {
            ext_srgb: true,
            ..no_ext()
        };
        assert_eq!(w1(&srgb, RGB, RGB, UNSIGNED_BYTE), Ok(()));
        assert_eq!(
            w1(&srgb, DEPTH_COMPONENT, DEPTH_COMPONENT, UNSIGNED_INT),
            Err(ENUM)
        );
        for format in [ALPHA, LUMINANCE, LUMINANCE_ALPHA, RGB, RGBA] {
            for ty in [FLOAT, HALF_FLOAT_OES] {
                assert_eq!(w1(&all, format, format, ty), Ok(()), "{ty:#x}");
                assert_eq!(w1(&none, format, format, ty), Err(ENUM), "{ty:#x}");
            }
        }
        let float = EnabledExtensions {
            oes_texture_float: true,
            ..no_ext()
        };
        assert_eq!(w1(&float, RGBA, RGBA, FLOAT), Ok(()));
        assert_eq!(w1(&float, RGBA, RGBA, HALF_FLOAT_OES), Err(ENUM));
        let half = EnabledExtensions {
            oes_texture_half_float: true,
            ..no_ext()
        };
        assert_eq!(w1(&half, RGBA, RGBA, FLOAT), Err(ENUM));
        assert_eq!(w1(&half, RGBA, RGBA, HALF_FLOAT_OES), Ok(()));
        assert_eq!(w1(&all, SRGB_EXT, SRGB_EXT, FLOAT), Err(OP));
        assert_eq!(
            w1(&all, DEPTH_COMPONENT, DEPTH_COMPONENT, UNSIGNED_INT_24_8),
            Err(OP)
        );
        assert_eq!(
            w1(&all, DEPTH_STENCIL, DEPTH_STENCIL, UNSIGNED_INT),
            Err(OP)
        );
        assert_eq!(w1(&all, DEPTH_COMPONENT, DEPTH_COMPONENT, FLOAT), Err(OP));
        assert_eq!(w1(&all, RGB, RGB, UNSIGNED_INT), Err(OP));
        assert_eq!(w1(&all, RGBA, RGBA, HALF_FLOAT), Err(ENUM));
        assert_eq!(w1(&all, RGB565, RGB565, UNSIGNED_BYTE), Err(ENUM));
    }

    #[test]
    fn webgl2_tex_image_accepts_table_3_2_triples() {
        let ext = no_ext();
        for &(internal, format, ty) in ES3_VALID_COMBOS {
            assert_eq!(w2(&ext, internal, format, ty), Ok(()), "{internal:#x}");
        }
    }

    #[test]
    fn webgl2_tex_image_rejects_invalid_combinations() {
        let ext = no_ext();
        for &(internal, format, ty) in WEBGL2_BAD_COMBOS {
            let got = w2(&ext, internal, format, ty);
            assert_eq!(got, Err(OP), "{internal:#x}/{format:#x}/{ty:#x}");
        }
    }

    #[test]
    fn webgl2_tex_image_rejects_unknown_enums() {
        let ext = no_ext();
        for &internal in WEBGL2_BAD_INTERNALS {
            let got = w2(&ext, internal, RGBA, UNSIGNED_BYTE);
            assert_eq!(got, Err(VAL), "{internal:#x}");
        }
        for format in [0x1234, SRGB_EXT, SRGB8_ALPHA8, DOUBLE] {
            let got = w2(&ext, RGBA8, format, UNSIGNED_BYTE);
            assert_eq!(got, Err(ENUM), "{format:#x}");
        }
        for ty in [DOUBLE, HALF_FLOAT_OES, INT_2_10_10_10_REV, 0x1234] {
            let got = w2(&ext, RGBA8, RGBA, ty);
            assert_eq!(got, Err(ENUM), "{ty:#x}");
        }
        assert_eq!(w2(&ext, RGBA8, RED_INTEGER, UNSIGNED_BYTE), Err(OP));
    }

    #[test]
    fn dom_tex_image_validates_webgl1() {
        let all = all_webgl1_ext();
        assert_eq!(d1(&all, RGBA, RGBA, UNSIGNED_BYTE), Ok(()));
        assert_eq!(d1(&all, RGBA, RGB, UNSIGNED_BYTE), Err(OP));
        assert_eq!(
            d1(&all, DEPTH_COMPONENT, DEPTH_COMPONENT, UNSIGNED_INT),
            Err(OP)
        );
        assert_eq!(
            d1(&all, DEPTH_STENCIL, DEPTH_STENCIL, UNSIGNED_INT_24_8),
            Err(OP)
        );
        assert_eq!(
            d1(&no_ext(), DEPTH_COMPONENT, DEPTH_COMPONENT, UNSIGNED_INT),
            Err(ENUM)
        );
        assert_eq!(d1(&all, RED, RED, UNSIGNED_BYTE), Err(ENUM));
    }

    #[test]
    fn dom_tex_image_validates_webgl2_table() {
        let ext = no_ext();
        let mut seen = [false; 64];
        for &(internal, format, ty) in ES3_VALID_COMBOS {
            let expected = if WEBGL2_DOM_INTERNAL_FORMATS.contains(&internal) {
                Ok(())
            } else {
                Err(ENUM)
            };
            let got = d2(&ext, internal, format, ty);
            assert_eq!(got, expected, "{internal:#x}");
            if let Some(index) = WEBGL2_DOM_INTERNAL_FORMATS
                .iter()
                .position(|f| *f == internal)
            {
                seen[index] = true;
            }
        }
        for (index, &fmt) in WEBGL2_DOM_INTERNAL_FORMATS.iter().enumerate() {
            assert!(seen[index], "dom format {fmt:#x} had no valid combo");
        }
    }

    #[test]
    fn dom_tex_image_rejects_bad_webgl2_args() {
        let ext = no_ext();
        for &internal in DOM2_BAD_INTERNALS {
            let got = d2(&ext, internal, RGBA, UNSIGNED_BYTE);
            assert_eq!(got, Err(ENUM), "{internal:#x}");
        }
        for &(internal, format, ty) in &[
            (RG8, RG, FLOAT),
            (RGBA8, RGBA, FLOAT),
            (RGBA8, RGB, UNSIGNED_BYTE),
            (RGB8, RGB, UNSIGNED_SHORT_5_6_5),
            (RGB, RGB, FLOAT),
        ] {
            let got = d2(&ext, internal, format, ty);
            assert_eq!(got, Err(OP), "{internal:#x}/{format:#x}");
        }
        assert_eq!(d2(&ext, RGBA16F, RGBA, HALF_FLOAT_OES), Err(ENUM));
        assert_eq!(d2(&ext, RGBA8, RED, UNSIGNED_BYTE), Err(OP));
        assert_eq!(d2(&ext, RGBA8, RGBA, DOUBLE), Err(ENUM));
    }

    #[test]
    fn tex_storage_format_accepts_only_sized_formats() {
        for &fmt in ES3_SIZED_FORMATS {
            assert!(is_valid_tex_storage_internal_format(fmt), "sized {fmt:#x}");
            let listed = ES3_VALID_COMBOS.iter().any(|&(i, _, _)| i == fmt);
            assert!(listed, "missing table combo for {fmt:#x}");
        }
        for &fmt in ES3_UNSIZED_FORMATS {
            assert!(
                !is_valid_tex_storage_internal_format(fmt),
                "unsized {fmt:#x}"
            );
            let listed = ES3_VALID_COMBOS.iter().any(|&(i, _, _)| i == fmt);
            assert!(listed, "missing table combo for unsized {fmt:#x}");
        }
        for &fmt in WEBGL2_BAD_INTERNALS {
            assert!(!is_valid_tex_storage_internal_format(fmt), "bad {fmt:#x}");
        }
    }

    #[test]
    fn color_renderability_webgl1() {
        let none = no_ext();
        for fmt in [RGBA, RGB, RGBA4, RGB5_A1, RGB565] {
            assert!(cr(GlApi::WebGl1, &none, fmt, false), "{fmt:#x}");
        }
        for &fmt in WEBGL1_NON_RENDERABLE {
            assert!(!cr(GlApi::WebGl1, &none, fmt, false), "{fmt:#x}");
        }
        let srgb = EnabledExtensions {
            ext_srgb: true,
            ..no_ext()
        };
        assert!(cr(GlApi::WebGl1, &srgb, SRGB_ALPHA_EXT, false));
        assert!(!cr(GlApi::WebGl1, &srgb, SRGB_EXT, false));
        let half = EnabledExtensions {
            ext_color_buffer_half_float: true,
            ..no_ext()
        };
        assert!(cr(GlApi::WebGl1, &half, RGBA16F, false));
        assert!(cr(GlApi::WebGl1, &half, RGB16F, false));
        assert!(!cr(GlApi::WebGl1, &half, RGBA32F, false));
        let float_tex = EnabledExtensions {
            oes_texture_half_float: true,
            oes_texture_float: true,
            ..no_ext()
        };
        for fmt in [RGBA16F, RGB16F, RGBA32F, RGB32F] {
            assert!(!cr(GlApi::WebGl1, &float_tex, fmt, false), "{fmt:#x}");
        }
        let float_render = EnabledExtensions {
            ext_color_buffer_float: true,
            ..no_ext()
        };
        for fmt in [RGBA32F, RGB32F] {
            assert!(cr(GlApi::WebGl1, &float_render, fmt, false), "{fmt:#x}");
        }
        for fmt in [RGBA16F, RGB16F, RGBA32F, RGB32F] {
            assert!(cr(GlApi::WebGl1, &none, fmt, true), "{fmt:#x}");
        }
        assert!(!cr(GlApi::WebGl1, &none, ALPHA, true));
        assert!(!cr(GlApi::WebGl1, &none, DEPTH_COMPONENT, true));
    }

    #[test]
    fn color_renderability_webgl2() {
        let none = no_ext();
        for &fmt in WEBGL2_RENDERABLE {
            assert!(cr(GlApi::WebGl2, &none, fmt, false), "renderable {fmt:#x}");
        }
        for &fmt in WEBGL2_NON_RENDERABLE {
            assert!(!cr(GlApi::WebGl2, &none, fmt, false), "plain {fmt:#x}");
        }
        for &fmt in WEBGL2_NEVER_RENDERABLE {
            assert!(!cr(GlApi::WebGl2, &none, fmt, true), "forced {fmt:#x}");
        }
        let half = EnabledExtensions {
            ext_color_buffer_half_float: true,
            ..no_ext()
        };
        for fmt in [R16F, RG16F, RGBA16F] {
            assert!(cr(GlApi::WebGl2, &half, fmt, false), "{fmt:#x}");
        }
        for fmt in [R32F, RG32F, RGBA32F, R11F_G11F_B10F, RGB16F, RGB32F] {
            assert!(!cr(GlApi::WebGl2, &half, fmt, false), "{fmt:#x}");
        }
        let float = EnabledExtensions {
            ext_color_buffer_float: true,
            ..no_ext()
        };
        for fmt in [R16F, RG16F, RGBA16F, R32F, RG32F, RGBA32F, R11F_G11F_B10F] {
            assert!(cr(GlApi::WebGl2, &float, fmt, false), "{fmt:#x}");
            assert!(cr(GlApi::WebGl2, &none, fmt, true), "{fmt:#x}");
        }
        for fmt in [RGB16F, RGB32F, RGB9_E5, SRGB8, R8_SNORM] {
            assert!(!cr(GlApi::WebGl2, &float, fmt, false), "{fmt:#x}");
        }
    }

    #[test]
    fn copy_tex_image_webgl1_components() {
        for dst in [
            ALPHA,
            LUMINANCE,
            LUMINANCE_ALPHA,
            RGB,
            RGBA,
            SRGB_EXT,
            SRGB_ALPHA_EXT,
        ] {
            for src in [RGBA, RGBA8] {
                let got = cp(GlApi::WebGl1, src, dst);
                assert_eq!(got, Ok(()), "{src:#x}/{dst:#x}");
            }
        }
        for src in [RGB, RGB565, RGB8, R8, RG8] {
            for dst in [RGBA, ALPHA, LUMINANCE_ALPHA, SRGB_ALPHA_EXT] {
                let got = cp(GlApi::WebGl1, src, dst);
                assert_eq!(got, Err(OP), "{src:#x}/{dst:#x}");
            }
        }
        for &(src, dst) in &[
            (RGB, RGB),
            (RGB, LUMINANCE),
            (RGB, SRGB_EXT),
            (ALPHA, ALPHA),
            (LUMINANCE, LUMINANCE),
            (R8, LUMINANCE),
        ] {
            let got = cp(GlApi::WebGl1, src, dst);
            assert_eq!(got, Ok(()), "{src:#x}/{dst:#x}");
        }
        for &(src, dst) in &[(ALPHA, RGB), (ALPHA, LUMINANCE_ALPHA), (LUMINANCE, RGB)] {
            let got = cp(GlApi::WebGl1, src, dst);
            assert_eq!(got, Err(OP), "{src:#x}/{dst:#x}");
        }
        let got = cp(GlApi::WebGl1, LUMINANCE, ALPHA);
        assert_eq!(got, Err(OP), "luminance into alpha");
    }

    #[test]
    fn copy_tex_image_webgl1_invalid_dst_and_src() {
        for &dst in WEBGL1_COPY_BAD_DSTS {
            let got = cp(GlApi::WebGl1, RGBA, dst);
            assert_eq!(got, Err(ENUM), "dst {dst:#x}");
        }
        assert_eq!(cp(GlApi::WebGl1, 0x1234, RGBA), Err(OP));
        assert_eq!(cp(GlApi::WebGl1, DEPTH_COMPONENT16, RGBA), Err(OP));
    }

    #[test]
    fn copy_tex_image_webgl2_table_3_16() {
        for &(src, dst) in WEBGL2_COPY_OK {
            let got = cp(GlApi::WebGl2, src, dst);
            assert_eq!(got, Ok(()), "{src:#x}/{dst:#x}");
        }
    }

    #[test]
    fn copy_tex_image_webgl2_rejects_mismatches() {
        for &(src, dst) in WEBGL2_COPY_BAD {
            let got = cp(GlApi::WebGl2, src, dst);
            assert_eq!(got, Err(OP), "{src:#x}/{dst:#x}");
        }
        assert_eq!(cp(GlApi::WebGl2, 0x1234, RGBA8), Err(OP));
    }

    #[test]
    fn copy_tex_image_webgl2_invalid_dst() {
        for &dst in WEBGL2_COPY_BAD_DSTS {
            let got = cp(GlApi::WebGl2, RGBA8, dst);
            assert_eq!(got, Err(ENUM), "dst {dst:#x}");
        }
    }
}
