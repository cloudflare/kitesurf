// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Texture and framebuffer format validation tables for WebGL 1 and WebGL 2.

use super::prelude::*;

/// Component type class shared by the `CopyTexImage2D` compatibility rules.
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

const fn sized_info(sizes: [u8; 4], class: ColorClass) -> FormatInfo {
    FormatInfo {
        sizes,
        class,
        is_unsized: false,
    }
}

const fn unsized_info(sizes: [u8; 4], class: ColorClass) -> FormatInfo {
    FormatInfo {
        sizes,
        class,
        is_unsized: true,
    }
}

/// Returns the component layout and class of an internal format.
fn format_info(fmt: u32) -> Option<FormatInfo> {
    use ColorClass::*;
    let info = match fmt {
        constants::ALPHA => unsized_info([0, 0, 0, 8], Normalized),
        constants::LUMINANCE => unsized_info([8, 0, 0, 0], Normalized),
        constants::LUMINANCE_ALPHA => unsized_info([8, 0, 0, 8], Normalized),
        constants::RGB => unsized_info([8, 8, 8, 0], Normalized),
        constants::RGBA => unsized_info([8, 8, 8, 8], Normalized),
        constants::SRGB_EXT => unsized_info([8, 8, 8, 0], Srgb),
        constants::SRGB_ALPHA_EXT => unsized_info([8, 8, 8, 8], Srgb),
        constants::DEPTH_COMPONENT => unsized_info([0, 0, 0, 0], Depth),
        constants::DEPTH_STENCIL => unsized_info([0, 0, 0, 0], DepthStencil),
        constants::R8 => sized_info([8, 0, 0, 0], Normalized),
        constants::R8_SNORM => sized_info([8, 0, 0, 0], SignedNormalized),
        constants::RG8 => sized_info([8, 8, 0, 0], Normalized),
        constants::RG8_SNORM => sized_info([8, 8, 0, 0], SignedNormalized),
        constants::RGB8 => sized_info([8, 8, 8, 0], Normalized),
        constants::RGB8_SNORM => sized_info([8, 8, 8, 0], SignedNormalized),
        constants::RGB565 => sized_info([5, 6, 5, 0], Normalized),
        constants::RGBA4 => sized_info([4, 4, 4, 4], Normalized),
        constants::RGB5_A1 => sized_info([5, 5, 5, 1], Normalized),
        constants::RGBA8 => sized_info([8, 8, 8, 8], Normalized),
        constants::RGBA8_SNORM => sized_info([8, 8, 8, 8], SignedNormalized),
        constants::RGB10_A2 => sized_info([10, 10, 10, 2], Normalized),
        constants::RGB10_A2UI => sized_info([10, 10, 10, 2], UnsignedInteger),
        constants::SRGB8 => sized_info([8, 8, 8, 0], Srgb),
        constants::SRGB8_ALPHA8 => sized_info([8, 8, 8, 8], Srgb),
        constants::R16F => sized_info([16, 0, 0, 0], Float),
        constants::RG16F => sized_info([16, 16, 0, 0], Float),
        constants::RGB16F => sized_info([16, 16, 16, 0], Float),
        constants::RGBA16F => sized_info([16, 16, 16, 16], Float),
        constants::R32F => sized_info([32, 0, 0, 0], Float),
        constants::RG32F => sized_info([32, 32, 0, 0], Float),
        constants::RGB32F => sized_info([32, 32, 32, 0], Float),
        constants::RGBA32F => sized_info([32, 32, 32, 32], Float),
        constants::R11F_G11F_B10F => sized_info([11, 11, 10, 0], Float),
        constants::RGB9_E5 => sized_info([9, 9, 9, 0], Float),
        constants::R8I => sized_info([8, 0, 0, 0], SignedInteger),
        constants::R8UI => sized_info([8, 0, 0, 0], UnsignedInteger),
        constants::R16I => sized_info([16, 0, 0, 0], SignedInteger),
        constants::R16UI => sized_info([16, 0, 0, 0], UnsignedInteger),
        constants::R32I => sized_info([32, 0, 0, 0], SignedInteger),
        constants::R32UI => sized_info([32, 0, 0, 0], UnsignedInteger),
        constants::RG8I => sized_info([8, 8, 0, 0], SignedInteger),
        constants::RG8UI => sized_info([8, 8, 0, 0], UnsignedInteger),
        constants::RG16I => sized_info([16, 16, 0, 0], SignedInteger),
        constants::RG16UI => sized_info([16, 16, 0, 0], UnsignedInteger),
        constants::RG32I => sized_info([32, 32, 0, 0], SignedInteger),
        constants::RG32UI => sized_info([32, 32, 0, 0], UnsignedInteger),
        constants::RGB8I => sized_info([8, 8, 8, 0], SignedInteger),
        constants::RGB8UI => sized_info([8, 8, 8, 0], UnsignedInteger),
        constants::RGB16I => sized_info([16, 16, 16, 0], SignedInteger),
        constants::RGB16UI => sized_info([16, 16, 16, 0], UnsignedInteger),
        constants::RGB32I => sized_info([32, 32, 32, 0], SignedInteger),
        constants::RGB32UI => sized_info([32, 32, 32, 0], UnsignedInteger),
        constants::RGBA8I => sized_info([8, 8, 8, 8], SignedInteger),
        constants::RGBA8UI => sized_info([8, 8, 8, 8], UnsignedInteger),
        constants::RGBA16I => sized_info([16, 16, 16, 16], SignedInteger),
        constants::RGBA16UI => sized_info([16, 16, 16, 16], UnsignedInteger),
        constants::RGBA32I => sized_info([32, 32, 32, 32], SignedInteger),
        constants::RGBA32UI => sized_info([32, 32, 32, 32], UnsignedInteger),
        constants::DEPTH_COMPONENT16
        | constants::DEPTH_COMPONENT24
        | constants::DEPTH_COMPONENT32F => sized_info([0, 0, 0, 0], Depth),
        constants::DEPTH24_STENCIL8 | constants::DEPTH32F_STENCIL8 => {
            sized_info([0, 0, 0, 0], DepthStencil)
        }
        _ => return None,
    };
    Some(info)
}

/// Component class of a color internal format for `blitFramebuffer` compatibility checks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum InternalFormatClass {
    SignedInt,
    UnsignedInt,
    FloatOrNorm,
}

/// `blitFramebuffer` class of a color internal format; unknown formats read as normalized.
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

/// `FRAMEBUFFER_ATTACHMENT_COMPONENT_TYPE` value for one internal format.
pub(super) fn gl_internal_format_component_type(fmt: u32) -> Option<u32> {
    const SIGNED_NORMALIZED: u32 = 0x8F9C;
    let class = format_info(fmt)?.class;
    Some(match class {
        ColorClass::Normalized | ColorClass::Srgb => constants::UNSIGNED_NORMALIZED,
        ColorClass::SignedNormalized => SIGNED_NORMALIZED,
        ColorClass::Float => constants::FLOAT,
        ColorClass::SignedInteger => constants::INT,
        ColorClass::UnsignedInteger => constants::UNSIGNED_INT,
        ColorClass::Depth | ColorClass::DepthStencil => constants::UNSIGNED_NORMALIZED,
    })
}

/// True for the client format enums `glReadPixels` accepts in WebGL 1 and 2.
pub(super) fn is_valid_read_pixel_format(format: u32) -> bool {
    matches!(
        format,
        constants::ALPHA
            | constants::RED
            | constants::RG
            | constants::RGB
            | constants::RGBA
            | constants::RED_INTEGER
            | constants::RG_INTEGER
            | constants::RGB_INTEGER
            | constants::RGBA_INTEGER
    )
}

/// True when a `glReadPixels` format selects integer channels.
pub(super) fn read_pixel_format_is_integer(format: u32) -> bool {
    matches!(
        format,
        constants::RED_INTEGER
            | constants::RG_INTEGER
            | constants::RGB_INTEGER
            | constants::RGBA_INTEGER
    )
}

/// True for the client type enums `glReadPixels` accepts as valid GL enums.
pub(super) fn is_valid_read_pixel_type(ty: u32) -> bool {
    matches!(
        ty,
        constants::UNSIGNED_BYTE
            | constants::BYTE
            | constants::UNSIGNED_SHORT
            | constants::SHORT
            | constants::UNSIGNED_INT
            | constants::INT
            | constants::HALF_FLOAT
            | constants::HALF_FLOAT_OES
            | constants::FLOAT
            | constants::UNSIGNED_SHORT_5_6_5
            | constants::UNSIGNED_SHORT_4_4_4_4
            | constants::UNSIGNED_SHORT_5_5_5_1
            | constants::UNSIGNED_INT_2_10_10_10_REV
            | constants::UNSIGNED_INT_10F_11F_11F_REV
            | constants::UNSIGNED_INT_5_9_9_9_REV
    )
}

fn is_webgl1_base_or_ext_format(format: u32, ext: &EnabledExtensions) -> bool {
    match format {
        constants::ALPHA
        | constants::LUMINANCE
        | constants::LUMINANCE_ALPHA
        | constants::RGB
        | constants::RGBA => true,
        constants::DEPTH_COMPONENT | constants::DEPTH_STENCIL => ext.webgl_depth_texture,
        constants::SRGB_EXT | constants::SRGB_ALPHA_EXT => ext.ext_srgb,
        _ => false,
    }
}

fn is_webgl1_type(ty: u32, ext: &EnabledExtensions) -> bool {
    matches!(
        ty,
        constants::UNSIGNED_BYTE
            | constants::UNSIGNED_SHORT_5_6_5
            | constants::UNSIGNED_SHORT_4_4_4_4
            | constants::UNSIGNED_SHORT_5_5_5_1
    ) || (matches!(
        ty,
        constants::UNSIGNED_SHORT | constants::UNSIGNED_INT | constants::UNSIGNED_INT_24_8
    ) && ext.webgl_depth_texture)
        || (ty == constants::FLOAT && ext.oes_texture_float)
        || (ty == constants::HALF_FLOAT_OES && ext.oes_texture_half_float)
}

fn is_webgl1_format_type_pair(format: u32, ty: u32, ext: &EnabledExtensions) -> bool {
    let float_ty = (ty == constants::FLOAT && ext.oes_texture_float)
        || (ty == constants::HALF_FLOAT_OES && ext.oes_texture_half_float);
    match format {
        constants::ALPHA | constants::LUMINANCE | constants::LUMINANCE_ALPHA => {
            ty == constants::UNSIGNED_BYTE || float_ty
        }
        constants::RGB => {
            matches!(
                ty,
                constants::UNSIGNED_BYTE | constants::UNSIGNED_SHORT_5_6_5
            ) || float_ty
        }
        constants::RGBA => {
            matches!(
                ty,
                constants::UNSIGNED_BYTE
                    | constants::UNSIGNED_SHORT_4_4_4_4
                    | constants::UNSIGNED_SHORT_5_5_5_1
            ) || float_ty
        }
        constants::SRGB_EXT | constants::SRGB_ALPHA_EXT => ty == constants::UNSIGNED_BYTE,
        constants::DEPTH_COMPONENT => {
            matches!(ty, constants::UNSIGNED_SHORT | constants::UNSIGNED_INT)
        }
        constants::DEPTH_STENCIL => ty == constants::UNSIGNED_INT_24_8,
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
        return Err(constants::INVALID_ENUM);
    }
    if !is_webgl1_type(ty, ext) {
        return Err(constants::INVALID_ENUM);
    }
    if internal_fmt != format {
        return Err(constants::INVALID_OPERATION);
    }
    if !is_webgl1_format_type_pair(format, ty, ext) {
        return Err(constants::INVALID_OPERATION);
    }
    Ok(())
}

