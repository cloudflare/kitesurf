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

mod affine_blend;
mod basic;
mod frag_depth_final;
mod lines_tiling;
mod native_hiz;
mod points_mrt;
mod sampled_untested;
mod sort_discard;

#[allow(unused_imports)]
use self::affine_blend::*;
#[allow(unused_imports)]
use self::basic::*;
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

/// Renders one triangle draw, optionally forcing the VM to shade the reference.
pub(super) fn render_program(
    prog: &CompiledProgram,
    st: &DrawState,
    verts: &[ClipVertex],
    w: u32,
    h: u32,
    force_vm: bool,
) -> RenderTarget {
    let mut t = target(w, h);
    let mut raster = Rasterizer::new();
    raster.set_force_vm(force_vm);
    let mut vm = ShaderVm::new();
    raster.draw_primitives(
        PrimitiveMode::Triangles,
        verts,
        prog,
        &[],
        &NullSampler,
        st,
        &mut t,
        &mut vm,
    );
    t
}
