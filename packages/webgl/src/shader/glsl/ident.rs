// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! User-declared identifier checks: reserved words, reserved prefixes and length limits.

use super::Version;

/// Standard preprocessor macros that keep their leading double underscore.
pub(super) fn is_builtin_macro(name: &str) -> bool {
    matches!(name, "__LINE__" | "__FILE__" | "__VERSION__")
}

/// Rejects a user declaration name that GLSL ES or WebGL reserves.
pub(super) fn validate_user_ident(
    name: &str,
    version: Version,
    limit: usize,
) -> Result<(), String> {
    if name.len() > limit {
        return Err(format!(
            "identifier '{name}' is longer than {limit} characters"
        ));
    }
    if name.starts_with("gl_") || name.starts_with("webgl_") || name.starts_with("_webgl") {
        return Err(format!(
            "identifier '{name}' uses a prefix reserved by GLSL or WebGL"
        ));
    }
    if name.starts_with("__") && !is_builtin_macro(name) {
        return Err(format!(
            "identifier '{name}' uses a prefix reserved by GLSL"
        ));
    }
    if is_es1_keyword(name)
        || is_es1_reserved(name)
        || (version == Version::Essl300 && (is_es3_keyword(name) || is_es3_reserved(name)))
    {
        return Err(format!(
            "'{name}' is a reserved word and cannot be used as an identifier"
        ));
    }
    Ok(())
}

fn is_es1_keyword(name: &str) -> bool {
    matches!(
        name,
        "attribute"
            | "const"
            | "uniform"
            | "varying"
            | "break"
            | "continue"
            | "do"
            | "for"
            | "while"
            | "if"
            | "else"
            | "in"
            | "out"
            | "inout"
            | "float"
            | "int"
            | "void"
            | "bool"
            | "true"
            | "false"
            | "lowp"
            | "mediump"
            | "highp"
            | "precision"
            | "invariant"
            | "discard"
            | "return"
            | "mat2"
            | "mat3"
            | "mat4"
            | "vec2"
            | "vec3"
            | "vec4"
            | "ivec2"
            | "ivec3"
            | "ivec4"
            | "bvec2"
            | "bvec3"
            | "bvec4"
            | "sampler2D"
            | "samplerCube"
            | "struct"
    )
}

fn is_es1_reserved(name: &str) -> bool {
    matches!(
        name,
        "asm"
            | "class"
            | "union"
            | "enum"
            | "typedef"
            | "template"
            | "this"
            | "packed"
            | "goto"
            | "switch"
            | "default"
            | "inline"
            | "noinline"
            | "volatile"
            | "public"
            | "static"
            | "extern"
            | "external"
            | "interface"
            | "flat"
            | "long"
            | "short"
            | "double"
            | "half"
            | "fixed"
            | "unsigned"
            | "superp"
            | "input"
            | "output"
            | "hvec2"
            | "hvec3"
            | "hvec4"
            | "dvec2"
            | "dvec3"
            | "dvec4"
            | "fvec2"
            | "fvec3"
            | "fvec4"
            | "sampler1D"
            | "sampler3D"
            | "sampler1DShadow"
            | "sampler2DShadow"
            | "sampler2DRect"
            | "sampler3DRect"
            | "sampler2DRectShadow"
            | "sizeof"
            | "cast"
            | "namespace"
            | "using"
    )
}

fn is_es3_keyword(name: &str) -> bool {
    matches!(
        name,
        "layout"
            | "centroid"
            | "smooth"
            | "precise"
            | "case"
            | "uint"
            | "uvec2"
            | "uvec3"
            | "uvec4"
            | "mat2x2"
            | "mat2x3"
            | "mat2x4"
            | "mat3x2"
            | "mat3x3"
            | "mat3x4"
            | "mat4x2"
            | "mat4x3"
            | "mat4x4"
            | "sampler2DArray"
            | "samplerCubeShadow"
            | "sampler2DArrayShadow"
            | "isampler2D"
            | "isampler3D"
            | "isamplerCube"
            | "isampler2DArray"
            | "usampler2D"
            | "usampler3D"
            | "usamplerCube"
            | "usampler2DArray"
    )
}

fn is_es3_reserved(name: &str) -> bool {
    matches!(
        name,
        "coherent"
            | "restrict"
            | "readonly"
            | "writeonly"
            | "resource"
            | "atomic_uint"
            | "noperspective"
            | "patch"
            | "sample"
            | "subroutine"
            | "common"
            | "partition"
            | "active"
            | "filter"
            | "image1D"
            | "iimage1D"
            | "uimage1D"
            | "image2D"
            | "iimage2D"
            | "uimage2D"
            | "image3D"
            | "iimage3D"
            | "uimage3D"
            | "image2DRect"
            | "iimage2DRect"
            | "uimage2DRect"
            | "image1DShadow"
            | "image2DShadow"
            | "image1DArrayShadow"
            | "image2DArrayShadow"
            | "imageCube"
            | "iimageCube"
            | "uimageCube"
            | "imageBuffer"
            | "iimageBuffer"
            | "uimageBuffer"
            | "image1DArray"
            | "iimage1DArray"
            | "uimage1DArray"
            | "image2DArray"
            | "iimage2DArray"
            | "uimage2DArray"
            | "imageCubeArray"
            | "iimageCubeArray"
            | "uimageCubeArray"
            | "image2DMS"
            | "iimage2DMS"
            | "uimage2DMS"
            | "image2DMSArray"
            | "iimage2DMSArray"
            | "uimage2DMSArray"
            | "sampler1DArray"
            | "sampler1DArrayShadow"
            | "isampler1D"
            | "isampler1DArray"
            | "usampler1D"
            | "usampler1DArray"
            | "sampler2DMS"
            | "isampler2DMS"
            | "usampler2DMS"
            | "sampler2DMSArray"
            | "isampler2DMSArray"
            | "usampler2DMSArray"
            | "samplerBuffer"
            | "isamplerBuffer"
            | "usamplerBuffer"
            | "samplerCubeArray"
            | "samplerCubeArrayShadow"
            | "isamplerCubeArray"
            | "usamplerCubeArray"
            | "isampler2DRect"
            | "usampler2DRect"
    )
}