fn is_es3_unsized_tex_format(fmt: u32) -> bool {
    matches!(
        fmt,
        constants::ALPHA
            | constants::LUMINANCE
            | constants::LUMINANCE_ALPHA
            | constants::RGB
            | constants::RGBA
    )
}

fn is_es3_sized_internal_format(fmt: u32) -> bool {
    format_info(fmt).is_some_and(|info| !info.is_unsized)
}

fn is_es3_internal_format(fmt: u32) -> bool {
    is_es3_unsized_tex_format(fmt) || is_es3_sized_internal_format(fmt)
}

fn is_es3_format(format: u32) -> bool {
    matches!(
        format,
        constants::ALPHA
            | constants::LUMINANCE
            | constants::LUMINANCE_ALPHA
            | constants::RGB
            | constants::RGBA
            | constants::RED
            | constants::RG
            | constants::RED_INTEGER
            | constants::RG_INTEGER
            | constants::RGB_INTEGER
            | constants::RGBA_INTEGER
            | constants::DEPTH_COMPONENT
            | constants::DEPTH_STENCIL
    )
}

fn is_es3_type(ty: u32) -> bool {
    matches!(
        ty,
        constants::BYTE
            | constants::UNSIGNED_BYTE
            | constants::SHORT
            | constants::UNSIGNED_SHORT
            | constants::INT
            | constants::UNSIGNED_INT
            | constants::FLOAT
            | constants::HALF_FLOAT
            | constants::UNSIGNED_SHORT_4_4_4_4
            | constants::UNSIGNED_SHORT_5_5_5_1
            | constants::UNSIGNED_SHORT_5_6_5
            | constants::UNSIGNED_INT_2_10_10_10_REV
            | constants::UNSIGNED_INT_24_8
            | constants::UNSIGNED_INT_10F_11F_11F_REV
            | constants::UNSIGNED_INT_5_9_9_9_REV
            | constants::FLOAT_32_UNSIGNED_INT_24_8_REV
    )
}

fn allows(format: u32, ty: u32, expected_format: u32, types: &[u32]) -> bool {
    format == expected_format && types.contains(&ty)
}

fn is_es3_format_type_pair(internal_fmt: u32, format: u32, ty: u32) -> bool {
    match internal_fmt {
        constants::ALPHA => allows(format, ty, constants::ALPHA, &[constants::UNSIGNED_BYTE]),
        constants::LUMINANCE => allows(
            format,
            ty,
            constants::LUMINANCE,
            &[constants::UNSIGNED_BYTE],
        ),
        constants::LUMINANCE_ALPHA => allows(
            format,
            ty,
            constants::LUMINANCE_ALPHA,
            &[constants::UNSIGNED_BYTE],
        ),
        constants::RGB => allows(
            format,
            ty,
            constants::RGB,
            &[constants::UNSIGNED_BYTE, constants::UNSIGNED_SHORT_5_6_5],
        ),
        constants::RGBA => allows(
            format,
            ty,
            constants::RGBA,
            &[
                constants::UNSIGNED_BYTE,
                constants::UNSIGNED_SHORT_4_4_4_4,
                constants::UNSIGNED_SHORT_5_5_5_1,
            ],
        ),
        constants::R8 => allows(format, ty, constants::RED, &[constants::UNSIGNED_BYTE]),
        constants::R8_SNORM => allows(format, ty, constants::RED, &[constants::BYTE]),
        constants::RG8 => allows(format, ty, constants::RG, &[constants::UNSIGNED_BYTE]),
        constants::RG8_SNORM => allows(format, ty, constants::RG, &[constants::BYTE]),
        constants::RGB8 => allows(format, ty, constants::RGB, &[constants::UNSIGNED_BYTE]),
        constants::RGB8_SNORM => allows(format, ty, constants::RGB, &[constants::BYTE]),
        constants::RGB565 => allows(
            format,
            ty,
            constants::RGB,
            &[constants::UNSIGNED_BYTE, constants::UNSIGNED_SHORT_5_6_5],
        ),
        constants::RGBA4 => allows(
            format,
            ty,
            constants::RGBA,
            &[constants::UNSIGNED_BYTE, constants::UNSIGNED_SHORT_4_4_4_4],
        ),
        constants::RGB5_A1 => allows(
            format,
            ty,
            constants::RGBA,
            &[
                constants::UNSIGNED_BYTE,
                constants::UNSIGNED_SHORT_5_5_5_1,
                constants::UNSIGNED_INT_2_10_10_10_REV,
            ],
        ),
        constants::RGBA8 => allows(format, ty, constants::RGBA, &[constants::UNSIGNED_BYTE]),
        constants::RGBA8_SNORM => allows(format, ty, constants::RGBA, &[constants::BYTE]),
        constants::RGB10_A2 => allows(
            format,
            ty,
            constants::RGBA,
            &[constants::UNSIGNED_INT_2_10_10_10_REV],
        ),
        constants::RGB10_A2UI => allows(
            format,
            ty,
            constants::RGBA_INTEGER,
            &[constants::UNSIGNED_INT_2_10_10_10_REV],
        ),
        constants::SRGB8 => allows(format, ty, constants::RGB, &[constants::UNSIGNED_BYTE]),
        constants::SRGB8_ALPHA8 => allows(format, ty, constants::RGBA, &[constants::UNSIGNED_BYTE]),
        constants::R16F => allows(
            format,
            ty,
            constants::RED,
            &[constants::HALF_FLOAT, constants::FLOAT],
        ),
        constants::RG16F => allows(
            format,
            ty,
            constants::RG,
            &[constants::HALF_FLOAT, constants::FLOAT],
        ),
        constants::RGB16F => allows(
            format,
            ty,
            constants::RGB,
            &[constants::HALF_FLOAT, constants::FLOAT],
        ),
        constants::RGBA16F => allows(
            format,
            ty,
            constants::RGBA,
            &[constants::HALF_FLOAT, constants::FLOAT],
        ),
        constants::R32F => allows(format, ty, constants::RED, &[constants::FLOAT]),
        constants::RG32F => allows(format, ty, constants::RG, &[constants::FLOAT]),
        constants::RGB32F => allows(format, ty, constants::RGB, &[constants::FLOAT]),
        constants::RGBA32F => allows(format, ty, constants::RGBA, &[constants::FLOAT]),
        constants::R11F_G11F_B10F => allows(
            format,
            ty,
            constants::RGB,
            &[
                constants::UNSIGNED_INT_10F_11F_11F_REV,
                constants::HALF_FLOAT,
                constants::FLOAT,
            ],
        ),
        constants::RGB9_E5 => allows(
            format,
            ty,
            constants::RGB,
            &[
                constants::UNSIGNED_INT_5_9_9_9_REV,
                constants::HALF_FLOAT,
                constants::FLOAT,
            ],
        ),
        constants::R8I => allows(format, ty, constants::RED_INTEGER, &[constants::BYTE]),
        constants::R8UI => allows(
            format,
            ty,
            constants::RED_INTEGER,
            &[constants::UNSIGNED_BYTE],
        ),
        constants::R16I => allows(format, ty, constants::RED_INTEGER, &[constants::SHORT]),
        constants::R16UI => allows(
            format,
            ty,
            constants::RED_INTEGER,
            &[constants::UNSIGNED_SHORT],
        ),
        constants::R32I => allows(format, ty, constants::RED_INTEGER, &[constants::INT]),
        constants::R32UI => allows(
            format,
            ty,
            constants::RED_INTEGER,
            &[constants::UNSIGNED_INT],
        ),
        constants::RG8I => allows(format, ty, constants::RG_INTEGER, &[constants::BYTE]),
        constants::RG8UI => allows(
            format,
            ty,
            constants::RG_INTEGER,
            &[constants::UNSIGNED_BYTE],
        ),
        constants::RG16I => allows(format, ty, constants::RG_INTEGER, &[constants::SHORT]),
        constants::RG16UI => allows(
            format,
            ty,
            constants::RG_INTEGER,
            &[constants::UNSIGNED_SHORT],
        ),
        constants::RG32I => allows(format, ty, constants::RG_INTEGER, &[constants::INT]),
        constants::RG32UI => allows(
            format,
            ty,
            constants::RG_INTEGER,
            &[constants::UNSIGNED_INT],
        ),
        constants::RGB8I => allows(format, ty, constants::RGB_INTEGER, &[constants::BYTE]),
        constants::RGB8UI => allows(
            format,
            ty,
            constants::RGB_INTEGER,
            &[constants::UNSIGNED_BYTE],
        ),
        constants::RGB16I => allows(format, ty, constants::RGB_INTEGER, &[constants::SHORT]),
        constants::RGB16UI => allows(
            format,
            ty,
            constants::RGB_INTEGER,
            &[constants::UNSIGNED_SHORT],
        ),
        constants::RGB32I => allows(format, ty, constants::RGB_INTEGER, &[constants::INT]),
        constants::RGB32UI => allows(
            format,
            ty,
            constants::RGB_INTEGER,
            &[constants::UNSIGNED_INT],
        ),
        constants::RGBA8I => allows(format, ty, constants::RGBA_INTEGER, &[constants::BYTE]),
        constants::RGBA8UI => allows(
            format,
            ty,
            constants::RGBA_INTEGER,
            &[constants::UNSIGNED_BYTE],
        ),
        constants::RGBA16I => allows(format, ty, constants::RGBA_INTEGER, &[constants::SHORT]),
        constants::RGBA16UI => allows(
            format,
            ty,
            constants::RGBA_INTEGER,
            &[constants::UNSIGNED_SHORT],
        ),
        constants::RGBA32I => allows(format, ty, constants::RGBA_INTEGER, &[constants::INT]),
        constants::RGBA32UI => allows(
            format,
            ty,
            constants::RGBA_INTEGER,
            &[constants::UNSIGNED_INT],
        ),
        constants::DEPTH_COMPONENT16 => allows(
            format,
            ty,
            constants::DEPTH_COMPONENT,
            &[constants::UNSIGNED_SHORT, constants::UNSIGNED_INT],
        ),
        constants::DEPTH_COMPONENT24 => allows(
            format,
            ty,
            constants::DEPTH_COMPONENT,
            &[constants::UNSIGNED_INT],
        ),
        constants::DEPTH_COMPONENT32F => {
            allows(format, ty, constants::DEPTH_COMPONENT, &[constants::FLOAT])
        }
        constants::DEPTH24_STENCIL8 => allows(
            format,
            ty,
            constants::DEPTH_STENCIL,
            &[constants::UNSIGNED_INT_24_8],
        ),
        constants::DEPTH32F_STENCIL8 => allows(
            format,
            ty,
            constants::DEPTH_STENCIL,
            &[constants::FLOAT_32_UNSIGNED_INT_24_8_REV],
        ),
        _ => false,
    }
}

