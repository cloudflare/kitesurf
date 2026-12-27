// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::shader::compile_and_link;
use crate::shader::ir::{GlApi, NullSampler};
use crate::target::{
    BlendEquation, BlendFactor, BlendState, ColorPlane, CompareFunc, DepthState, StencilFace,
    StencilOp, StencilState,
};
use crate::texture::{
    BoundSamplers, MipFilterMode, SamplerState, TexDataType, TexFormat, Texture, TextureTarget,
    UnpackParams, WrapMode,
};

mod affine_blend;
mod basic;
mod cache_vrs;
mod discontinuous_vrs;
mod frag_depth_final;
mod lines_tiling;
mod native_hiz;
mod points_mrt;
mod sampled_untested;
mod sort_discard;
mod vrs_coarse;
mod vrs_sampled;

#[allow(unused_imports)]
use self::affine_blend::*;
#[allow(unused_imports)]
use self::basic::*;
#[allow(unused_imports)]
use self::cache_vrs::*;
#[allow(unused_imports)]
use self::discontinuous_vrs::*;
#[allow(unused_imports)]
use self::frag_depth_final::*;
#[allow(unused_imports)]
use self::lines_tiling::*;
#[allow(unused_imports)]
use self::native_hiz::*;
#[allow(unused_imports)]
use self::points_mrt::*;
#[allow(unused_imports)]
use self::sampled_untested::*;
#[allow(unused_imports)]
use self::sort_discard::*;
#[allow(unused_imports)]
use self::vrs_coarse::*;
#[allow(unused_imports)]
use self::vrs_sampled::*;
