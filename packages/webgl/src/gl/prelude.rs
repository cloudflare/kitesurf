// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared imports and sibling-module re-exports for the `gl` submodules.

pub(super) use super::attrib::*;
pub(super) use super::constants;
pub(super) use super::format_validation;
pub(super) use super::state::*;
pub(super) use super::transform_feedback::*;
pub(super) use super::types::*;
pub(super) use super::vertex::*;

pub(super) use std::collections::HashMap;
pub(super) use std::hash::{BuildHasher, Hasher};
pub(super) use std::mem::size_of;

pub(super) use super::program_slab::StringSlab;
pub(super) use super::source_pack::PackedSource;

pub(super) use crate::draw_state::{
    ClipVertex, ClipVerts, CullMode, DrawState, FrontFace, PrimitiveMode, CLIP_HEADER_FLOATS,
};
pub(super) use crate::math::{Lane16, Lane4};
pub(super) use crate::raster::{NativeFragKernel, Rasterizer};
pub(super) use crate::shader::extensions::ShaderExtensions;
pub(super) use crate::shader::glsl;
pub(super) use crate::shader::ir::{
    vert_out, AttribDesc, CompiledShader, GlApi, GlType, Op, RawShader, ShaderReflection,
    ShaderStage, UniformDesc, VaryingDesc, MAX_ATTRIB_SLOTS, MAX_MRT_OUTPUTS, MAX_SAMPLERS,
    MAX_VARYING_SLOTS,
};
pub(super) use crate::shader::link::{self, LinkedProgram};
pub(super) use crate::shader::opt;
pub(super) use crate::shader::vm::{ShaderVm, VertexBuiltins};
pub(super) use crate::shader::vs_fast::{VsFastKernel, VsFastPlan, VsFastScratch};
pub(super) use crate::shader::CompiledProgram;
pub(super) use crate::target::{
    BlendState, ColorFormat, ColorPlane, DepthState, Rect, RenderTarget, StencilState,
    MAX_TARGET_DIM,
};
pub(super) use crate::texture::{
    BoundSamplers, CompressedFormat, FilterMode, MipFilterMode, SamplerState, TexDataType,
    TexFormat, Texture, TextureTarget, UnpackParams, WrapMode, MAX_TEXTURE_DIM,
};

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
pub(super) use core::arch::wasm32::{
    f32x4, f32x4_ge, f32x4_lt, f32x4_splat, i32x4_add, i32x4_eq, i32x4_lt, i32x4_ne, i32x4_shl,
    i32x4_splat, i64x2, i64x2_extract_lane, i8x16_bitmask, u16x8_narrow_i32x4,
    u32x4_extend_low_u16x8, u32x4_shr, v128_and, v128_bitselect, v128_or,
};