fn validate_webgl2_tex_image_format(internal_fmt: u32, format: u32, ty: u32) -> Result<(), u32> {
    // GLES 3.0 §3.8.3: texImage* reports INVALID_VALUE for an unaccepted `internalformat`,
    // while an unaccepted `format` or `type` reports INVALID_ENUM.
    if !is_es3_internal_format(internal_fmt) {
        return Err(constants::INVALID_VALUE);
    }
    if !is_es3_format(format) || !is_es3_type(ty) {
        return Err(constants::INVALID_ENUM);
    }
    if !is_es3_format_type_pair(internal_fmt, format, ty) {
        return Err(constants::INVALID_OPERATION);
    }
    Ok(())
}

/// Validates `texImage2D`/`texImage3D` internal format, format, and type.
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

fn is_webgl2_dom_internal_format(internal_fmt: u32) -> bool {
    matches!(
        internal_fmt,
        constants::RGB
            | constants::RGBA
            | constants::LUMINANCE_ALPHA
            | constants::LUMINANCE
            | constants::ALPHA
            | constants::R8
            | constants::R16F
            | constants::R32F
            | constants::R8UI
            | constants::RG8
            | constants::RG16F
            | constants::RG32F
            | constants::RG8UI
            | constants::RGB8
            | constants::SRGB8
            | constants::RGB565
            | constants::R11F_G11F_B10F
            | constants::RGB9_E5
            | constants::RGB16F
            | constants::RGB32F
            | constants::RGB8UI
            | constants::RGBA8
            | constants::SRGB8_ALPHA8
            | constants::RGB5_A1
            | constants::RGBA4
            | constants::RGB10_A2
            | constants::RGBA16F
            | constants::RGBA32F
            | constants::RGBA8UI
    )
}

/// Validates a `texImage2D` upload whose source is a DOM element or image.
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
            if matches!(
                internal_fmt,
                constants::DEPTH_COMPONENT | constants::DEPTH_STENCIL
            ) {
                return Err(constants::INVALID_OPERATION);
            }
            Ok(())
        }
        GlApi::WebGl2 => {
            if !is_webgl2_dom_internal_format(internal_fmt) {
                return Err(constants::INVALID_ENUM);
            }
            validate_tex_image_format(api, ext, internal_fmt, format, ty)
        }
    }
}

/// Validates `texSubImage*` format/type against the destination level's stored format.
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
                return Err(constants::INVALID_OPERATION);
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

/// True only for the ES 3.0 sized internal formats accepted by `texStorage2D`/`3D`.
#[cfg(test)]
pub(super) fn is_valid_tex_storage_internal_format(internal_fmt: u32) -> bool {
    is_es3_sized_internal_format(internal_fmt)
}

/// True when `fmt` is a compressed format enabled by its WebGL extension.
pub(super) fn is_compressed_format_enabled(ext: &EnabledExtensions, fmt: u32) -> bool {
    match CompressedFormat::from_gl(fmt) {
        Some(
            CompressedFormat::SrgbS3tcDxt1
            | CompressedFormat::SrgbAlphaS3tcDxt1
            | CompressedFormat::SrgbAlphaS3tcDxt3
            | CompressedFormat::SrgbAlphaS3tcDxt5,
        ) => ext.webgl_compressed_texture_s3tc_srgb,
        Some(
            CompressedFormat::RgbS3tcDxt1
            | CompressedFormat::RgbaS3tcDxt1
            | CompressedFormat::RgbaS3tcDxt3
            | CompressedFormat::RgbaS3tcDxt5,
        ) => ext.webgl_compressed_texture_s3tc,
        Some(
            CompressedFormat::RedRgtc1
            | CompressedFormat::SignedRedRgtc1
            | CompressedFormat::RedGreenRgtc2
            | CompressedFormat::SignedRedGreenRgtc2,
        ) => ext.ext_texture_compression_rgtc,
        None => false,
    }
}

/// True for ES 3.0 sized formats and compressed formats with their extension enabled.
pub(super) fn is_valid_tex_storage_internal_format_for(
    ext: &EnabledExtensions,
    internal_fmt: u32,
) -> bool {
    is_es3_sized_internal_format(internal_fmt) || is_compressed_format_enabled(ext, internal_fmt)
}

fn is_webgl1_color_renderable(
    ext: &EnabledExtensions,
    internal_fmt: u32,
    allow_float_render: bool,
) -> bool {
    if matches!(
        internal_fmt,
        constants::RGBA
            | constants::RGB
            | constants::RGBA4
            | constants::RGB5_A1
            | constants::RGB565
    ) || (internal_fmt == constants::SRGB_ALPHA_EXT && ext.ext_srgb)
    {
        return true;
    }
    match internal_fmt {
        constants::RGBA16F | constants::RGB16F => {
            allow_float_render || ext.ext_color_buffer_half_float
        }
        constants::RGBA32F | constants::RGB32F => allow_float_render || ext.ext_color_buffer_float,
        _ => false,
    }
}

fn is_webgl2_color_renderable(
    ext: &EnabledExtensions,
    internal_fmt: u32,
    allow_float_render: bool,
) -> bool {
    match internal_fmt {
        constants::RGB
        | constants::RGBA
        | constants::R8
        | constants::RG8
        | constants::RGB8
        | constants::RGB565
        | constants::RGBA4
        | constants::RGB5_A1
        | constants::RGBA8
        | constants::RGB10_A2
        | constants::RGB10_A2UI
        | constants::SRGB8_ALPHA8
        | constants::R8I
        | constants::R8UI
        | constants::R16I
        | constants::R16UI
        | constants::R32I
        | constants::R32UI
        | constants::RG8I
        | constants::RG8UI
        | constants::RG16I
        | constants::RG16UI
        | constants::RG32I
        | constants::RG32UI
        | constants::RGBA8I
        | constants::RGBA8UI
        | constants::RGBA16I
        | constants::RGBA16UI
        | constants::RGBA32I
        | constants::RGBA32UI => true,
        constants::R8_SNORM | constants::RG8_SNORM | constants::RGBA8_SNORM => ext.ext_render_snorm,
        constants::R16F | constants::RG16F | constants::RGBA16F => {
            allow_float_render || ext.ext_color_buffer_float || ext.ext_color_buffer_half_float
        }
        constants::R32F | constants::RG32F | constants::RGBA32F | constants::R11F_G11F_B10F => {
            allow_float_render || ext.ext_color_buffer_float
        }
        constants::RGB9_E5 => ext.webgl_render_shared_exponent,
        _ => false,
    }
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

/// Validates a `renderbufferStorage` internal format against the API and enabled extensions.
pub(super) fn validate_renderbuffer_internal_format(
    api: GlApi,
    ext: &EnabledExtensions,
    internal_fmt: u32,
) -> Result<(), u32> {
    if api == GlApi::WebGl1 {
        if matches!(
            internal_fmt,
            constants::SRGB_EXT | constants::SRGB_ALPHA_EXT
        ) {
            return Err(constants::INVALID_ENUM);
        }
        if internal_fmt == constants::SRGB8_ALPHA8 {
            return if ext.ext_srgb {
                Ok(())
            } else {
                Err(constants::INVALID_ENUM)
            };
        }
        // WebGL 1 exposes the half-float renderbuffer formats through
        // EXT_color_buffer_half_float and RGBA32F through WEBGL_color_buffer_float;
        // sized ES 3.0 integer and signed-normalized formats stay invalid.
        if matches!(internal_fmt, constants::RGBA16F | constants::RGB16F) {
            return if ext.ext_color_buffer_half_float || ext.ext_color_buffer_float {
                Ok(())
            } else {
                Err(constants::INVALID_ENUM)
            };
        }
        if matches!(internal_fmt, constants::RGBA32F | constants::RGB32F) {
            return if ext.ext_color_buffer_float {
                Ok(())
            } else {
                Err(constants::INVALID_ENUM)
            };
        }
        if is_wide_color_internal_format(internal_fmt) {
            return Err(constants::INVALID_ENUM);
        }
        return if renderbuffer_format(internal_fmt).is_some() {
            Ok(())
        } else {
            Err(constants::INVALID_ENUM)
        };
    }
    if matches!(internal_fmt, constants::RGB16F | constants::RGB32F) {
        return Err(constants::INVALID_ENUM);
    }
    let is_supported = match internal_fmt {
        constants::R16F | constants::RG16F | constants::RGBA16F => {
            ext.ext_color_buffer_float || ext.ext_color_buffer_half_float
        }
        constants::R32F | constants::RG32F | constants::RGBA32F | constants::R11F_G11F_B10F => {
            ext.ext_color_buffer_float
        }
        constants::R8_SNORM | constants::RG8_SNORM | constants::RGBA8_SNORM => ext.ext_render_snorm,
        constants::RGB9_E5 => ext.webgl_render_shared_exponent,
        _ => renderbuffer_format(internal_fmt).is_some(),
    };
    if is_supported {
        Ok(())
    } else {
        Err(constants::INVALID_ENUM)
    }
}

/// Component bit widths `[R, G, B, A]` of one GL internal format.
pub(super) fn gl_internal_format_component_bits(fmt: u32) -> [u8; 4] {
    match fmt {
        constants::ALPHA => [0, 0, 0, 8],
        constants::LUMINANCE => [8, 0, 0, 0],
        constants::LUMINANCE_ALPHA => [8, 0, 0, 8],
        constants::RGB | constants::SRGB8 | constants::SRGB_EXT => [8, 8, 8, 0],
        constants::RGBA
        | constants::SRGB8_ALPHA8
        | constants::SRGB_ALPHA_EXT
        | constants::RGBA8 => [8, 8, 8, 8],
        constants::R8 => [8, 0, 0, 0],
        constants::RG8 => [8, 8, 0, 0],
        constants::RGB8 => [8, 8, 8, 0],
        constants::RGB565 => [5, 6, 5, 0],
        constants::RGBA4 => [4, 4, 4, 4],
        constants::RGB5_A1 => [5, 5, 5, 1],
        constants::RGB10_A2 | constants::RGB10_A2UI => [10, 10, 10, 2],
        constants::R8_SNORM | constants::R8I | constants::R8UI => [8, 0, 0, 0],
        constants::RG8_SNORM | constants::RG8I | constants::RG8UI => [8, 8, 0, 0],
        constants::RGB8_SNORM | constants::RGB8I | constants::RGB8UI => [8, 8, 8, 0],
        constants::RGBA8_SNORM | constants::RGBA8I | constants::RGBA8UI => [8, 8, 8, 8],
        constants::R16F | constants::R16I | constants::R16UI => [16, 0, 0, 0],
        constants::RG16F | constants::RG16I | constants::RG16UI => [16, 16, 0, 0],
        constants::RGB16F | constants::RGB16I | constants::RGB16UI => [16, 16, 16, 0],
        constants::RGBA16F | constants::RGBA16I | constants::RGBA16UI => [16, 16, 16, 16],
        constants::R32F | constants::R32I | constants::R32UI => [32, 0, 0, 0],
        constants::RG32F | constants::RG32I | constants::RG32UI => [32, 32, 0, 0],
        constants::RGB32F | constants::RGB32I | constants::RGB32UI => [32, 32, 32, 0],
        constants::RGBA32F | constants::RGBA32I | constants::RGBA32UI => [32, 32, 32, 32],
        constants::R11F_G11F_B10F => [11, 11, 10, 0],
        constants::RGB9_E5 => [9, 9, 9, 0],
        constants::DEPTH_COMPONENT
        | constants::DEPTH_COMPONENT16
        | constants::DEPTH_COMPONENT24
        | constants::DEPTH_COMPONENT32F
        | constants::DEPTH_STENCIL
        | constants::DEPTH24_STENCIL8
        | constants::DEPTH32F_STENCIL8
        | constants::STENCIL_INDEX8 => [0, 0, 0, 0],
        _ => [8, 8, 8, 8],
    }
}

/// Depth bits of a depth or depth-stencil attachment internal format.
pub(super) fn depth_bits_for_internal_format(fmt: u32) -> i32 {
    match fmt {
        constants::DEPTH_COMPONENT16 => 16,
        constants::DEPTH_COMPONENT
        | constants::DEPTH_COMPONENT24
        | constants::DEPTH24_STENCIL8
        | constants::DEPTH_STENCIL => 24,
        constants::DEPTH_COMPONENT32F | constants::DEPTH32F_STENCIL8 => 32,
        _ => 0,
    }
}

/// Stencil bits of a stencil or depth-stencil attachment internal format.
pub(super) fn stencil_bits_for_internal_format(fmt: u32) -> i32 {
    match fmt {
        constants::STENCIL_INDEX8
        | constants::DEPTH24_STENCIL8
        | constants::DEPTH32F_STENCIL8
        | constants::DEPTH_STENCIL => 8,
        _ => 0,
    }
}

/// True when the internal format carries a distinct alpha channel.
pub(super) fn gl_internal_format_has_alpha(fmt: u32) -> bool {
    matches!(
        fmt,
        constants::ALPHA
            | constants::LUMINANCE_ALPHA
            | constants::RGBA
            | constants::SRGB_ALPHA_EXT
            | constants::RGBA8
            | constants::RGBA4
            | constants::RGB5_A1
            | constants::RGBA8_SNORM
            | constants::RGB10_A2
            | constants::RGB10_A2UI
            | constants::SRGB8_ALPHA8
            | constants::RGBA16F
            | constants::RGBA32F
            | constants::RGBA8I
            | constants::RGBA8UI
            | constants::RGBA16I
            | constants::RGBA16UI
            | constants::RGBA32I
            | constants::RGBA32UI
    )
}

/// GL internal-format enum matching one stored `TexFormat`, for fallbacks.
pub(super) fn gl_internal_format_for_tex_format(fmt: TexFormat) -> u32 {
    match fmt {
        TexFormat::Rgba8 => constants::RGBA8,
        TexFormat::Rgb8 => constants::RGB8,
        TexFormat::Alpha8 => constants::ALPHA,
        TexFormat::Luminance8 => constants::LUMINANCE,
        TexFormat::LuminanceAlpha8 => constants::LUMINANCE_ALPHA,
        TexFormat::R8 => constants::R8,
        TexFormat::Rg8 => constants::RG8,
        TexFormat::R32F => constants::R32F,
        TexFormat::Rg32F => constants::RG32F,
        TexFormat::Rgba16F => constants::RGBA16F,
        TexFormat::Rgba32F => constants::RGBA32F,
        TexFormat::Depth32F => constants::DEPTH_COMPONENT32F,
        TexFormat::Srgb8 => constants::SRGB8,
        TexFormat::Srgb8Alpha8 => constants::SRGB8_ALPHA8,
        TexFormat::Depth24Stencil8 => constants::DEPTH24_STENCIL8,
        TexFormat::R8I => constants::R8I,
        TexFormat::R8Ui => constants::R8UI,
        TexFormat::R16I => constants::R16I,
        TexFormat::R16Ui => constants::R16UI,
        TexFormat::R32I => constants::R32I,
        TexFormat::R32Ui => constants::R32UI,
        TexFormat::Rg8I => constants::RG8I,
        TexFormat::Rg8Ui => constants::RG8UI,
        TexFormat::Rg16I => constants::RG16I,
        TexFormat::Rg16Ui => constants::RG16UI,
        TexFormat::Rg32I => constants::RG32I,
        TexFormat::Rg32Ui => constants::RG32UI,
        TexFormat::Rgba8I => constants::RGBA8I,
        TexFormat::Rgba8Ui => constants::RGBA8UI,
        TexFormat::Rgba16I => constants::RGBA16I,
        TexFormat::Rgba16Ui => constants::RGBA16UI,
        TexFormat::Rgba32I => constants::RGBA32I,
        TexFormat::Rgba32Ui => constants::RGBA32UI,
        TexFormat::Compressed(cf) => cf.gl_enum(),
    }
}

fn is_webgl1_copy_dst(fmt: u32) -> bool {
    matches!(
        fmt,
        constants::ALPHA
            | constants::LUMINANCE
            | constants::LUMINANCE_ALPHA
            | constants::RGB
            | constants::RGBA
            | constants::SRGB_EXT
            | constants::SRGB_ALPHA_EXT
    )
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

fn validate_webgl1_copy_tex_image_format(src: u32, dst: u32) -> Result<(), u32> {
    if !is_webgl1_copy_dst(dst) {
        return Err(constants::INVALID_ENUM);
    }
    let Some(src_info) = format_info(src) else {
        return Err(constants::INVALID_OPERATION);
    };
    let dst_info = format_info(dst).ok_or(constants::INVALID_ENUM)?;
    if !components_available(src_info, dst_info) {
        return Err(constants::INVALID_OPERATION);
    }
    Ok(())
}

fn validate_webgl2_copy_tex_image_format(src: u32, dst: u32) -> Result<(), u32> {
    if !is_webgl2_copy_dst(dst) {
        return Err(constants::INVALID_ENUM);
    }
    let Some(src_info) = format_info(src) else {
        return Err(constants::INVALID_OPERATION);
    };
    let dst_info = format_info(dst).ok_or(constants::INVALID_ENUM)?;
    if !copy_format_compatible(src_info, dst_info) {
        return Err(constants::INVALID_OPERATION);
    }
    Ok(())
}

/// Validates `copyTexImage2D` destination compatibility against a source format.
pub(super) fn validate_copy_tex_image_format(
    api: GlApi,
    src_internal_fmt: u32,
    dst_internal_fmt: u32,
) -> Result<(), u32> {
    match api {
        GlApi::WebGl1 => validate_webgl1_copy_tex_image_format(src_internal_fmt, dst_internal_fmt),
        GlApi::WebGl2 => validate_webgl2_copy_tex_image_format(src_internal_fmt, dst_internal_fmt),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    const ES3_VALID_COMBOS: &[(u32, u32, u32)] = &[
        (constants::ALPHA, constants::ALPHA, constants::UNSIGNED_BYTE),
        (
            constants::LUMINANCE,
            constants::LUMINANCE,
            constants::UNSIGNED_BYTE,
        ),
        (
            constants::LUMINANCE_ALPHA,
            constants::LUMINANCE_ALPHA,
            constants::UNSIGNED_BYTE,
        ),
        (constants::RGB, constants::RGB, constants::UNSIGNED_BYTE),
        (
            constants::RGB,
            constants::RGB,
            constants::UNSIGNED_SHORT_5_6_5,
        ),
        (constants::RGBA, constants::RGBA, constants::UNSIGNED_BYTE),
        (
            constants::RGBA,
            constants::RGBA,
            constants::UNSIGNED_SHORT_4_4_4_4,
        ),
        (
            constants::RGBA,
            constants::RGBA,
            constants::UNSIGNED_SHORT_5_5_5_1,
        ),
        (constants::R8, constants::RED, constants::UNSIGNED_BYTE),
        (constants::R8_SNORM, constants::RED, constants::BYTE),
        (constants::RG8, constants::RG, constants::UNSIGNED_BYTE),
        (constants::RG8_SNORM, constants::RG, constants::BYTE),
        (constants::RGB8, constants::RGB, constants::UNSIGNED_BYTE),
        (constants::RGB8_SNORM, constants::RGB, constants::BYTE),
        (constants::RGB565, constants::RGB, constants::UNSIGNED_BYTE),
        (
            constants::RGB565,
            constants::RGB,
            constants::UNSIGNED_SHORT_5_6_5,
        ),
        (constants::RGBA4, constants::RGBA, constants::UNSIGNED_BYTE),
        (
            constants::RGBA4,
            constants::RGBA,
            constants::UNSIGNED_SHORT_4_4_4_4,
        ),
        (
            constants::RGB5_A1,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
        ),
        (
            constants::RGB5_A1,
            constants::RGBA,
            constants::UNSIGNED_SHORT_5_5_5_1,
        ),
        (
            constants::RGB5_A1,
            constants::RGBA,
            constants::UNSIGNED_INT_2_10_10_10_REV,
        ),
        (constants::RGBA8, constants::RGBA, constants::UNSIGNED_BYTE),
        (constants::RGBA8_SNORM, constants::RGBA, constants::BYTE),
        (
            constants::RGB10_A2,
            constants::RGBA,
            constants::UNSIGNED_INT_2_10_10_10_REV,
        ),
        (
            constants::RGB10_A2UI,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_INT_2_10_10_10_REV,
        ),
        (constants::SRGB8, constants::RGB, constants::UNSIGNED_BYTE),
        (
            constants::SRGB8_ALPHA8,
            constants::RGBA,
            constants::UNSIGNED_BYTE,
        ),
        (constants::R16F, constants::RED, constants::HALF_FLOAT),
        (constants::R16F, constants::RED, constants::FLOAT),
        (constants::RG16F, constants::RG, constants::HALF_FLOAT),
        (constants::RG16F, constants::RG, constants::FLOAT),
        (constants::RGB16F, constants::RGB, constants::HALF_FLOAT),
        (constants::RGB16F, constants::RGB, constants::FLOAT),
        (constants::RGBA16F, constants::RGBA, constants::HALF_FLOAT),
        (constants::RGBA16F, constants::RGBA, constants::FLOAT),
        (constants::R32F, constants::RED, constants::FLOAT),
        (constants::RG32F, constants::RG, constants::FLOAT),
        (constants::RGB32F, constants::RGB, constants::FLOAT),
        (constants::RGBA32F, constants::RGBA, constants::FLOAT),
        (
            constants::R11F_G11F_B10F,
            constants::RGB,
            constants::UNSIGNED_INT_10F_11F_11F_REV,
        ),
        (
            constants::R11F_G11F_B10F,
            constants::RGB,
            constants::HALF_FLOAT,
        ),
        (constants::R11F_G11F_B10F, constants::RGB, constants::FLOAT),
        (
            constants::RGB9_E5,
            constants::RGB,
            constants::UNSIGNED_INT_5_9_9_9_REV,
        ),
        (constants::RGB9_E5, constants::RGB, constants::HALF_FLOAT),
        (constants::RGB9_E5, constants::RGB, constants::FLOAT),
        (constants::R8I, constants::RED_INTEGER, constants::BYTE),
        (
            constants::R8UI,
            constants::RED_INTEGER,
            constants::UNSIGNED_BYTE,
        ),
        (constants::R16I, constants::RED_INTEGER, constants::SHORT),
        (
            constants::R16UI,
            constants::RED_INTEGER,
            constants::UNSIGNED_SHORT,
        ),
        (constants::R32I, constants::RED_INTEGER, constants::INT),
        (
            constants::R32UI,
            constants::RED_INTEGER,
            constants::UNSIGNED_INT,
        ),
        (constants::RG8I, constants::RG_INTEGER, constants::BYTE),
        (
            constants::RG8UI,
            constants::RG_INTEGER,
            constants::UNSIGNED_BYTE,
        ),
        (constants::RG16I, constants::RG_INTEGER, constants::SHORT),
        (
            constants::RG16UI,
            constants::RG_INTEGER,
            constants::UNSIGNED_SHORT,
        ),
        (constants::RG32I, constants::RG_INTEGER, constants::INT),
        (
            constants::RG32UI,
            constants::RG_INTEGER,
            constants::UNSIGNED_INT,
        ),
        (constants::RGB8I, constants::RGB_INTEGER, constants::BYTE),
        (
            constants::RGB8UI,
            constants::RGB_INTEGER,
            constants::UNSIGNED_BYTE,
        ),
        (constants::RGB16I, constants::RGB_INTEGER, constants::SHORT),
        (
            constants::RGB16UI,
            constants::RGB_INTEGER,
            constants::UNSIGNED_SHORT,
        ),
        (constants::RGB32I, constants::RGB_INTEGER, constants::INT),
        (
            constants::RGB32UI,
            constants::RGB_INTEGER,
            constants::UNSIGNED_INT,
        ),
        (constants::RGBA8I, constants::RGBA_INTEGER, constants::BYTE),
        (
            constants::RGBA8UI,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_BYTE,
        ),
        (
            constants::RGBA16I,
            constants::RGBA_INTEGER,
            constants::SHORT,
        ),
        (
            constants::RGBA16UI,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_SHORT,
        ),
        (constants::RGBA32I, constants::RGBA_INTEGER, constants::INT),
        (
            constants::RGBA32UI,
            constants::RGBA_INTEGER,
            constants::UNSIGNED_INT,
        ),
        (
            constants::DEPTH_COMPONENT16,
            constants::DEPTH_COMPONENT,
            constants::UNSIGNED_SHORT,
        ),
        (
            constants::DEPTH_COMPONENT16,
            constants::DEPTH_COMPONENT,
            constants::UNSIGNED_INT,
        ),
        (
            constants::DEPTH_COMPONENT24,
            constants::DEPTH_COMPONENT,
            constants::UNSIGNED_INT,
        ),
        (
            constants::DEPTH_COMPONENT32F,
            constants::DEPTH_COMPONENT,
            constants::FLOAT,
        ),
        (
            constants::DEPTH24_STENCIL8,
            constants::DEPTH_STENCIL,
            constants::UNSIGNED_INT_24_8,
        ),
        (
            constants::DEPTH32F_STENCIL8,
            constants::DEPTH_STENCIL,
            constants::FLOAT_32_UNSIGNED_INT_24_8_REV,
        ),
    ];

    const ES3_SIZED_FORMATS: &[u32] = &[
        constants::R8,
        constants::R8_SNORM,
        constants::RG8,
        constants::RG8_SNORM,
        constants::RGB8,
        constants::RGB8_SNORM,
        constants::RGB565,
        constants::RGBA4,
        constants::RGB5_A1,
        constants::RGBA8,
        constants::RGBA8_SNORM,
        constants::RGB10_A2,
        constants::RGB10_A2UI,
        constants::SRGB8,
        constants::SRGB8_ALPHA8,
        constants::R16F,
        constants::RG16F,
        constants::RGB16F,
        constants::RGBA16F,
        constants::R32F,
        constants::RG32F,
        constants::RGB32F,
        constants::RGBA32F,
        constants::R11F_G11F_B10F,
        constants::RGB9_E5,
        constants::R8I,
        constants::R8UI,
        constants::R16I,
        constants::R16UI,
        constants::R32I,
        constants::R32UI,
        constants::RG8I,
        constants::RG8UI,
        constants::RG16I,
        constants::RG16UI,
        constants::RG32I,
        constants::RG32UI,
        constants::RGB8I,
        constants::RGB8UI,
        constants::RGB16I,
        constants::RGB16UI,
        constants::RGB32I,
        constants::RGB32UI,
        constants::RGBA8I,
        constants::RGBA8UI,
        constants::RGBA16I,
        constants::RGBA16UI,
        constants::RGBA32I,
        constants::RGBA32UI,
        constants::DEPTH_COMPONENT16,
        constants::DEPTH_COMPONENT24,
        constants::DEPTH_COMPONENT32F,
        constants::DEPTH24_STENCIL8,
        constants::DEPTH32F_STENCIL8,
    ];

    const ES3_UNSIZED_TEX_FORMATS: &[u32] = &[
        constants::ALPHA,
        constants::LUMINANCE,
        constants::LUMINANCE_ALPHA,
        constants::RGB,
        constants::RGBA,
    ];

    const DOM_ALLOWED: &[u32] = &[
        constants::RGB,
        constants::RGBA,
        constants::LUMINANCE_ALPHA,
        constants::LUMINANCE,
        constants::ALPHA,
        constants::R8,
        constants::R16F,
        constants::R32F,
        constants::R8UI,
        constants::RG8,
        constants::RG16F,
        constants::RG32F,
        constants::RG8UI,
        constants::RGB8,
        constants::SRGB8,
        constants::RGB565,
        constants::R11F_G11F_B10F,
        constants::RGB9_E5,
        constants::RGB16F,
        constants::RGB32F,
        constants::RGB8UI,
        constants::RGBA8,
        constants::SRGB8_ALPHA8,
        constants::RGB5_A1,
        constants::RGBA4,
        constants::RGB10_A2,
        constants::RGBA16F,
        constants::RGBA32F,
        constants::RGBA8UI,
    ];

    #[test]
    fn webgl1_tex_image_validates_base_formats_and_types() {
        let ext = no_ext();
        let base = [
            (constants::ALPHA, constants::ALPHA, constants::UNSIGNED_BYTE),
            (
                constants::LUMINANCE,
                constants::LUMINANCE,
                constants::UNSIGNED_BYTE,
            ),
            (
                constants::LUMINANCE_ALPHA,
                constants::LUMINANCE_ALPHA,
                constants::UNSIGNED_BYTE,
            ),
            (constants::RGB, constants::RGB, constants::UNSIGNED_BYTE),
            (
                constants::RGB,
                constants::RGB,
                constants::UNSIGNED_SHORT_5_6_5,
            ),
            (constants::RGBA, constants::RGBA, constants::UNSIGNED_BYTE),
            (
                constants::RGBA,
                constants::RGBA,
                constants::UNSIGNED_SHORT_4_4_4_4,
            ),
            (
                constants::RGBA,
                constants::RGBA,
                constants::UNSIGNED_SHORT_5_5_5_1,
            ),
        ];
        for (internal, format, ty) in base {
            assert_eq!(
                validate_tex_image_format(GlApi::WebGl1, &ext, internal, format, ty),
                Ok(()),
                "base {internal:#x}/{format:#x}/{ty:#x}"
            );
        }
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &ext,
                constants::RGBA,
                constants::RGB,
                constants::UNSIGNED_BYTE
            ),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &ext,
                constants::RED,
                constants::RED,
                constants::UNSIGNED_BYTE
            ),
            Err(constants::INVALID_ENUM)
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &ext,
                constants::RGBA,
                constants::RED,
                constants::UNSIGNED_BYTE
            ),
            Err(constants::INVALID_ENUM)
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &ext,
                constants::RGBA,
                constants::RGBA,
                constants::SHORT
            ),
            Err(constants::INVALID_ENUM)
        );
        for ty in [
            constants::UNSIGNED_SHORT_4_4_4_4,
            constants::UNSIGNED_SHORT_5_5_5_1,
            constants::UNSIGNED_INT_2_10_10_10_REV,
        ] {
            assert_eq!(
                validate_tex_image_format(GlApi::WebGl1, &ext, constants::RGB, constants::RGB, ty),
                if ty == constants::UNSIGNED_INT_2_10_10_10_REV {
                    Err(constants::INVALID_ENUM)
                } else {
                    Err(constants::INVALID_OPERATION)
                },
                "rgb type {ty:#x}"
            );
        }
        for ty in [
            constants::UNSIGNED_SHORT_5_6_5,
            constants::UNSIGNED_INT_2_10_10_10_REV,
        ] {
            assert_eq!(
                validate_tex_image_format(
                    GlApi::WebGl1,
                    &ext,
                    constants::RGBA,
                    constants::RGBA,
                    ty
                ),
                if ty == constants::UNSIGNED_INT_2_10_10_10_REV {
                    Err(constants::INVALID_ENUM)
                } else {
                    Err(constants::INVALID_OPERATION)
                },
                "rgba type {ty:#x}"
            );
        }
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &ext,
                constants::ALPHA,
                constants::ALPHA,
                constants::UNSIGNED_SHORT_4_4_4_4
            ),
            Err(constants::INVALID_OPERATION)
        );
    }

    #[test]
    fn webgl1_tex_image_gates_extensions() {
        let none = no_ext();
        let all = all_webgl1_ext();
        for (internal, format, ty) in [
            (
                constants::DEPTH_COMPONENT,
                constants::DEPTH_COMPONENT,
                constants::UNSIGNED_SHORT,
            ),
            (
                constants::DEPTH_COMPONENT,
                constants::DEPTH_COMPONENT,
                constants::UNSIGNED_INT,
            ),
            (
                constants::DEPTH_STENCIL,
                constants::DEPTH_STENCIL,
                constants::UNSIGNED_INT_24_8,
            ),
            (
                constants::SRGB_EXT,
                constants::SRGB_EXT,
                constants::UNSIGNED_BYTE,
            ),
            (
                constants::SRGB_ALPHA_EXT,
                constants::SRGB_ALPHA_EXT,
                constants::UNSIGNED_BYTE,
            ),
        ] {
            assert_eq!(
                validate_tex_image_format(GlApi::WebGl1, &all, internal, format, ty),
                Ok(()),
                "ext {internal:#x}/{format:#x}/{ty:#x}"
            );
            assert_eq!(
                validate_tex_image_format(GlApi::WebGl1, &none, internal, format, ty),
                Err(constants::INVALID_ENUM),
                "no ext {internal:#x}/{format:#x}/{ty:#x}"
            );
        }
        let srgb_only = EnabledExtensions {
            ext_srgb: true,
            ..no_ext()
        };
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &srgb_only,
                constants::RGB,
                constants::RGB,
                constants::UNSIGNED_BYTE
            ),
            Ok(())
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &srgb_only,
                constants::DEPTH_COMPONENT,
                constants::DEPTH_COMPONENT,
                constants::UNSIGNED_INT
            ),
            Err(constants::INVALID_ENUM)
        );
        for format in [
            constants::ALPHA,
            constants::LUMINANCE,
            constants::LUMINANCE_ALPHA,
            constants::RGB,
            constants::RGBA,
        ] {
            for ty in [constants::FLOAT, constants::HALF_FLOAT_OES] {
                assert_eq!(
                    validate_tex_image_format(GlApi::WebGl1, &all, format, format, ty),
                    Ok(()),
                    "float {format:#x}/{ty:#x}"
                );
                assert_eq!(
                    validate_tex_image_format(GlApi::WebGl1, &none, format, format, ty),
                    Err(constants::INVALID_ENUM)
                );
            }
        }
        let float_only = EnabledExtensions {
            oes_texture_float: true,
            ..no_ext()
        };
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &float_only,
                constants::RGBA,
                constants::RGBA,
                constants::FLOAT
            ),
            Ok(())
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &float_only,
                constants::RGBA,
                constants::RGBA,
                constants::HALF_FLOAT_OES
            ),
            Err(constants::INVALID_ENUM)
        );
        let half_only = EnabledExtensions {
            oes_texture_half_float: true,
            ..no_ext()
        };
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &half_only,
                constants::RGBA,
                constants::RGBA,
                constants::FLOAT
            ),
            Err(constants::INVALID_ENUM)
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &half_only,
                constants::RGBA,
                constants::RGBA,
                constants::HALF_FLOAT_OES
            ),
            Ok(())
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &all,
                constants::SRGB_EXT,
                constants::SRGB_EXT,
                constants::FLOAT
            ),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &all,
                constants::DEPTH_COMPONENT,
                constants::DEPTH_COMPONENT,
                constants::UNSIGNED_INT_24_8
            ),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &all,
                constants::DEPTH_STENCIL,
                constants::DEPTH_STENCIL,
                constants::UNSIGNED_INT
            ),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &all,
                constants::DEPTH_COMPONENT,
                constants::DEPTH_COMPONENT,
                constants::FLOAT
            ),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &all,
                constants::RGB,
                constants::RGB,
                constants::UNSIGNED_INT
            ),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &all,
                constants::RGBA,
                constants::RGBA,
                constants::HALF_FLOAT
            ),
            Err(constants::INVALID_ENUM)
        );
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl1,
                &all,
                constants::RGB565,
                constants::RGB565,
                constants::UNSIGNED_BYTE
            ),
            Err(constants::INVALID_ENUM)
        );
    }

    #[test]
    fn webgl2_tex_image_accepts_table_3_2_triples() {
        let ext = no_ext();
        for &(internal, format, ty) in ES3_VALID_COMBOS {
            assert_eq!(
                validate_tex_image_format(GlApi::WebGl2, &ext, internal, format, ty),
                Ok(()),
                "valid combo internal={internal:#x} format={format:#x} type={ty:#x}"
            );
        }
    }

    #[test]
    fn webgl2_tex_image_rejects_invalid_combinations() {
        let ext = no_ext();
        let bad = [
            (constants::RGBA, constants::RGBA, constants::FLOAT),
            (constants::RGBA, constants::RGBA, constants::HALF_FLOAT),
            (constants::RGBA, constants::RGBA, constants::BYTE),
            (constants::LUMINANCE, constants::LUMINANCE, constants::FLOAT),
            (
                constants::LUMINANCE_ALPHA,
                constants::LUMINANCE_ALPHA,
                constants::HALF_FLOAT,
            ),
            (constants::RG8, constants::RG, constants::FLOAT),
            (constants::RGBA, constants::RGB, constants::UNSIGNED_BYTE),
            (constants::R8, constants::RED, constants::BYTE),
            (constants::RGBA8, constants::RGBA, constants::FLOAT),
            (
                constants::RGBA8,
                constants::RGBA,
                constants::UNSIGNED_SHORT_5_5_5_1,
            ),
            (constants::R16F, constants::RED, constants::BYTE),
            (constants::RGB565, constants::RGB, constants::BYTE),
            (
                constants::RGB565,
                constants::RGB,
                constants::UNSIGNED_SHORT_4_4_4_4,
            ),
            (
                constants::R32I,
                constants::RED_INTEGER,
                constants::UNSIGNED_INT,
            ),
            (constants::R32UI, constants::RED_INTEGER, constants::INT),
            (
                constants::DEPTH_COMPONENT24,
                constants::DEPTH_COMPONENT,
                constants::UNSIGNED_SHORT,
            ),
        ];
        for (internal, format, ty) in bad {
            assert_eq!(
                validate_tex_image_format(GlApi::WebGl2, &ext, internal, format, ty),
                Err(constants::INVALID_OPERATION),
                "bad combo internal={internal:#x} format={format:#x} type={ty:#x}"
            );
        }
    }

    #[test]
    fn webgl2_tex_image_rejects_unknown_enums() {
        let ext = no_ext();
        for internal in [
            constants::RED,
            constants::RG,
            constants::RED_INTEGER,
            constants::RG_INTEGER,
            constants::RGB_INTEGER,
            constants::RGBA_INTEGER,
            constants::DEPTH_COMPONENT,
            constants::DEPTH_STENCIL,
            constants::STENCIL_INDEX8,
            0x8054,
            constants::SRGB_EXT,
            constants::SRGB_ALPHA_EXT,
        ] {
            assert_eq!(
                validate_tex_image_format(
                    GlApi::WebGl2,
                    &ext,
                    internal,
                    constants::RGBA,
                    constants::UNSIGNED_BYTE
                ),
                Err(constants::INVALID_VALUE),
                "internal {internal:#x}"
            );
        }
        for format in [
            0x1234,
            constants::SRGB_EXT,
            constants::SRGB8_ALPHA8,
            constants::DOUBLE,
        ] {
            assert_eq!(
                validate_tex_image_format(
                    GlApi::WebGl2,
                    &ext,
                    constants::RGBA8,
                    format,
                    constants::UNSIGNED_BYTE
                ),
                Err(constants::INVALID_ENUM),
                "format {format:#x}"
            );
        }
        for ty in [
            constants::DOUBLE,
            constants::HALF_FLOAT_OES,
            constants::INT_2_10_10_10_REV,
            0x1234,
        ] {
            assert_eq!(
                validate_tex_image_format(
                    GlApi::WebGl2,
                    &ext,
                    constants::RGBA8,
                    constants::RGBA,
                    ty
                ),
                Err(constants::INVALID_ENUM),
                "type {ty:#x}"
            );
        }
        assert_eq!(
            validate_tex_image_format(
                GlApi::WebGl2,
                &ext,
                constants::RGBA8,
                constants::RED_INTEGER,
                constants::UNSIGNED_BYTE
            ),
            Err(constants::INVALID_OPERATION)
        );
    }

    #[test]
    fn dom_tex_image_validates_webgl1() {
        let all = all_webgl1_ext();
        assert_eq!(
            validate_dom_tex_image_format(
                GlApi::WebGl1,
                &all,
                constants::RGBA,
                constants::RGBA,
                constants::UNSIGNED_BYTE
            ),
            Ok(())
        );
        assert_eq!(
            validate_dom_tex_image_format(
                GlApi::WebGl1,
                &all,
                constants::RGBA,
                constants::RGB,
                constants::UNSIGNED_BYTE
            ),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_dom_tex_image_format(
                GlApi::WebGl1,
                &all,
                constants::DEPTH_COMPONENT,
                constants::DEPTH_COMPONENT,
                constants::UNSIGNED_INT
            ),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_dom_tex_image_format(
                GlApi::WebGl1,
                &all,
                constants::DEPTH_STENCIL,
                constants::DEPTH_STENCIL,
                constants::UNSIGNED_INT_24_8
            ),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_dom_tex_image_format(
                GlApi::WebGl1,
                &no_ext(),
                constants::DEPTH_COMPONENT,
                constants::DEPTH_COMPONENT,
                constants::UNSIGNED_INT
            ),
            Err(constants::INVALID_ENUM)
        );
        assert_eq!(
            validate_dom_tex_image_format(
                GlApi::WebGl1,
                &all,
                constants::RED,
                constants::RED,
                constants::UNSIGNED_BYTE
            ),
            Err(constants::INVALID_ENUM)
        );
    }

    #[test]
    fn dom_tex_image_validates_webgl2_table() {
        let ext = no_ext();
        let mut seen = [false; 64];
        for &(internal, format, ty) in ES3_VALID_COMBOS {
            if DOM_ALLOWED.contains(&internal) {
                assert_eq!(
                    validate_dom_tex_image_format(GlApi::WebGl2, &ext, internal, format, ty),
                    Ok(()),
                    "allowed dom internal={internal:#x}"
                );
            } else {
                assert_eq!(
                    validate_dom_tex_image_format(GlApi::WebGl2, &ext, internal, format, ty),
                    Err(constants::INVALID_ENUM),
                    "rejected dom internal={internal:#x}"
                );
            }
            if let Some(index) = DOM_ALLOWED.iter().position(|&fmt| fmt == internal) {
                seen[index] = true;
            }
        }
        for (index, &fmt) in DOM_ALLOWED.iter().enumerate() {
            assert!(
                seen[index],
                "dom allowed format {fmt:#x} had no valid combo"
            );
        }
    }

    #[test]
    fn dom_tex_image_rejects_bad_webgl2_args() {
        let ext = no_ext();
        for internal in [
            constants::RGB10_A2UI,
            constants::R8_SNORM,
            constants::RG8_SNORM,
            constants::RGB8_SNORM,
            constants::RGBA8_SNORM,
            constants::R16I,
            constants::R16UI,
            constants::R32I,
            constants::R32UI,
            constants::RG8I,
            constants::RG16I,
            constants::RG16UI,
            constants::RG32I,
            constants::RG32UI,
            constants::RGB8I,
            constants::RGB16I,
            constants::RGB16UI,
            constants::RGB32I,
            constants::RGB32UI,
            constants::RGBA8I,
            constants::RGBA16I,
            constants::RGBA16UI,
            constants::RGBA32I,
            constants::RGBA32UI,
            constants::DEPTH_COMPONENT16,
            constants::DEPTH_COMPONENT24,
            constants::DEPTH_COMPONENT32F,
            constants::DEPTH24_STENCIL8,
            constants::DEPTH32F_STENCIL8,
            constants::STENCIL_INDEX8,
            0x8054,
            constants::RED,
            constants::RG,
        ] {
            assert_eq!(
                validate_dom_tex_image_format(
                    GlApi::WebGl2,
                    &ext,
                    internal,
                    constants::RGBA,
                    constants::UNSIGNED_BYTE
                ),
                Err(constants::INVALID_ENUM),
                "internal {internal:#x}"
            );
        }
        for (internal, format, ty) in [
            (constants::RG8, constants::RG, constants::FLOAT),
            (constants::RGBA8, constants::RGBA, constants::FLOAT),
            (constants::RGBA8, constants::RGB, constants::UNSIGNED_BYTE),
            (
                constants::RGB8,
                constants::RGB,
                constants::UNSIGNED_SHORT_5_6_5,
            ),
            (constants::RGB, constants::RGB, constants::FLOAT),
        ] {
            assert_eq!(
                validate_dom_tex_image_format(GlApi::WebGl2, &ext, internal, format, ty),
                Err(constants::INVALID_OPERATION),
                "dom bad args internal={internal:#x} format={format:#x} type={ty:#x}"
            );
        }
        assert_eq!(
            validate_dom_tex_image_format(
                GlApi::WebGl2,
                &ext,
                constants::RGBA16F,
                constants::RGBA,
                constants::HALF_FLOAT_OES
            ),
            Err(constants::INVALID_ENUM)
        );
        assert_eq!(
            validate_dom_tex_image_format(
                GlApi::WebGl2,
                &ext,
                constants::RGBA8,
                constants::RED,
                constants::UNSIGNED_BYTE
            ),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_dom_tex_image_format(
                GlApi::WebGl2,
                &ext,
                constants::RGBA8,
                constants::RGBA,
                constants::DOUBLE
            ),
            Err(constants::INVALID_ENUM)
        );
    }

    #[test]
    fn tex_storage_format_accepts_only_sized_formats() {
        for &fmt in ES3_SIZED_FORMATS {
            assert!(is_valid_tex_storage_internal_format(fmt), "sized {fmt:#x}");
            assert!(
                ES3_VALID_COMBOS
                    .iter()
                    .any(|&(internal, _, _)| internal == fmt),
                "missing table combo for {fmt:#x}"
            );
        }
        for &fmt in ES3_UNSIZED_TEX_FORMATS {
            assert!(
                !is_valid_tex_storage_internal_format(fmt),
                "unsized {fmt:#x}"
            );
            assert!(
                ES3_VALID_COMBOS
                    .iter()
                    .any(|&(internal, _, _)| internal == fmt),
                "missing table combo for unsized {fmt:#x}"
            );
        }
        for fmt in [
            constants::RED,
            constants::RG,
            constants::RED_INTEGER,
            constants::RG_INTEGER,
            constants::RGB_INTEGER,
            constants::RGBA_INTEGER,
            constants::DEPTH_COMPONENT,
            constants::DEPTH_STENCIL,
            constants::STENCIL_INDEX8,
            constants::SRGB_EXT,
            constants::SRGB_ALPHA_EXT,
            0x8054,
        ] {
            assert!(
                !is_valid_tex_storage_internal_format(fmt),
                "non-storage {fmt:#x}"
            );
        }
    }

    #[test]
    fn color_renderability_webgl1() {
        let none = no_ext();
        for fmt in [
            constants::RGBA,
            constants::RGB,
            constants::RGBA4,
            constants::RGB5_A1,
            constants::RGB565,
        ] {
            assert!(is_color_renderable_texture_format(
                GlApi::WebGl1,
                &none,
                fmt,
                false
            ));
        }
        for fmt in [
            constants::ALPHA,
            constants::LUMINANCE,
            constants::LUMINANCE_ALPHA,
            constants::DEPTH_COMPONENT,
            constants::DEPTH_STENCIL,
            constants::SRGB_ALPHA_EXT,
            constants::RGBA16F,
            constants::RGB16F,
            constants::RGBA32F,
            constants::RGB32F,
            constants::R8,
        ] {
            assert!(
                !is_color_renderable_texture_format(GlApi::WebGl1, &none, fmt, false),
                "non-renderable {fmt:#x}"
            );
        }
        let srgb = EnabledExtensions {
            ext_srgb: true,
            ..no_ext()
        };
        assert!(is_color_renderable_texture_format(
            GlApi::WebGl1,
            &srgb,
            constants::SRGB_ALPHA_EXT,
            false
        ));
        assert!(!is_color_renderable_texture_format(
            GlApi::WebGl1,
            &srgb,
            constants::SRGB_EXT,
            false
        ));
        let half = EnabledExtensions {
            ext_color_buffer_half_float: true,
            ..no_ext()
        };
        assert!(is_color_renderable_texture_format(
            GlApi::WebGl1,
            &half,
            constants::RGBA16F,
            false
        ));
        assert!(is_color_renderable_texture_format(
            GlApi::WebGl1,
            &half,
            constants::RGB16F,
            false
        ));
        assert!(!is_color_renderable_texture_format(
            GlApi::WebGl1,
            &half,
            constants::RGBA32F,
            false
        ));
        let float_texture_only = EnabledExtensions {
            oes_texture_half_float: true,
            oes_texture_float: true,
            ..no_ext()
        };
        for fmt in [
            constants::RGBA16F,
            constants::RGB16F,
            constants::RGBA32F,
            constants::RGB32F,
        ] {
            assert!(!is_color_renderable_texture_format(
                GlApi::WebGl1,
                &float_texture_only,
                fmt,
                false
            ));
        }
        let half_render = EnabledExtensions {
            ext_color_buffer_half_float: true,
            ..no_ext()
        };
        for fmt in [constants::RGBA16F, constants::RGB16F] {
            assert!(is_color_renderable_texture_format(
                GlApi::WebGl1,
                &half_render,
                fmt,
                false
            ));
        }
        let float_render = EnabledExtensions {
            ext_color_buffer_float: true,
            ..no_ext()
        };
        for fmt in [constants::RGBA32F, constants::RGB32F] {
            assert!(is_color_renderable_texture_format(
                GlApi::WebGl1,
                &float_render,
                fmt,
                false
            ));
        }
        for fmt in [
            constants::RGBA16F,
            constants::RGB16F,
            constants::RGBA32F,
            constants::RGB32F,
        ] {
            assert!(is_color_renderable_texture_format(
                GlApi::WebGl1,
                &none,
                fmt,
                true
            ));
        }
        assert!(!is_color_renderable_texture_format(
            GlApi::WebGl1,
            &none,
            constants::ALPHA,
            true
        ));
        assert!(!is_color_renderable_texture_format(
            GlApi::WebGl1,
            &none,
            constants::DEPTH_COMPONENT,
            true
        ));
    }

    #[test]
    fn color_renderability_webgl2() {
        let none = no_ext();
        let renderable = [
            constants::RGB,
            constants::RGBA,
            constants::R8,
            constants::RG8,
            constants::RGB8,
            constants::RGB565,
            constants::RGBA4,
            constants::RGB5_A1,
            constants::RGBA8,
            constants::RGB10_A2,
            constants::RGB10_A2UI,
            constants::SRGB8_ALPHA8,
            constants::R8I,
            constants::R8UI,
            constants::R16I,
            constants::R16UI,
            constants::R32I,
            constants::R32UI,
            constants::RG8I,
            constants::RG8UI,
            constants::RG16I,
            constants::RG16UI,
            constants::RG32I,
            constants::RG32UI,
            constants::RGBA8I,
            constants::RGBA8UI,
            constants::RGBA16I,
            constants::RGBA16UI,
            constants::RGBA32I,
            constants::RGBA32UI,
        ];
        for fmt in renderable {
            assert!(
                is_color_renderable_texture_format(GlApi::WebGl2, &none, fmt, false),
                "renderable {fmt:#x}"
            );
        }
        let non_renderable = [
            constants::ALPHA,
            constants::LUMINANCE,
            constants::LUMINANCE_ALPHA,
            constants::SRGB8,
            constants::RGB9_E5,
            constants::R8_SNORM,
            constants::RG8_SNORM,
            constants::RGB8_SNORM,
            constants::RGBA8_SNORM,
            constants::RGB8I,
            constants::RGB8UI,
            constants::RGB16I,
            constants::RGB16UI,
            constants::RGB32I,
            constants::RGB32UI,
            constants::RGB16F,
            constants::RGB32F,
            constants::R16F,
            constants::RG16F,
            constants::RGBA16F,
            constants::R32F,
            constants::RG32F,
            constants::RGBA32F,
            constants::R11F_G11F_B10F,
            constants::DEPTH_COMPONENT16,
            constants::DEPTH_COMPONENT24,
            constants::DEPTH_COMPONENT32F,
            constants::DEPTH24_STENCIL8,
            constants::DEPTH32F_STENCIL8,
            constants::DEPTH_COMPONENT,
            constants::DEPTH_STENCIL,
        ];
        for fmt in non_renderable {
            assert!(
                !is_color_renderable_texture_format(GlApi::WebGl2, &none, fmt, false),
                "non-renderable {fmt:#x}"
            );
        }
        let never_renderable = [
            constants::ALPHA,
            constants::LUMINANCE,
            constants::LUMINANCE_ALPHA,
            constants::SRGB8,
            constants::RGB9_E5,
            constants::R8_SNORM,
            constants::RG8_SNORM,
            constants::RGB8_SNORM,
            constants::RGBA8_SNORM,
            constants::RGB8I,
            constants::RGB8UI,
            constants::RGB16I,
            constants::RGB16UI,
            constants::RGB32I,
            constants::RGB32UI,
            constants::RGB16F,
            constants::RGB32F,
            constants::DEPTH_COMPONENT16,
            constants::DEPTH_COMPONENT24,
            constants::DEPTH_COMPONENT32F,
            constants::DEPTH24_STENCIL8,
            constants::DEPTH32F_STENCIL8,
            constants::DEPTH_COMPONENT,
            constants::DEPTH_STENCIL,
        ];
        for fmt in never_renderable {
            assert!(
                !is_color_renderable_texture_format(GlApi::WebGl2, &none, fmt, true),
                "force render {fmt:#x}"
            );
        }
        let half = EnabledExtensions {
            ext_color_buffer_half_float: true,
            ..no_ext()
        };
        for fmt in [constants::R16F, constants::RG16F, constants::RGBA16F] {
            assert!(is_color_renderable_texture_format(
                GlApi::WebGl2,
                &half,
                fmt,
                false
            ));
        }
        for fmt in [
            constants::R32F,
            constants::RG32F,
            constants::RGBA32F,
            constants::R11F_G11F_B10F,
            constants::RGB16F,
            constants::RGB32F,
        ] {
            assert!(!is_color_renderable_texture_format(
                GlApi::WebGl2,
                &half,
                fmt,
                false
            ));
        }
        let float = EnabledExtensions {
            ext_color_buffer_float: true,
            ..no_ext()
        };
        for fmt in [
            constants::R16F,
            constants::RG16F,
            constants::RGBA16F,
            constants::R32F,
            constants::RG32F,
            constants::RGBA32F,
            constants::R11F_G11F_B10F,
        ] {
            assert!(is_color_renderable_texture_format(
                GlApi::WebGl2,
                &float,
                fmt,
                false
            ));
        }
        for fmt in [
            constants::RGB16F,
            constants::RGB32F,
            constants::RGB9_E5,
            constants::SRGB8,
            constants::R8_SNORM,
        ] {
            assert!(!is_color_renderable_texture_format(
                GlApi::WebGl2,
                &float,
                fmt,
                false
            ));
        }
        for fmt in [
            constants::R16F,
            constants::RG16F,
            constants::RGBA16F,
            constants::R32F,
            constants::RG32F,
            constants::RGBA32F,
            constants::R11F_G11F_B10F,
        ] {
            assert!(is_color_renderable_texture_format(
                GlApi::WebGl2,
                &none,
                fmt,
                true
            ));
        }
    }

    #[test]
    fn copy_tex_image_webgl1_components() {
        for dst in [
            constants::ALPHA,
            constants::LUMINANCE,
            constants::LUMINANCE_ALPHA,
            constants::RGB,
            constants::RGBA,
            constants::SRGB_EXT,
            constants::SRGB_ALPHA_EXT,
        ] {
            for src in [constants::RGBA, constants::RGBA8] {
                assert_eq!(
                    validate_copy_tex_image_format(GlApi::WebGl1, src, dst),
                    Ok(()),
                    "src={src:#x} dst={dst:#x}"
                );
            }
        }
        for src in [
            constants::RGB,
            constants::RGB565,
            constants::RGB8,
            constants::R8,
            constants::RG8,
        ] {
            for dst in [
                constants::RGBA,
                constants::ALPHA,
                constants::LUMINANCE_ALPHA,
                constants::SRGB_ALPHA_EXT,
            ] {
                assert_eq!(
                    validate_copy_tex_image_format(GlApi::WebGl1, src, dst),
                    Err(constants::INVALID_OPERATION),
                    "alpha add src={src:#x} dst={dst:#x}"
                );
            }
        }
        assert_eq!(
            validate_copy_tex_image_format(GlApi::WebGl1, constants::RGB, constants::RGB),
            Ok(())
        );
        assert_eq!(
            validate_copy_tex_image_format(GlApi::WebGl1, constants::RGB, constants::LUMINANCE),
            Ok(())
        );
        assert_eq!(
            validate_copy_tex_image_format(GlApi::WebGl1, constants::RGB, constants::SRGB_EXT),
            Ok(())
        );
        assert_eq!(
            validate_copy_tex_image_format(GlApi::WebGl1, constants::ALPHA, constants::RGB),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_copy_tex_image_format(
                GlApi::WebGl1,
                constants::ALPHA,
                constants::LUMINANCE_ALPHA
            ),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_copy_tex_image_format(GlApi::WebGl1, constants::ALPHA, constants::ALPHA),
            Ok(())
        );
        assert_eq!(
            validate_copy_tex_image_format(GlApi::WebGl1, constants::LUMINANCE, constants::RGB),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_copy_tex_image_format(GlApi::WebGl1, constants::LUMINANCE, constants::ALPHA),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_copy_tex_image_format(
                GlApi::WebGl1,
                constants::LUMINANCE,
                constants::LUMINANCE
            ),
            Ok(())
        );
        assert_eq!(
            validate_copy_tex_image_format(GlApi::WebGl1, constants::R8, constants::LUMINANCE),
            Ok(())
        );
    }

    #[test]
    fn copy_tex_image_webgl1_invalid_dst_and_src() {
        for dst in [
            0x8054,
            constants::DEPTH_COMPONENT,
            constants::DEPTH_STENCIL,
            constants::DEPTH_COMPONENT16,
            constants::DEPTH24_STENCIL8,
            constants::SRGB8_ALPHA8,
            constants::R8,
            constants::RGB565,
            constants::RED,
            constants::RG,
            constants::STENCIL_INDEX8,
        ] {
            assert_eq!(
                validate_copy_tex_image_format(GlApi::WebGl1, constants::RGBA, dst),
                Err(constants::INVALID_ENUM),
                "dst {dst:#x}"
            );
        }
        assert_eq!(
            validate_copy_tex_image_format(GlApi::WebGl1, 0x1234, constants::RGBA),
            Err(constants::INVALID_OPERATION)
        );
        assert_eq!(
            validate_copy_tex_image_format(
                GlApi::WebGl1,
                constants::DEPTH_COMPONENT16,
                constants::RGBA
            ),
            Err(constants::INVALID_OPERATION)
        );
    }

    #[test]
    fn copy_tex_image_webgl2_table_3_16() {
        let ok = [
            (constants::RGBA8, constants::RGBA8),
            (constants::RGBA8, constants::RGB8),
            (constants::RGBA8, constants::RG8),
            (constants::RGBA8, constants::R8),
            (constants::RGBA8, constants::RGBA),
            (constants::RGBA8, constants::RGB),
            (constants::RGBA8, constants::LUMINANCE),
            (constants::RGBA8, constants::LUMINANCE_ALPHA),
            (constants::RGBA8, constants::ALPHA),
            (constants::RGBA, constants::RGBA8),
            (constants::RGBA, constants::RGB8),
            (constants::RGBA, constants::RGBA),
            (constants::SRGB8_ALPHA8, constants::SRGB8_ALPHA8),
            (constants::SRGB8_ALPHA8, constants::SRGB8),
            (constants::RGBA16F, constants::RGBA16F),
            (constants::RGBA16F, constants::RGB16F),
            (constants::RGBA16F, constants::RG16F),
            (constants::RGBA16F, constants::R16F),
            (constants::RGBA32F, constants::RGBA32F),
            (constants::RGBA32F, constants::RGB32F),
            (constants::RGBA32F, constants::RG32F),
            (constants::RGBA32F, constants::R32F),
            (constants::RGBA16F, constants::RGBA),
            (constants::RGBA32I, constants::RGBA32I),
            (constants::RGBA32I, constants::RGB32I),
            (constants::RGBA32I, constants::RG32I),
            (constants::RGBA32I, constants::R32I),
            (constants::R32I, constants::R32I),
            (constants::RGBA32UI, constants::RGBA32UI),
            (constants::RGBA32UI, constants::RGB32UI),
            (constants::RGBA32UI, constants::RG32UI),
            (constants::RGBA32UI, constants::R32UI),
            (constants::R11F_G11F_B10F, constants::R11F_G11F_B10F),
            (constants::RGB9_E5, constants::RGB9_E5),
            (constants::RGB10_A2UI, constants::RGB10_A2UI),
            (constants::R8_SNORM, constants::R8_SNORM),
            (constants::RGB8, constants::RGB),
            (constants::RGB8, constants::RGB8),
            (constants::RG8, constants::R8),
        ];
        for (src, dst) in ok {
            assert_eq!(
                validate_copy_tex_image_format(GlApi::WebGl2, src, dst),
                Ok(()),
                "copy src={src:#x} dst={dst:#x}"
            );
        }
    }

    #[test]
    fn copy_tex_image_webgl2_rejects_mismatches() {
        let bad = [
            (constants::RGBA8, constants::RGB565),
            (constants::RGBA8, constants::RGBA4),
            (constants::RGBA8, constants::RGB5_A1),
            (constants::RGBA8, constants::RGB10_A2),
            (constants::RGBA8, constants::RGBA8_SNORM),
            (constants::RGBA8, constants::R8_SNORM),
            (constants::RGBA8, constants::SRGB8_ALPHA8),
            (constants::SRGB8_ALPHA8, constants::RGBA8),
            (constants::RGBA8, constants::RGBA8I),
            (constants::RGBA8, constants::RGBA8UI),
            (constants::RGBA8, constants::RGBA16F),
            (constants::RGBA8, constants::RGBA32F),
            (constants::RGB8, constants::RGBA8),
            (constants::RGB8, constants::RGBA),
            (constants::RG8, constants::RGBA8),
            (constants::R8, constants::RG8),
            (constants::RG16F, constants::RGBA16F),
            (constants::RGBA16F, constants::RGBA32F),
            (constants::RGBA32I, constants::RGBA32UI),
            (constants::RGBA32I, constants::RGBA16I),
            (constants::RGBA32I, constants::RGBA8I),
            (constants::R32I, constants::RGBA32I),
            (constants::RGBA32I, constants::RGBA),
            (constants::R8_SNORM, constants::RGBA),
            (constants::RGB10_A2UI, constants::RGBA8UI),
            (constants::RGBA8, constants::SRGB8),
            (constants::SRGB8, constants::RGBA8),
            (constants::R8_SNORM, constants::LUMINANCE),
            (constants::DEPTH_COMPONENT16, constants::RGBA8),
        ];
        for (src, dst) in bad {
            assert_eq!(
                validate_copy_tex_image_format(GlApi::WebGl2, src, dst),
                Err(constants::INVALID_OPERATION),
                "bad copy src={src:#x} dst={dst:#x}"
            );
        }
        assert_eq!(
            validate_copy_tex_image_format(GlApi::WebGl2, 0x1234, constants::RGBA8),
            Err(constants::INVALID_OPERATION)
        );
    }

    #[test]
    fn copy_tex_image_webgl2_invalid_dst() {
        for dst in [
            0x8054,
            constants::DEPTH_COMPONENT,
            constants::DEPTH_STENCIL,
            constants::DEPTH_COMPONENT16,
            constants::DEPTH_COMPONENT24,
            constants::DEPTH_COMPONENT32F,
            constants::DEPTH24_STENCIL8,
            constants::DEPTH32F_STENCIL8,
            constants::STENCIL_INDEX8,
            constants::RED,
            constants::RG,
            constants::RED_INTEGER,
            constants::RG_INTEGER,
            constants::RGB_INTEGER,
            constants::RGBA_INTEGER,
            constants::SRGB_EXT,
            constants::SRGB_ALPHA_EXT,
        ] {
            assert_eq!(
                validate_copy_tex_image_format(GlApi::WebGl2, constants::RGBA8, dst),
                Err(constants::INVALID_ENUM),
                "dst {dst:#x}"
            );
        }
    }
}
