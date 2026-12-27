// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::*;
use crate::shader::ir::{Op, VecBinOp, VecUnOp};
use crate::shader::vm::fast_op::{FastOp, Tag};

/// `SubMin`/`SubMax` immediate markers in `shader::vm::fast_op::vec_ops`; these fuse a `step`
/// or comparison into the pair, unlike the plain sub/min/max and sqrt markers.
const FAST_SUB_MIN_STEP: u16 = 0x0200;
const FAST_SUB_MIN_CMP: u16 = 0x0400;
const FAST_SUB_MAX_STEP: u16 = 0x0400;

/// True when a wide op encodes a comparison, selection, mask, branch, discard, or discontinuous
/// math step that can jump across a 2x2 quad. Textured shaders may keep branchless ordered
/// selects, whose lane-independent filtering keeps a quad-centre sample safe.
fn op_breaks_vrs(op: &Op, allow_branchless_select: bool) -> bool {
    match op {
        Op::Lt { .. }
        | Op::Le { .. }
        | Op::Gt { .. }
        | Op::Ge { .. }
        | Op::Select { .. }
        | Op::VecSelect { .. } => !allow_branchless_select,
        Op::Eq { .. }
        | Op::Ne { .. }
        | Op::Step { .. }
        | Op::Smoothstep { .. }
        | Op::And { .. }
        | Op::Or { .. }
        | Op::Not { .. }
        | Op::VecMaskedMov { .. }
        | Op::VecMaskedFmaddS { .. }
        | Op::MaskedMov { .. }
        | Op::MaskedClearIf { .. }
        | Op::MaskedAdd { .. }
        | Op::MaskedSub { .. }
        | Op::MaskedMul { .. }
        | Op::MaskedMulAdd { .. }
        | Op::Jump { .. }
        | Op::LoopPush { .. }
        | Op::LoopLt { .. }
        | Op::LoopLtAnd { .. }
        | Op::LoopEnd { .. }
        | Op::MaskPush { .. }
        | Op::IfCmp { .. }
        | Op::MaskElse { .. }
        | Op::MaskPop
        | Op::ExitIf { .. }
        | Op::ExitIfCmp { .. }
        | Op::EndIfExit { .. }
        | Op::Discard
        | Op::Mod { .. }
        | Op::FloorMod { .. }
        | Op::Floor { .. }
        | Op::Fract { .. }
        | Op::Sign { .. }
        | Op::Trunc { .. }
        | Op::Ceil { .. }
        | Op::Round { .. }
        | Op::ArgDot3 { .. }
        | Op::Sample2DShadow { .. }
        | Op::SampleCubeShadow { .. }
        | Op::Sample2DArrayShadow { .. }
        | Op::VecBin {
            op: VecBinOp::Step | VecBinOp::StepR,
            ..
        }
        | Op::VecBinS {
            op: VecBinOp::Step | VecBinOp::StepR,
            ..
        }
        | Op::VecUn {
            op: VecUnOp::Floor | VecUnOp::Fract,
            ..
        } => true,
        _ => false,
    }
}

/// True when a packed fast op encodes a comparison, selection, mask, branch, discard, or
/// discontinuous math step whose result can jump across a 2x2 quad, so quad-centre sampling
/// could move a boundary relative to the per-pixel path. Unknown tags stay conservative.
fn fast_op_breaks_vrs(op: FastOp, slow_ops: &[Op], allow_branchless_select: bool) -> bool {
    match op.tag() {
        Tag::Lt
        | Tag::Le
        | Tag::Gt
        | Tag::Ge
        | Tag::Select
        | Tag::VecSelect
        | Tag::GtGt
        | Tag::DivLt => !allow_branchless_select,
        Tag::Slow | Tag::Sample | Tag::RareMath => slow_ops
            .get(op.imm() as usize)
            .is_none_or(|slow| op_breaks_vrs(slow, allow_branchless_select)),
        Tag::Eq
        | Tag::Ne
        | Tag::Step
        | Tag::And
        | Tag::Or
        | Tag::Not
        | Tag::VecMaskedMov
        | Tag::VecMaskedFmaddS
        | Tag::MaskedMov
        | Tag::MaskedAdd
        | Tag::MaskedSub
        | Tag::MaskedMul
        | Tag::MaskedMulAdd
        | Tag::MaskedClearIf
        | Tag::Jump
        | Tag::LoopPush
        | Tag::LoopLt
        | Tag::LoopLtAnd
        | Tag::LoopEnd
        | Tag::MaskPush
        | Tag::IfCmp
        | Tag::MaskElse
        | Tag::MaskPop
        | Tag::ExitIf
        | Tag::ExitIfCmp
        | Tag::EndIfExit
        | Tag::Discard
        | Tag::IfCmpMov
        | Tag::MaskElseAdd
        | Tag::EndIfExitMul
        | Tag::OrMaskedClearIf
        | Tag::MaskPopMaskedAdd
        | Tag::MaskPopIfCmp
        | Tag::MaskPopMaskedAddLoopEnd
        | Tag::MaskElseAddPop
        | Tag::MaskedMov2
        | Tag::MaskPushMov
        | Tag::MaskPushMov2
        | Tag::MulMulAddExitVecBin2
        | Tag::MaskedAddMaskPopMaskedAddLoopEnd
        | Tag::SubMulMaskedAddChain
        | Tag::LoopEscapeChain
        | Tag::Floor
        | Tag::Fract
        | Tag::Mod
        | Tag::FloorMod
        | Tag::Trunc
        | Tag::Smoothstep
        | Tag::MulFract
        | Tag::VecFmaddFloorFract
        | Tag::MulAddUnaryMulFract
        | Tag::ScalarSinChain
        | Tag::MulMaskedMulAdd
        | Tag::MaskedAddMaskedMulAdd
        | Tag::ArgDot3
        | Tag::ArgDot3VecFmsub
        | Tag::ArgDot3VecFmsub2
        | Tag::Sample2DShadow => true,
        Tag::VecUn => {
            let code = op.e();
            code == VecUnOp::Floor as u8 || code == VecUnOp::Fract as u8
        }
        Tag::VecBin | Tag::VecBinS => {
            let code = op.e();
            code == VecBinOp::Step as u8 || code == VecBinOp::StepR as u8
        }
        Tag::SubMin => {
            (op.imm() & FAST_SUB_MIN_STEP != 0)
                || (!allow_branchless_select && op.imm() & FAST_SUB_MIN_CMP != 0)
        }
        Tag::SubMax => op.imm() & FAST_SUB_MAX_STEP != 0,
        Tag::Sample2D
        | Tag::Sample2DLod
        | Tag::TexelFetch2D
        | Tag::UnaryMath
        | Tag::SinCos
        | Tag::BinaryMath
        | Tag::BitBin
        | Tag::LoadBuiltin
        | Tag::LoadInput
        | Tag::StoreOutput
        | Tag::VecLoadInput
        | Tag::VecStoreOutput
        | Tag::LoadConst
        | Tag::LoadUniformIndexed
        | Tag::LoadRegIndexed
        | Tag::Mov
        | Tag::Add
        | Tag::Sub
        | Tag::Mul
        | Tag::MulAdd
        | Tag::Div
        | Tag::Neg
        | Tag::Min
        | Tag::Max
        | Tag::Clamp
        | Tag::Sqrt
        | Tag::Rsqrt
        | Tag::Abs
        | Tag::Dot3
        | Tag::ReduceDot3
        | Tag::Norm3
        | Tag::VecMov
        | Tag::VecFmaddS
        | Tag::VecFmadd
        | Tag::VecFmsubS
        | Tag::ReturnVec4
        | Tag::VecMixS
        | Tag::VecClampS
        | Tag::UniformSpan
        | Tag::Reflect3
        | Tag::Cross3
        | Tag::SubMulAdd
        | Tag::MulAddUnary
        | Tag::SubMul
        | Tag::MulMax
        | Tag::AddMul
        | Tag::MulMulAdd
        | Tag::Mul2
        | Tag::MulAddMulAdd
        | Tag::MaxMin
        | Tag::Deriv
        | Tag::SubMulAddFast
        | Tag::SubDivClamp
        | Tag::VecBinSMulSub
        | Tag::SqrtMulMulAdd
        | Tag::VecBinSMulMul
        | Tag::SubMulAddChain
        | Tag::VecBinSmoothU
        | Tag::VecBinSMulAddS
        | Tag::LoadInputStoreOutput
        | Tag::MulChain3
        | Tag::Vec3SubNorm3
        | Tag::VecLoadInputReturnVec4
        | Tag::VecBinNorm3
        | Tag::Dot3Max
        | Tag::SampleCubeLod
        | Tag::SampleCube
        | Tag::TextureSize2D => false,
        _ => true,
    }
}

/// True when the fragment program has no comparison, selection, mask, branch, discard, or
/// discontinuous math step that a 2x2 quad-centre sample could shift from per-pixel shading.
/// Branchless ordered selects are allowed when the shader samples a linear-filtered texture.
fn fragment_vrs_eligible(program: &crate::shader::CompiledProgram) -> bool {
    let fs = &program.fs;
    let allow_branchless_select = fs.reflection.sampler_count > 0;
    if let Some(ops) = fs.fast_ops.as_deref() {
        return !ops
            .iter()
            .any(|op| fast_op_breaks_vrs(*op, &fs.ops, allow_branchless_select));
    }
    !fs.ops
        .iter()
        .any(|op| op_breaks_vrs(op, allow_branchless_select))
}

/// Draw-invariant tile-path flags, evaluated once per draw by `Raster::run` so the
/// per-tile dispatch never re-reads the draw state or recomputes them for every tile.
#[derive(Clone, Copy)]
pub(super) struct TileMode {
    flags: u32,
}

impl TileMode {
    const FAST_SOLID: u32 = 1 << 0;
    const FAST_OPAQUE_DISCARD: u32 = 1 << 2;
    const OPAQUE_UNTESTED: u32 = 1 << 3;
    const NATIVE_OPAQUE: u32 = 1 << 4;
    const READ_ONLY_ZLESS: u32 = 1 << 5;
    const DEPTH_ONLY: u32 = 1 << 6;
    const BLEND_UNTESTED: u32 = 1 << 7;
    const F32_UNTESTED: u32 = 1 << 8;
    const MRT_OPAQUE_ZLESS: u32 = 1 << 9;
    const COLOR_ONLY: u32 = 1 << 10;
    const PERSISTENT: u32 = 1 << 11;
    const HIZ_TRACK: u32 = 1 << 12;
    const OPAQUE_CONST: u32 = 1 << 13;
    const LEQUAL: u32 = 1 << 14;
    const VRS_COARSE: u32 = 1 << 15;
    const FAST_OPAQUE_NOT_EQUAL: u32 = 1 << 16;
    const FRAG_DEPTH_UNTESTED: u32 = 1 << 17;
    const BLEND_ZLESS: u32 = 1 << 18;
    const STENCIL_ON: u32 = 1 << 19;
    const SAMPLED_OPAQUE: u32 = 1 << 20;
    const HIZ_REJECTABLE: u32 = 1 << 21;
    const READ_ONLY_SHIFT: u32 = 22;
    const PERSIST_WRITE_DEPTH: u32 = 1 << 24;
    const MONOTONE_DEPTH: u32 = 1 << 25;

    #[inline(always)]
    fn has(self, bit: u32) -> bool {
        self.flags & bit != 0
    }

    #[inline(always)]
    fn any(self, mask: u32) -> bool {
        self.flags & mask != 0
    }

    #[inline(always)]
    fn read_only_code(self) -> usize {
        (((self.flags >> Self::READ_ONLY_SHIFT) & 0x3) as usize).min(2)
    }

    fn new(r: &Raster<'_>) -> Self {
        let ctx = r.ctx;
        let caps = ctx.draw_caps();
        let cache = r.cache.is_some();
        let fast_solid = cache && ctx.fast_solid_or_stencil();
        // Blended, untested draws need no per-quad depth work, so they share the cheap
        // coverage loop; unlike opaque draws they must still load the destination color.
        let blend_untested = r.blend_fast != BlendFastKind::None && !ctx.state.depth.test_enabled;
        // Float draws bypass the cache, so their opaque and additive passes share the
        // untested walk too while no depth test is active.
        let f32_untested = r.f32_flush_kind != 0 && !ctx.state.depth.test_enabled;
        #[cfg(test)]
        let f32_untested = f32_untested && !r.force_vrs_generic;
        // Opaque depth-tested MRT draws without a cache still share the SIMD early-Z walk,
        // testing against the target depth plane and letting `flush_mrt` batch the writes.
        let mrt_opaque_zless = ctx.color_outputs > 1
            && ctx.writes_color
            && caps.can_early_z
            && caps.no_stencil
            && caps.no_blend
            && caps.full_color_mask
            && ctx.has_depth
            && !caps.no_depth_test
            && matches!(
                ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            );
        let sampled_opaque = cache
            && ctx.opaque_direct_color
            && matches!(ctx.fast_color, Some(TrivialFragment::Sampled2D { .. }));
        // The untested opaque path touches color only, so a lone full-tile triangle can
        // shade into an unloaded tile and store it back without a 4 KB color load.
        let color_only = ctx.cache.color
            && !ctx.cache.depth_load
            && !ctx.cache.depth_store
            && !ctx.cache.stencil_load
            && !ctx.cache.stencil_store;
        let hiz_track =
            !caps.no_depth_test && ctx.state.depth.write_mask && caps.can_early_z && cache;
        #[cfg(test)]
        let persistent = r.persistent_hiz;
        #[cfg(not(test))]
        let persistent = true;
        let read_only_code = match ctx.state.depth.func {
            CompareFunc::Equal => READ_ONLY_EQUAL,
            CompareFunc::Greater => READ_ONLY_GREATER,
            _ => READ_ONLY_GEQUAL,
        };
        let mut flags = 0u32;
        if fast_solid {
            flags |= Self::FAST_SOLID;
        }
        if r.fast_opaque_discard {
            flags |= Self::FAST_OPAQUE_DISCARD;
        }
        if r.opaque_untested {
            flags |= Self::OPAQUE_UNTESTED;
        }
        if r.native_opaque {
            flags |= Self::NATIVE_OPAQUE;
        }
        if r.read_only_zless {
            flags |= Self::READ_ONLY_ZLESS;
        }
        if r.depth_only {
            flags |= Self::DEPTH_ONLY;
        }
        if blend_untested {
            flags |= Self::BLEND_UNTESTED;
        }
        if f32_untested {
            flags |= Self::F32_UNTESTED;
        }
        if mrt_opaque_zless {
            flags |= Self::MRT_OPAQUE_ZLESS;
        }
        if color_only {
            flags |= Self::COLOR_ONLY;
        }
        if persistent {
            flags |= Self::PERSISTENT;
        }
        if hiz_track {
            flags |= Self::HIZ_TRACK;
        }
        if r.opaque_const {
            flags |= Self::OPAQUE_CONST;
        }
        if r.lequal {
            flags |= Self::LEQUAL;
        }
        if r.vrs_coarse {
            flags |= Self::VRS_COARSE;
        }
        if r.fast_opaque && ctx.state.depth.func != CompareFunc::Equal {
            flags |= Self::FAST_OPAQUE_NOT_EQUAL;
        }
        if ctx.frag_depth
            && !ctx.state.stencil.enabled
            && ctx.writes_color
            && ctx.color_outputs == 1
            && ctx.state.draw_buffers[0] == Some(0)
        {
            flags |= Self::FRAG_DEPTH_UNTESTED;
        }
        if r.blend_fast != BlendFastKind::None
            && ctx.has_depth
            && !ctx.frag_depth
            && ctx.state.depth.test_enabled
            && matches!(
                ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
        {
            flags |= Self::BLEND_ZLESS;
        }
        if ctx.state.stencil.enabled {
            flags |= Self::STENCIL_ON;
        }
        if sampled_opaque {
            flags |= Self::SAMPLED_OPAQUE;
        }
        if r.hiz_rejectable() {
            flags |= Self::HIZ_REJECTABLE;
        }
        flags |= u32::from(read_only_code) << Self::READ_ONLY_SHIFT;
        if r.flush_write_depth {
            flags |= Self::PERSIST_WRITE_DEPTH;
        }
        if matches!(
            ctx.state.depth.func,
            CompareFunc::Less | CompareFunc::Lequal
        ) {
            flags |= Self::MONOTONE_DEPTH;
        }
        Self { flags }
    }
}

/// True when a triangle's clipped tile box fills a whole 4x4 super-quad on both axes, so one
/// coarse VRS group replaces four fine 2x2 quads.
#[inline(always)]
fn vrs_coarse_wide(min: [i32; 2], max: [i32; 2], tile: Rect) -> bool {
    let x0 = min[0].max(tile.x);
    let x1 = max[0].min(tile.x + tile.w);
    let y0 = min[1].max(tile.y);
    let y1 = max[1].min(tile.y + tile.h);
    x1 - x0 >= VRS_COARSE_MIN
        && y1 - y0 >= VRS_COARSE_MIN
        && (x1 - x0 >= VRS_COARSE_SPAN || y1 - y0 >= VRS_COARSE_SPAN)
}

impl<'a> Raster<'a> {
    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new(
        ctx: &'a mut DrawCtx<'a>,
        tris: &'a [PreparedTri],
        vary: &'a [f32],
        batch: &'a mut Batch,
        target: &'a mut RenderTarget,
        cache: Option<&'a mut TileCache>,
        vm: &'a mut ShaderVm,
        native_kernel: Option<&'a NativeFragKernel>,
        hiz: &'a mut HizState,
        consts: &'a mut VrsConsts,
        tile: &'a mut Rect,
    ) -> Self {
        Self::new_allowing_nearest(
            ctx,
            tris,
            vary,
            batch,
            target,
            cache,
            vm,
            native_kernel,
            hiz,
            consts,
            tile,
            false,
        )
    }

    /// Shared body of [`Self::new`]; `vrs_nearest` allows VRS on `NEAREST` samplers.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn new_allowing_nearest(
        ctx: &'a mut DrawCtx<'a>,
        tris: &'a [PreparedTri],
        vary: &'a [f32],
        batch: &'a mut Batch,
        target: &'a mut RenderTarget,
        cache: Option<&'a mut TileCache>,
        vm: &'a mut ShaderVm,
        native_kernel: Option<&'a NativeFragKernel>,
        hiz: &'a mut HizState,
        consts: &'a mut VrsConsts,
        tile: &'a mut Rect,
        vrs_nearest: bool,
    ) -> Self {
        // Hot flushes assume each float plane is uniquely owned for the duration of the draw.
        for plane in target.colors.iter_mut().flatten() {
            plane.ensure_f32_unique();
        }
        let fast_opaque = cache.is_some() && !ctx.frag_depth && ctx.fast_opaque();
        let fast_opaque_discard = cache.is_some() && !ctx.frag_depth && ctx.fast_opaque_discard();
        let opaque_untested = cache.is_some() && ctx.fast_opaque_untested();
        let color_is_rgba32f = matches!(
            target.colors[0].as_ref(),
            Some(plane) if plane.format() == ColorFormat::Rgba32F
        );
        let f32_single = cache.is_none()
            && color_is_rgba32f
            && ctx.writes_color
            && ctx.color_outputs == 1
            && ctx.state.draw_buffers[0] == Some(0);
        let native_kernel = if cache.is_some() || f32_single {
            native_kernel
        } else {
            None
        };
        let native_color = native_kernel.is_some_and(|k| k.writes_color());
        let native_discard = native_kernel.is_some_and(|k| k.uses_discard());
        let single_color = ctx.writes_color
            && ctx.color_outputs == 1
            && !ctx.state.blend.enabled
            && ctx.state.color_mask == [true; 4]
            && ctx.state.draw_buffers[0] == Some(0);
        let native_opaque = cache.is_some()
            && native_color
            && !native_discard
            && single_color
            && ctx.has_depth
            && !ctx.state.stencil.enabled
            && ctx.state.depth.test_enabled
            && matches!(
                ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            );
        let native_pack = cache.is_some()
            && native_color
            && !native_discard
            && single_color
            && (native_opaque || !ctx.state.depth.test_enabled);
        let f32_opaque = f32_single
            && !ctx.uses_discard
            && !ctx.frag_depth
            && !ctx.state.stencil.enabled
            && !ctx.state.blend.enabled
            && ctx.state.color_mask == [true; 4];
        let f32_additive = f32_single
            && !ctx.uses_discard
            && !ctx.frag_depth
            && !ctx.state.stencil.enabled
            && ctx.state.blend.enabled
            && is_one_one_add_blend(&ctx.state.blend)
            && ctx.state.color_mask == [true; 4];
        let f32_flush_kind = if f32_opaque {
            1
        } else if f32_additive {
            2
        } else {
            0
        };
        let opaque_const = cache.is_some()
            && single_color
            && ctx.has_depth
            && !native_discard
            && !ctx.frag_depth
            && !ctx.state.stencil.enabled
            && ctx.state.depth.test_enabled
            && ctx.state.depth.write_mask
            && matches!(
                ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
            && (matches!(native_kernel, Some(NativeFragKernel::VaryingColor { .. }))
                || matches!(
                    ctx.fast_color,
                    Some(TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. })
                ));
        let blend_fast = if cache.is_some() && !ctx.frag_depth {
            ctx.blend_fast_kind()
        } else {
            BlendFastKind::None
        };
        let flush_depth_test = ctx.state.depth.test_enabled && ctx.has_depth;
        let flush_write_depth = flush_depth_test && ctx.state.depth.write_mask;
        let flush_depth_func = ctx.state.depth.func;
        let flush_alpha_or = if ctx.force_opaque_alpha {
            0xFF00_0000
        } else {
            0
        };
        let flush_vrs_2x2 = ctx.vrs_2x2;
        // A shader with derivatives or implicit-LOD sampling reads neighbouring quad lanes,
        // so it must keep the per-pixel path; the reflection flag survives compaction.
        let line_batch = ctx.line_batching
            && ctx.writes_color
            && ctx.fast_color.is_none()
            && native_kernel.is_none()
            && !ctx.program.fs.reflection.needs_quad_neighbours;
        let lequal = ctx.state.depth.func == CompareFunc::Lequal;
        let read_only_zless = cache.is_some()
            && !ctx.frag_depth
            && flush_depth_test
            && !ctx.state.stencil.enabled
            && !flush_write_depth
            && matches!(
                flush_depth_func,
                CompareFunc::Equal | CompareFunc::Greater | CompareFunc::Gequal
            )
            && (fast_opaque
                || (ctx.writes_color && ctx.uses_discard && discard_cached_commit(ctx))
                || blend_fast != BlendFastKind::None);
        let depth_only = cache.is_some()
            && !ctx.frag_depth
            && !ctx.writes_color
            && !ctx.uses_discard
            && !ctx.state.stencil.enabled
            && flush_write_depth
            && matches!(flush_depth_func, CompareFunc::Less | CompareFunc::Lequal);
        let need_inv_w =
            ctx.vary_stride != 0 || ctx.builtin_mask & (1 << builtin_id::FRAG_COORD_W) != 0;
        let needs_z = ctx.needs_depth || ctx.builtin_mask & (1 << builtin_id::FRAG_COORD_Z) != 0;
        let quad_path_a = !ctx.writes_color && !ctx.uses_discard && !ctx.frag_depth;
        let quad_generic = !quad_path_a && ctx.fast_color.is_none();
        let quad_trivial = matches!(
            ctx.fast_color,
            Some(TrivialFragment::ConstantColor(_) | TrivialFragment::UniformColor { .. })
        );
        let quad_skip_weights = !needs_z && (quad_path_a || quad_trivial);
        // 2x2 VRS covers the opaque, untested-opaque, and fast-blend tile paths whose flush
        // writes packed bytes. A quad-centre sample cannot reproduce discard, `gl_FragCoord`,
        // `gl_FragDepth`, explicit derivatives, or samplers needing exact texels or compare.
        let sampler_incompatible = if vrs_nearest {
            ctx.samplers.has_vrs_incompatible_sampler_allowing_nearest()
        } else {
            ctx.samplers.has_vrs_incompatible_sampler()
        };
        let vrs = ctx.vrs_2x2
            && ctx.color_outputs <= 1
            && ctx.writes_color
            && ctx.fast_color.is_none()
            && ctx.builtin_mask & FRAG_COORD_MASK == 0
            && !ctx.program.fs.uses_explicit_derivatives()
            && !sampler_incompatible
            && fragment_vrs_eligible(ctx.program)
            && ((cache.is_some()
                && !ctx.uses_discard
                && !ctx.frag_depth
                && (fast_opaque || opaque_untested || blend_fast != BlendFastKind::None))
                || (f32_single && (f32_opaque || f32_additive)));
        // A mipmapped draw whose `Sample2D` calls all read one varying UV pair computes analytic
        // per-lane LOD and stays on tight 2x2 VRS; any other mipmapped or dual-filter draw packs
        // as 4x4 super-quads of 2-pixel-spaced centres.
        let vrs_uv_slots = if vrs && cache.is_some() && ctx.samplers.any_mip_or_dual_filter() {
            ctx.program.fs.reflection.vrs_uv_slots.filter(|&(u, v)| {
                let (us, vs) = (usize::from(u), usize::from(v));
                us < ctx.vary_stride
                    && vs < ctx.vary_stride
                    && us < 64
                    && vs < 64
                    && (ctx.flat_mask & ((1u64 << us) | (1u64 << vs))) == 0
            })
        } else {
            None
        };
        let vrs_coarse = vrs
            && cache.is_some()
            && vrs_uv_slots.is_none()
            && !matches!(
                ctx.state.depth.func,
                CompareFunc::Equal | CompareFunc::Greater | CompareFunc::Gequal
            )
            && ctx.samplers.any_mip_or_dual_filter();
        // Without a depth test no depth write can happen, so the tile cache must not
        // load or store the depth plane for the untested opaque or blend paths.
        if ctx.fast_opaque_untested()
            || ((native_pack || blend_fast != BlendFastKind::None) && !ctx.state.depth.test_enabled)
        {
            ctx.cache.depth_load = false;
            ctx.cache.depth_store = false;
        }
        let ctx: &'a DrawCtx<'a> = ctx;
        let mut fast_2d = native_kernel.map_or(Fast2DTable::empty(), |k| {
            Fast2DTable::for_kernel(k, ctx.samplers)
        });
        if matches!(native_kernel, Some(NativeFragKernel::CompiledWasm(_))) {
            for (unit, slot) in batch.gale_descs.iter_mut().enumerate() {
                *slot = ctx.samplers.gale_tex2d_desc(unit as u8).unwrap_or_default();
            }
            fast_2d.gale_descs_ptr = batch.gale_descs.as_ptr() as usize;
            fast_2d.gale_deriv_scale = 1.0;
            let mut has_cube = false;
            for (unit, slot) in batch.gale_cube_descs.iter_mut().enumerate() {
                if let Some(desc) = ctx.samplers.gale_cube_desc(unit as u8) {
                    *slot = desc;
                    has_cube = true;
                } else {
                    slot.flags = 0;
                }
            }
            if has_cube {
                fast_2d.gale_cube_descs_ptr = batch.gale_cube_descs.as_ptr() as usize;
            }
        }
        hiz.written = [0; 16];
        hiz.written_z = [0.0; 16];
        hiz.tri_blocks = 0;
        hiz.tainted = false;
        Self {
            ctx,
            tris,
            vary,
            batch,
            target,
            cache,
            vm,
            hiz,
            consts,
            tile,
            zless: ZlessTri::default(),
            fast_2d,
            vm_ready: false,
            fast_opaque,
            fast_opaque_discard,
            opaque_untested,
            blend_fast,
            flush_depth_test,
            flush_write_depth,
            flush_depth_func,
            flush_alpha_or,
            flush_vrs_2x2,
            need_inv_w,
            needs_z,
            quad_path_a,
            quad_generic,
            quad_skip_weights,
            lequal,
            read_only_zless,
            depth_only,
            native_kernel,
            native_opaque,
            native_pack,
            f32_flush_kind,
            opaque_const,
            hiz_track: false,
            line_batch,
            vrs,
            vrs_coarse,
            vrs_uv_slots,
            tile_col_lo: 0,
            tile_col_hi: TILE_SIZE,
            #[cfg(test)]
            store_rows_written: 0,
            #[cfg(test)]
            color_rows_loaded: 0,
            #[cfg(test)]
            solid_path_tiles: 0,
            #[cfg(test)]
            discard_full_quads: 0,
            #[cfg(test)]
            vrs_quads_pushed: 0,
            #[cfg(test)]
            vrs_sub_quads: 0,
            #[cfg(test)]
            hiz_tiles_skipped: 0,
            #[cfg(test)]
            persistent_hiz: true,
            #[cfg(test)]
            force_scalar_frag_depth: false,
            #[cfg(test)]
            force_vrs_generic: false,
            #[cfg(test)]
            disable_col_clip: false,
            #[cfg(test)]
            direct_affine_quads: 0,
            #[cfg(test)]
            native_evals: 0,
            #[cfg(test)]
            f32_fast_flushes: 0,
            #[cfg(test)]
            rgba8_target_flushes: 0,
            #[cfg(test)]
            read_only_zless_quads: 0,
        }
    }

    #[inline(never)]
    #[cfg_attr(hotpath_wasm, hotpath::measure)]
    pub(super) fn run(&mut self, bin_tris: &[u32], bin_offsets: &[u32], tiles_x: i32) {
        if tiles_x <= 0 {
            return;
        }
        // Prefix offsets are nondecreasing, so a zero total means every bin is empty.
        if bin_offsets.last().copied().unwrap_or(0) == 0 {
            return;
        }
        let mode = TileMode::new(self);
        if mode.has(TileMode::SAMPLED_OPAQUE)
            && mode.has(TileMode::COLOR_ONLY)
            && self.ctx.state.sample_offset == [0.0, 0.0]
            && self.try_sampled_opaque_rect_blit()
        {
            return;
        }
        let mut tx = 0;
        let mut ty = 0;
        for pair in bin_offsets.windows(2) {
            let [start, end] = pair else { continue };
            let start = *start as usize;
            let end = *end as usize;
            let cur_tx = tx;
            let cur_ty = ty;
            tx += 1;
            if tx == tiles_x {
                tx = 0;
                ty += 1;
            }
            if start >= end {
                continue;
            }
            let Some(bin) = bin_tris.get(start..end) else {
                continue;
            };
            self.run_tile(bin, cur_tx, cur_ty, mode.flags);
        }
    }

    /// Rasterizes one tile's bin: loads its rows, walks the selected triangle path, then
    /// stores the dirty rows and updates the persistent Hi-Z bound.
    #[inline(never)]
    pub(super) fn run_tile(&mut self, bin: &[u32], tx: i32, ty: i32, flags: u32) {
        let mode = TileMode { flags };
        let tris = self.tris;
        let clip = self.ctx.clip;
        let width = self.target.width as i32;
        let height = self.target.height as i32;
        let tile = Rect {
            x: clip.x + tx * TILE_SIZE,
            y: clip.y + ty * TILE_SIZE,
            w: TILE_SIZE,
            h: TILE_SIZE,
        };
        *self.tile = tile;
        if let Some(cache) = self.cache.as_mut() {
            cache.reset_dirty();
        }
        self.hiz_track = false;
        self.hiz.tri_blocks = 0;
        self.hiz.tainted = false;
        // Only the rows and columns any binned triangle touches need loading and storing.
        let th = (height - tile.y).clamp(0, TILE_SIZE);
        let tw = (width - tile.x).clamp(0, TILE_SIZE);
        let y0 = tile.y;
        let y1 = y0 + th;
        let ylim = y0 + TILE_SIZE;
        let x0 = tile.x;
        let x1 = x0 + tw;
        let xlim = x0 + TILE_SIZE;
        let mut row_min = TILE_SIZE;
        let mut row_max = 0;
        let mut col_min = TILE_SIZE;
        let mut col_max = 0;
        for &t in bin {
            let Some(tri) = tris.get(t as usize) else {
                continue;
            };
            let lo = tri.min[1].max(y0).min(ylim) - y0;
            let hi = tri.max[1].min(y1).max(y0) - y0;
            if lo < row_min {
                row_min = lo;
            }
            if hi > row_max {
                row_max = hi;
            }
            let clo = tri.min[0].max(x0).min(xlim) - x0;
            let chi = tri.max[0].min(x1).max(x0) - x0;
            if clo < col_min {
                col_min = clo;
            }
            if chi > col_max {
                col_max = chi;
            }
        }
        if row_min >= row_max {
            return;
        }
        // A persisted 8x8 bound can prove the whole tile dead before any plane traffic.
        if mode.has(TileMode::PERSISTENT)
            && (tile.x & (TILE_SIZE - 1)) == 0
            && (tile.y & (TILE_SIZE - 1)) == 0
            && mode.has(TileMode::HIZ_REJECTABLE)
        {
            let tx = (tile.x / TILE_SIZE) as usize;
            let ty = (tile.y / TILE_SIZE) as usize;
            let has_hiz = if let Some(cache) = self.cache.as_mut() {
                match self.target.tile_hiz_max(tx, ty) {
                    Some(hiz) => {
                        cache.hiz_max = hiz;
                        true
                    }
                    None => false,
                }
            } else {
                false
            };
            let occluded = match self.cache.as_ref() {
                Some(cache) if has_hiz => self.bin_occluded(bin, tris, tile, &cache.hiz_max),
                _ => false,
            };
            if occluded {
                #[cfg(test)]
                {
                    self.hiz_tiles_skipped += 1;
                }
                return;
            }
        }
        let covers_tile = |t: u32| {
            tris.get(t as usize).is_some_and(|tri| {
                tri_covers_tile(tri, tile, clip, width, height)
                    || rect_covers_tile(tri, tile, clip, width, height)
            })
        };
        let sample_shifted = self.ctx.state.sample_offset != [0.0, 0.0];
        let skip_load = !sample_shifted
            && mode.has(TileMode::COLOR_ONLY)
            && ((mode.has(TileMode::OPAQUE_UNTESTED)
                && bin.len() == 1
                && bin.first().is_some_and(|&t| covers_tile(t)))
                || (mode.has(TileMode::SAMPLED_OPAQUE) && bin.iter().any(|&t| covers_tile(t))));
        // Clip plane traffic to the triangle span, aligned outward to quad or VRS blocks.
        #[cfg(test)]
        let force_full_cols = self.disable_col_clip;
        #[cfg(not(test))]
        let force_full_cols = false;
        let align = if self.vrs || mode.has(TileMode::VRS_COARSE) {
            4
        } else {
            2
        };
        let mut col_lo = col_min.max(0) & !(align - 1);
        let mut col_hi = ((col_max.max(0) + align - 1) & !(align - 1)).min(tw);
        if sample_shifted || force_full_cols || skip_load || col_lo >= col_hi {
            col_lo = 0;
            col_hi = tw;
        }
        self.tile_col_lo = col_lo;
        self.tile_col_hi = col_hi;
        if !skip_load {
            self.load_tile_rows(row_min, row_max, col_lo, col_hi, bin.len(), flags);
        } else if let Some(cache) = self.cache.as_mut() {
            // The full-tile overwrite writes every row, so no color load is needed.
            cache.loaded_color = u32::MAX;
        }
        if mode.has(TileMode::HIZ_TRACK) && self.cache.as_ref().is_some_and(|cache| cache.hiz_valid)
        {
            self.hiz.written = [0; 16];
            self.hiz.written_z = [0.0; 16];
        }
        if sample_shifted {
            // Multisample draws evaluate coverage and depth at the sample offset and
            // varyings at pixel center, so route through the generic walker.
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                self.tile_tri_generic(tri, tile);
            }
            self.flush();
        } else if mode.has(TileMode::VRS_COARSE) {
            // Coarse packing only pays when a triangle spans whole super-quads, so the
            // tile switches to the per-quad fast paths for the narrow ones. The mode
            // switch flushes once per transition, never once per triangle.
            self.run_vrs_tile(bin, tris, tile);
            self.flush();
            self.vrs = true;
        } else if mode.has(TileMode::FAST_SOLID) {
            let lequal = usize::from(mode.has(TileMode::LEQUAL));
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                TILE_WALK[2 | lequal](self, tri, tile, 0);
            }
        } else if mode.has(TileMode::DEPTH_ONLY) {
            let lequal = usize::from(mode.has(TileMode::LEQUAL));
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                TILE_WALK[8 | lequal](self, tri, tile, 0);
            }
        } else if mode.has(TileMode::READ_ONLY_ZLESS) {
            let code = mode.read_only_code();
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                READ_ONLY_TILE_WALK[code](self, tri, tile, 0);
            }
            self.flush();
        } else if mode.any(
            TileMode::FAST_OPAQUE_NOT_EQUAL
                | TileMode::FAST_OPAQUE_DISCARD
                | TileMode::NATIVE_OPAQUE
                | TileMode::OPAQUE_CONST,
        ) {
            // Cutout draws share the early-Z loop: a fragment that fails the depth
            // test writes nothing whether or not it would discard, so rejecting it
            // early is exact; `flush_discard_cached` re-tests after the shader runs.
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if mode
            .any(TileMode::OPAQUE_UNTESTED | TileMode::BLEND_UNTESTED | TileMode::F32_UNTESTED)
            || (mode.has(TileMode::FRAG_DEPTH_UNTESTED) && !self.vrs)
            || (mode.has(TileMode::STENCIL_ON)
                && self.stencil_tile_untested(row_min, row_max, col_lo, col_hi))
        {
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                self.tile_tri_opaque_untested(tri, tile);
            }
            self.flush();
        } else if mode.any(TileMode::BLEND_ZLESS | TileMode::MRT_OPAQUE_ZLESS) {
            // Fast-blend draws with an early-Z-capable depth func share the opaque
            // early-Z walk; `flush` re-tests depth and blends in draw order.
            self.tile_bin_opaque_zless(bin, tris, tile);
            self.flush();
        } else if mode.has(TileMode::SAMPLED_OPAQUE) {
            let aux = match self.ctx.fast_color {
                Some(TrivialFragment::Sampled2D {
                    sampler_slot,
                    uv_varying_slot,
                }) => u32::from(sampler_slot) | (u32::from(uv_varying_slot) << 8),
                _ => 0,
            };
            let lequal = usize::from(mode.has(TileMode::LEQUAL));
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                TILE_WALK[4 | lequal](self, tri, tile, aux);
            }
        } else {
            for &t in bin {
                let Some(tri) = tris.get(t as usize) else {
                    continue;
                };
                if tri.is_rect() {
                    self.tile_tri_opaque_untested_rect(tri, tile);
                } else {
                    self.tile_tri_generic(tri, tile);
                }
            }
            self.flush();
        }
        self.store_tile_rows(row_min, row_max, col_lo, col_hi);
        self.persist_tile_hiz(tile, flags);
    }

    /// True when every loaded stencil pixel of the touched span passes the test, so the
    /// untested walker's coverage-only lanes can stand in for the per-pixel stencil test.
    #[inline(never)]
    pub(super) fn stencil_tile_untested(
        &self,
        row_min: i32,
        row_max: i32,
        col_min: i32,
        col_max: i32,
    ) -> bool {
        let ctx = self.ctx;
        if !ctx.state.stencil.enabled
            || !ctx.has_stencil
            || ctx.state.depth.test_enabled
            || ctx.frag_depth
            || !ctx.writes_color
            || ctx.color_outputs != 1
            || ctx.state.draw_buffers[0] != Some(0)
            || ctx.uses_discard
            || ctx.state.blend.enabled
            || ctx.state.color_mask != [true; 4]
            || !ctx.color_is_rgba8
            || self.vrs
        {
            return false;
        }
        let Some(cache) = self.cache.as_ref() else {
            return false;
        };
        let tile = *self.tile;
        let tw = (self.target.width as i32 - tile.x).clamp(0, TILE_SIZE) as usize;
        let lo = row_min.clamp(0, TILE_SIZE) as usize;
        let hi = row_max.clamp(0, TILE_SIZE) as usize;
        let col_lo = col_min.clamp(0, tw as i32) as usize;
        let col_hi = col_max.clamp(col_lo as i32, tw as i32) as usize;
        if lo >= hi || col_lo >= col_hi {
            return false;
        }
        let Some(rows) = cache.stencil.get(lo * TILE_STRIDE..hi * TILE_STRIDE) else {
            return false;
        };
        let front = &ctx.state.stencil.front;
        let back = &ctx.state.stencil.back;
        stencil_face_passes_rows(front, rows, col_lo, col_hi)
            && (front == back || stencil_face_passes_rows(back, rows, col_lo, col_hi))
    }

    /// True when the depth test can reject every fragment of this draw, so a whole tile can
    /// be skipped without touching color, depth, or stencil. Blend and discard are irrelevant:
    /// a fragment that fails the depth test writes nothing either way.
    pub(super) fn hiz_rejectable(&self) -> bool {
        self.cache.is_some()
            && self.ctx.has_depth
            && !self.ctx.state.stencil.enabled
            && !self.ctx.frag_depth
            && self.ctx.state.depth.test_enabled
            && matches!(
                self.ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
    }

    /// True when every binned triangle is conservatively behind `hiz` over the 8x8 blocks
    /// its clipped tile box touches, so no fragment of the tile can pass the depth test.
    #[inline(never)]
    pub(super) fn bin_occluded(
        &self,
        bin: &[u32],
        tris: &[PreparedTri],
        tile: Rect,
        hiz: &[f32; 16],
    ) -> bool {
        let lequal = self.lequal;
        for &t in bin {
            let Some(tri) = tris.get(t as usize) else {
                continue;
            };
            let x0 = tri.min[0].max(tile.x);
            let x1 = tri.max[0].min(tile.x + tile.w);
            let y0 = tri.min[1].max(tile.y);
            let y1 = tri.max[1].min(tile.y + tile.h);
            if x0 >= x1 || y0 >= y1 {
                continue;
            }
            // Interpolated depth is a convex combination of the vertex depths, so the minimum
            // plus the polygon offset is a lower bound on every fragment this triangle writes.
            if !(tri.z.iter().all(|z| z.is_finite()) && tri.depth_bias.is_finite()) {
                return false;
            }
            let min_z = (tri.z[0].min(tri.z[1]).min(tri.z[2]) + tri.depth_bias).clamp(0.0, 1.0);
            let bx0 = ((x0 - tile.x) >> 3) as usize;
            let bx1 = ((x1 - 1 - tile.x) >> 3) as usize;
            let by0 = ((y0 - tile.y) >> 3) as usize;
            let by1 = ((y1 - 1 - tile.y) >> 3) as usize;
            for by in by0..=by1 {
                for bx in bx0..=bx1 {
                    if !hiz_rejects(min_z, hiz[((by << 2) | bx) & 15], lequal) {
                        return false;
                    }
                }
            }
        }
        true
    }

    /// Keeps the target's persistent bound in step with the depth this tile stored. A
    /// `LESS`/`LEQUAL` draw can only lower depth, so a full-tile bound stays valid; any other
    /// depth function can raise it and must drop every overlapping grid tile's bound.
    pub(super) fn persist_tile_hiz(&mut self, tile: Rect, flags: u32) {
        let mode = TileMode { flags };
        if !mode.has(TileMode::PERSISTENT) {
            return;
        }
        let Some(cache) = self.cache.as_ref() else {
            return;
        };
        let dirty = cache.dirty_depth != 0;
        let valid = cache.hiz_valid && cache.hiz_full;
        let blocks = cache.hiz_max;
        let tainted = self.hiz.tainted;
        if !dirty || !mode.has(TileMode::PERSIST_WRITE_DEPTH) {
            return;
        }
        // A non-finite depth stored as 1.0, or a depth function that can raise depth, can
        // exceed the bound this tile inherited, so both must drop the target's bound.
        if tainted || !mode.has(TileMode::MONOTONE_DEPTH) {
            self.invalidate_hiz_rect(tile);
            return;
        }
        // An off-grid tile cannot map to one persistent bound, but a depth-decreasing draw
        // never exceeds the bound the target already holds, so leaving it is sound.
        if !valid || (tile.x & (TILE_SIZE - 1)) != 0 || (tile.y & (TILE_SIZE - 1)) != 0 {
            return;
        }
        let tx = (tile.x / TILE_SIZE) as usize;
        let ty = (tile.y / TILE_SIZE) as usize;
        self.target.set_tile_hiz_max(tx, ty, blocks);
    }

    /// Drops every persistent bound whose grid tile overlaps the 32x32 draw `tile`.
    pub(super) fn invalidate_hiz_rect(&mut self, tile: Rect) {
        let width = self.target.width as i32;
        let height = self.target.height as i32;
        let x0 = tile.x.max(0);
        let y0 = tile.y.max(0);
        let x1 = (tile.x + tile.w).min(width);
        let y1 = (tile.y + tile.h).min(height);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let tx0 = (x0 / TILE_SIZE) as usize;
        let tx1 = ((x1 - 1) / TILE_SIZE) as usize;
        let ty0 = (y0 / TILE_SIZE) as usize;
        let ty1 = ((y1 - 1) / TILE_SIZE) as usize;
        for ty in ty0..=ty1 {
            for tx in tx0..=tx1 {
                self.target.invalidate_tile_hiz(tx, ty);
            }
        }
    }

    /// Early-Z opaque loop over one tile's bin, monomorphized per depth func so `LESS`
    /// keeps its strict compare and only `LEQUAL` pays for the equal case.
    pub(super) fn tile_bin_opaque_zless(&mut self, bin: &[u32], tris: &[PreparedTri], tile: Rect) {
        let lequal = self.lequal;
        for &t in bin {
            let Some(tri) = tris.get(t as usize) else {
                continue;
            };
            if lequal {
                self.tile_tri_opaque_zless::<true>(tri, tile);
            } else {
                self.tile_tri_opaque_zless::<false>(tri, tile);
            }
        }
    }

    /// Tile-local color rows already loaded into the cache, or all rows without a cache.
    #[inline(always)]
    pub(super) fn cache_loaded_color(&self) -> u32 {
        match self.cache.as_ref() {
            Some(cache) => cache.loaded_color,
            None => u32::MAX,
        }
    }

    /// Loads any of the requested tile-local color rows the cache has not loaded yet.
    #[inline(always)]
    pub(super) fn ensure_color_rows(&mut self, row_mask: u32) {
        let missing = row_mask & !self.cache_loaded_color();
        if missing != 0 {
            self.load_color_rows_slow(missing);
        }
    }

    /// Cold path of `ensure_color_rows`: copies only the missing rows from the target.
    #[inline(never)]
    pub(super) fn load_color_rows_slow(&mut self, missing: u32) {
        let loaded = {
            let Some(cache) = self.cache.as_mut() else {
                return;
            };
            load_color_rows_cols(
                cache,
                self.target,
                *self.tile,
                missing,
                self.tile_col_lo,
                self.tile_col_hi,
            )
        };
        #[cfg(test)]
        {
            self.color_rows_loaded += loaded as u64;
        }
        #[cfg(not(test))]
        {
            let _ = loaded;
        }
    }

    /// Loads this tile's touched rows and columns into the L1 cache, when the cache is in use.
    pub(super) fn load_tile_rows(
        &mut self,
        row_min: i32,
        row_max: i32,
        col_min: i32,
        col_max: i32,
        bin_len: usize,
        flags: u32,
    ) {
        let mode = TileMode { flags };
        let ctx = self.ctx;
        let tile = *self.tile;
        if let Some(cache) = self.cache.as_mut() {
            load_tile(
                cache,
                self.target,
                tile,
                ctx,
                row_min,
                row_max,
                col_min,
                col_max,
                bin_len,
                mode.has(TileMode::PERSISTENT),
            );
        }
        // A discarded fragment writes no depth, so a full quad's `ok_bits` cannot prove
        // the block was overwritten; only non-discard draws may tighten the bound. A
        // `gl_FragDepth` write can only lower depth for `LESS`/`LEQUAL`, so its inherited
        // bound stays valid without per-quad tracking.
        self.hiz_track = mode.has(TileMode::HIZ_TRACK);
    }

    /// Writes back only the touched rows and columns of the planes this draw could modify.
    pub(super) fn store_tile_rows(
        &mut self,
        row_min: i32,
        row_max: i32,
        col_min: i32,
        col_max: i32,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let written = match self.cache.as_mut() {
            Some(cache) => store_tile(
                cache,
                self.target,
                tile,
                ctx,
                row_min,
                row_max,
                col_min,
                col_max,
            ),
            None => 0,
        };
        #[cfg(test)]
        {
            self.store_rows_written += written;
        }
        #[cfg(not(test))]
        {
            let _ = written;
        }
    }

    #[inline(always)]
    pub(super) fn test_px(&mut self, px: i32, py: i32, depth: f32, front: bool) -> bool {
        let ctx = self.ctx;
        let tile = *self.tile;
        if let Some(cache) = self.cache.as_mut() {
            let idx = ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK;
            test_pixel_cache(ctx, cache, idx, depth, front)
        } else {
            let idx = py as usize * self.target.width as usize + px as usize;
            test_pixel(ctx.state, self.target, idx, depth, front)
        }
    }

    #[inline(always)]
    pub(super) fn test_px_cache(&mut self, px: i32, py: i32, depth: f32, front: bool) -> bool {
        let ctx = self.ctx;
        let tile = *self.tile;
        let Some(cache) = self.cache.as_mut() else {
            return false;
        };
        let idx = ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK;
        test_pixel_cache(ctx, cache, idx, depth, front)
    }

    /// Commits one scalar color output; the caller already loaded the color rows.
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_px_color(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        front: bool,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        count: usize,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let cached = self.cache.is_some();
        let idx = if cached {
            ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK
        } else {
            py as usize * self.target.width as usize + px as usize
        };
        if let Some(cache) = self.cache.as_mut() {
            write_pixel_cache(ctx, cache, idx, depth, front, r, g, b, a, count);
        } else {
            write_pixel_one(
                ctx.state,
                self.target,
                idx,
                depth.to_bits(),
                front,
                r.to_bits(),
                g.to_bits(),
                b.to_bits(),
                a.to_bits(),
                count,
            );
        }
    }

    /// Commits up to four MRT outputs; the caller already loaded the color rows.
    #[inline(always)]
    pub(super) fn commit_px_mrt(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        front: bool,
        lane: usize,
        count: usize,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let cached = self.cache.is_some();
        let idx = if cached {
            ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK
        } else {
            py as usize * self.target.width as usize + px as usize
        };
        if self.cache.is_some() {
            let (r, g, b, a) = batch_out_rgba(self.batch, 0, lane);
            self.commit_px_mrt_cached(px, py, depth, front, r, g, b, a, count);
        } else {
            write_pixel_mrt(
                ctx.state,
                self.target,
                idx,
                depth,
                front,
                self.batch,
                lane,
                count,
            );
        }
    }

    /// Cold cached-MRT commit; MRT draws bypass the tile cache in practice.
    #[cold]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_px_mrt_cached(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        front: bool,
        r: f32,
        g: f32,
        b: f32,
        a: f32,
        count: usize,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let idx = ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK;
        if ctx.cache.color && count != 0 {
            self.ensure_color_rows(row_mask(idx));
        }
        if let Some(cache) = self.cache.as_mut() {
            write_pixel_cache(ctx, cache, idx, depth, front, r, g, b, a, count);
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) fn commit_px_fast(
        &mut self,
        px: i32,
        py: i32,
        depth: f32,
        front: bool,
        color: [f32; 4],
        packed: [u8; 4],
        count: usize,
    ) {
        let ctx = self.ctx;
        let tile = *self.tile;
        let cached = self.cache.is_some();
        let idx = if cached {
            ((py - tile.y) * TILE_SIZE + (px - tile.x)) as usize & TILE_MASK
        } else {
            py as usize * self.target.width as usize + px as usize
        };
        if cached && ctx.cache.color && count != 0 {
            self.ensure_color_rows(row_mask(idx));
        }
        if let Some(cache) = self.cache.as_mut() {
            write_pixel_cache_fast(ctx, cache, idx, depth, front, color, packed, count);
        } else {
            write_pixel_one(
                ctx.state,
                self.target,
                idx,
                depth.to_bits(),
                front,
                color[0].to_bits(),
                color[1].to_bits(),
                color[2].to_bits(),
                color[3].to_bits(),
                count,
            );
        }
    }

    /// Marks the batch as spanning triangles when the previous triangle left quads queued.
    #[inline(always)]
    pub(super) fn begin_tri(&mut self) {
        debug_assert_eq!(
            self.batch.vrs_stage_len, 0,
            "VRS stage must be flushed before a tri"
        );
        self.batch.multi_tri |= self.pending_len() > 0;
    }

    /// Walks one tile's bin, keeping coarse VRS for triangles that span most of a tile and
    /// the per-quad fast paths for the rest. A narrow triangle costs three helper lanes per
    /// super-quad, so shading it at full resolution is cheaper.
    #[inline(never)]
    pub(super) fn run_vrs_tile(&mut self, bin: &[u32], tris: &[PreparedTri], tile: Rect) {
        for &t in bin {
            let Some(tri) = tris.get(t as usize) else {
                continue;
            };
            if tri.is_rect() {
                if self.vrs {
                    self.flush();
                    self.vrs = false;
                }
                self.tile_tri_opaque_untested_rect(tri, tile);
                continue;
            }
            // A box smaller than one super-quad on either axis fills few lanes, so its four
            // helper lanes cost more than the per-quad walk it replaces.
            if vrs_coarse_wide(tri.min, tri.max, tile) {
                if !self.vrs {
                    self.flush();
                    self.vrs = true;
                }
                TILE_WALK[usize::from(self.lequal)](self, tri, tile, 0);
            } else {
                if self.vrs {
                    self.flush();
                    self.vrs = false;
                }
                self.tile_tri_quad(tri, tile);
            }
        }
    }

    /// Per-quad dispatch for a draw whose VRS packing is currently off: the early-Z opaque
    /// walk, the untested sibling, or the early-Z walk with the fast blend flush.
    pub(super) fn tile_tri_quad(&mut self, tri: &PreparedTri, tile: Rect) {
        let tested = self.ctx.state.depth.test_enabled;
        if self.fast_opaque || self.fast_opaque_discard {
            self.tile_tri_opaque_zless_any(tri, tile);
        } else if self.opaque_untested || !tested {
            self.tile_tri_opaque_untested(tri, tile);
        } else if self.blend_fast != BlendFastKind::None
            && matches!(
                self.ctx.state.depth.func,
                CompareFunc::Less | CompareFunc::Lequal
            )
        {
            self.tile_tri_opaque_zless_any(tri, tile);
        } else {
            self.tile_tri_generic(tri, tile);
        }
    }

    /// Monomorphizes the early-Z walk on the draw's depth func.
    #[inline(always)]
    pub(super) fn tile_tri_opaque_zless_any(&mut self, tri: &PreparedTri, tile: Rect) {
        if self.lequal {
            self.tile_tri_opaque_zless::<true>(tri, tile);
        } else {
            self.tile_tri_opaque_zless::<false>(tri, tile);
        }
    }
}

/// True when every byte of `rows` in columns `[col_lo, col_hi)` passes `face`'s stencil test.
fn stencil_face_passes_rows(face: &StencilFace, rows: &[u8], col_lo: usize, col_hi: usize) -> bool {
    if col_lo >= col_hi {
        return true;
    }
    let ref_masked = face.ref_val & face.read_mask;
    if face.func == CompareFunc::Always {
        return true;
    }
    if face.func == CompareFunc::Never {
        return false;
    }
    if face.read_mask == 0 {
        return face.func.test_u8(ref_masked, 0);
    }
    if face.func == CompareFunc::Equal && face.read_mask == 0xFF {
        let want = face.ref_val;
        let want_word = u64::from_ne_bytes([want; 8]);
        for row in rows.chunks_exact(TILE_STRIDE) {
            let Some(slice) = row.get(col_lo..col_hi) else {
                return false;
            };
            let chunks = slice.chunks_exact(8);
            let rem = chunks.remainder();
            for chunk in chunks {
                let Ok(word) = <[u8; 8]>::try_from(chunk) else {
                    return false;
                };
                if u64::from_ne_bytes(word) != want_word {
                    return false;
                }
            }
            if rem.iter().any(|&b| b != want) {
                return false;
            }
        }
        return true;
    }
    for row in rows.chunks_exact(TILE_STRIDE) {
        let Some(slice) = row.get(col_lo..col_hi) else {
            return false;
        };
        for &b in slice {
            if !face.func.test_u8(ref_masked, b & face.read_mask) {
                return false;
            }
        }
    }
    true
}

#[cfg(test)]
mod parity_tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};
    use crate::target::{DepthState, StencilState};

    const VS_DEPTH: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute float a_depth;
varying float v_depth;
void main() { v_depth = a_depth; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS_FRAG_DEPTH: &str = r#"
#extension GL_EXT_frag_depth : enable
precision highp float;
varying float v_depth;
void main() { gl_FragDepthEXT = v_depth; gl_FragColor = vec4(0.8, 0.2, 0.1, 1.0); }
"#;
    const FS_FRAG_DEPTH_DISCARD: &str = r#"
#extension GL_EXT_frag_depth : enable
precision highp float;
varying float v_depth;
void main() {
    if (gl_FragCoord.x < 18.5) discard;
    gl_FragDepthEXT = v_depth;
    gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0);
}
"#;
    const VS_POS: &str = r#"
precision highp float;
attribute vec2 a_pos;
void main() { gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS_CONST: &str = r#"
precision mediump float;
void main() { gl_FragColor = vec4(0.0, 1.0, 0.0, 1.0); }
"#;
    const VS_COLOR: &str = r#"
precision highp float;
attribute vec2 a_pos;
attribute vec3 a_color;
varying vec3 v_color;
void main() { v_color = a_color; gl_Position = vec4(a_pos, 0.0, 1.0); }
"#;
    const FS_COLOR: &str = r#"
precision mediump float;
varying vec3 v_color;
void main() { gl_FragColor = vec4(v_color, 1.0); }
"#;

    fn program(vs: &str, fs: &str) -> CompiledProgram {
        compile_and_link(vs, fs, GlApi::WebGl1, &[]).expect("program links")
    }

    fn vertex(x: f32, y: f32, z: f32, vary: &[f32]) -> ClipVertex {
        let mut varyings = [0.0; MAX_VARYING_SLOTS];
        varyings[..vary.len()].copy_from_slice(vary);
        ClipVertex {
            clip: [x, y, z, 1.0],
            point_size: 1.0,
            varyings,
        }
    }

    fn state(w: u32, h: u32) -> DrawState {
        DrawState {
            viewport: Rect {
                x: 0,
                y: 0,
                w: w as i32,
                h: h as i32,
            },
            ..DrawState::default()
        }
    }

    fn default_init(t: &mut RenderTarget) {
        t.clear_color([0.25, 0.5, 0.75, 1.0], [true; 4], None);
        t.clear_depth(0.75, true, None);
        t.clear_stencil(0, 0xFF, None);
    }

    fn depth_init(t: &mut RenderTarget) {
        default_init(t);
        t.clear_depth(0.1, true, None);
    }

    fn greater_hiz_init(t: &mut RenderTarget) {
        default_init(t);
        t.clear_depth(0.25, true, None);
    }

    fn depth_tri(depths: [f32; 3]) -> [ClipVertex; 3] {
        [
            vertex(-0.8, -0.7, 0.0, &[depths[0]]),
            vertex(0.9, -0.4, 0.0, &[depths[1]]),
            vertex(-0.3, 0.85, 0.0, &[depths[2]]),
        ]
    }

    fn full_depth_tri(depth: f32) -> [ClipVertex; 3] {
        [
            vertex(-1.0, -1.0, 0.0, &[depth]),
            vertex(3.0, -1.0, 0.0, &[depth]),
            vertex(-1.0, 3.0, 0.0, &[depth]),
        ]
    }

    fn full_pos_tri() -> [ClipVertex; 3] {
        [
            vertex(-1.0, -1.0, 0.0, &[]),
            vertex(3.0, -1.0, 0.0, &[]),
            vertex(-1.0, 3.0, 0.0, &[]),
        ]
    }

    fn color_quad() -> [ClipVertex; 6] {
        [
            vertex(-1.0, -1.0, 0.0, &[1.0, 0.2, 0.1]),
            vertex(1.0, -1.0, 0.0, &[0.2, 1.0, 0.1]),
            vertex(1.0, 1.0, 0.0, &[0.1, 0.2, 1.0]),
            vertex(-1.0, -1.0, 0.0, &[1.0, 0.2, 0.1]),
            vertex(1.0, 1.0, 0.0, &[0.1, 0.2, 1.0]),
            vertex(-1.0, 1.0, 0.0, &[0.9, 0.8, 0.3]),
        ]
    }

    fn left_mask_quad(w: u32) -> [ClipVertex; 6] {
        let x1 = -1.0 + 2.0 * 40.0 / w as f32;
        [
            vertex(-1.0, -1.0, 0.0, &[]),
            vertex(x1, -1.0, 0.0, &[]),
            vertex(x1, 1.0, 0.0, &[]),
            vertex(-1.0, -1.0, 0.0, &[]),
            vertex(x1, 1.0, 0.0, &[]),
            vertex(-1.0, 1.0, 0.0, &[]),
        ]
    }

    fn mask_state(w: u32, h: u32) -> DrawState {
        let face = StencilFace {
            func: CompareFunc::Always,
            ref_val: 1,
            read_mask: 0xFF,
            write_mask: 0xFF,
            zpass: StencilOp::Replace,
            ..StencilFace::default()
        };
        let mut st = state(w, h);
        st.color_mask = [false; 4];
        st.stencil = StencilState {
            enabled: true,
            front: face,
            back: face,
        };
        st
    }

    fn stencil_fill_state(
        w: u32,
        h: u32,
        face: StencilFace,
        depth: Option<DepthState>,
    ) -> DrawState {
        let mut st = state(w, h);
        st.stencil = StencilState {
            enabled: true,
            front: face,
            back: face,
        };
        if let Some(depth) = depth {
            st.depth = depth;
        }
        st
    }

    struct Draw<'a> {
        verts: &'a [ClipVertex],
        prog: &'a CompiledProgram,
        state: &'a DrawState,
    }

    fn render(
        w: u32,
        h: u32,
        untiled: bool,
        scalar_frag_depth: bool,
        init: fn(&mut RenderTarget),
        draws: &[Draw<'_>],
    ) -> (RenderTarget, usize) {
        let mut t = RenderTarget::new(w, h, true, true).expect("target");
        init(&mut t);
        let mut raster = Rasterizer::new();
        raster.set_force_untiled(untiled);
        raster.set_force_scalar_frag_depth(scalar_frag_depth);
        let mut vm = ShaderVm::new();
        for d in draws {
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                d.verts,
                d.prog,
                &[],
                &NullSampler,
                d.state,
                &mut t,
                &mut vm,
            );
        }
        (t, raster.store_rows_written)
    }

    fn assert_same(a: &mut RenderTarget, b: &mut RenderTarget, what: &str) {
        a.materialize_all();
        b.materialize_all();
        assert_eq!(a.width, b.width, "{what}: width");
        assert_eq!(a.height, b.height, "{what}: height");
        assert_eq!(
            a.primary_rgba8().expect("rgba8"),
            b.primary_rgba8().expect("rgba8"),
            "{what}: color"
        );
        let da = a.depth.as_ref().expect("depth");
        let db = b.depth.as_ref().expect("depth");
        assert_eq!(da.len(), db.len(), "{what}: depth length");
        for (i, (x, y)) in da.iter().zip(db.iter()).enumerate() {
            assert_eq!(x.to_bits(), y.to_bits(), "{what}: depth[{i}]");
        }
        assert_eq!(
            a.stencil.as_ref().expect("stencil"),
            b.stencil.as_ref().expect("stencil"),
            "{what}: stencil"
        );
    }

    fn pixel(t: &RenderTarget, x: usize, y: usize) -> [u8; 4] {
        let bytes = t.primary_rgba8().expect("rgba8");
        let base = (y * t.width as usize + x) * 4;
        [
            bytes[base],
            bytes[base + 1],
            bytes[base + 2],
            bytes[base + 3],
        ]
    }

    #[test]
    pub(super) fn frag_depth_cached_opaque_and_partial_edges_match_untiled() {
        let prog = program(VS_DEPTH, FS_FRAG_DEPTH);
        assert!(prog.fs.reflection.writes_frag_depth);
        let (w, h) = (37u32, 29u32);
        let mut verts = Vec::new();
        verts.extend_from_slice(&full_depth_tri(0.3));
        verts.extend_from_slice(&depth_tri([0.15, 0.55, 0.85]));
        verts.extend_from_slice(&depth_tri([0.4, 0.2, 0.7]));
        let cases = [
            (false, true, CompareFunc::Less, [true; 4], false),
            (true, true, CompareFunc::Less, [true; 4], false),
            (true, true, CompareFunc::Lequal, [true; 4], false),
            (true, false, CompareFunc::Less, [true; 4], false),
            (
                true,
                true,
                CompareFunc::Less,
                [true, false, true, false],
                true,
            ),
        ];
        for (i, &(test, write, func, color_mask, force)) in cases.iter().enumerate() {
            let mut st = state(w, h);
            st.depth = DepthState {
                test_enabled: test,
                write_mask: write,
                func,
                ..DepthState::default()
            };
            st.color_mask = color_mask;
            st.force_opaque_alpha = force;
            let draws = [Draw {
                verts: &verts,
                prog: &prog,
                state: &st,
            }];
            let (mut fast, rows) = render(w, h, false, false, default_init, &draws);
            let (mut slow, _) = render(w, h, true, true, default_init, &draws);
            assert_same(&mut fast, &mut slow, &format!("frag depth case {i}"));
            if test && write {
                assert!(rows > 0, "frag depth case {i} must use the tile cache");
            } else {
                assert_eq!(rows, 0, "frag depth case {i} stays on the target path");
            }
        }
    }

    #[test]
    pub(super) fn frag_depth_discard_and_nonfinite_match_untiled() {
        let discard_prog = program(VS_DEPTH, FS_FRAG_DEPTH_DISCARD);
        assert!(discard_prog.fs.reflection.writes_frag_depth);
        assert!(discard_prog.fs.reflection.uses_discard);
        let (w, h) = (37u32, 29u32);
        let mut dverts = Vec::new();
        dverts.extend_from_slice(&full_depth_tri(0.25));
        dverts.extend_from_slice(&depth_tri([0.2, 0.5, 0.8]));
        for &(test, func) in &[
            (false, CompareFunc::Less),
            (true, CompareFunc::Less),
            (true, CompareFunc::Lequal),
        ] {
            let mut st = state(w, h);
            st.depth = DepthState {
                test_enabled: test,
                write_mask: true,
                func,
                ..DepthState::default()
            };
            let draws = [Draw {
                verts: &dverts,
                prog: &discard_prog,
                state: &st,
            }];
            let (mut fast, rows) = render(w, h, false, false, default_init, &draws);
            let (mut slow, _) = render(w, h, true, true, default_init, &draws);
            assert_same(
                &mut fast,
                &mut slow,
                &format!("discard frag depth test={test} func={func:?}"),
            );
            assert_eq!(
                rows, 0,
                "discard frag depth must stay on the uncached target path"
            );
            fast.materialize_all();
            assert_eq!(
                pixel(&fast, 1, 4),
                [64, 128, 191, 255],
                "discarded pixel keeps the clear color"
            );
        }
        let face = StencilFace {
            func: CompareFunc::Always,
            ref_val: 0x3C,
            read_mask: 0xFF,
            write_mask: 0xFF,
            zpass: StencilOp::Replace,
            ..StencilFace::default()
        };
        let mut stencil = state(w, h);
        stencil.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Lequal,
            ..DepthState::default()
        };
        stencil.stencil = StencilState {
            enabled: true,
            front: face,
            back: face,
        };
        let draws = [Draw {
            verts: &dverts,
            prog: &discard_prog,
            state: &stencil,
        }];
        let (mut fast, rows) = render(w, h, false, false, default_init, &draws);
        let (mut slow, _) = render(w, h, true, true, default_init, &draws);
        assert_same(&mut fast, &mut slow, "discard frag depth stencil");
        assert_eq!(rows, 0, "discard frag depth stays uncached with stencil");
        let prog = program(VS_DEPTH, FS_FRAG_DEPTH);
        let mut nverts = Vec::new();
        nverts.extend_from_slice(&full_depth_tri(f32::NAN));
        nverts.extend_from_slice(&depth_tri([f32::INFINITY; 3]));
        nverts.extend_from_slice(&depth_tri([f32::NEG_INFINITY; 3]));
        nverts.extend_from_slice(&depth_tri([-2.0, 4.0, 0.2]));
        for &(test, write) in &[(true, true), (false, true), (true, false)] {
            let mut st = state(w, h);
            st.depth = DepthState {
                test_enabled: test,
                write_mask: write,
                func: CompareFunc::Less,
                ..DepthState::default()
            };
            let draws = [Draw {
                verts: &nverts,
                prog: &prog,
                state: &st,
            }];
            let (mut fast, rows) = render(w, h, false, false, default_init, &draws);
            let (mut slow, _) = render(w, h, true, true, default_init, &draws);
            assert_same(
                &mut fast,
                &mut slow,
                &format!("non-finite test={test} write={write}"),
            );
            if test && write {
                assert!(rows > 0, "non-finite frag depth must use the tile cache");
            } else {
                assert_eq!(rows, 0, "non-finite frag depth stays on the target path");
            }
        }
    }

    #[test]
    pub(super) fn frag_depth_cached_stencil_and_blend_match_untiled() {
        let prog = program(VS_DEPTH, FS_FRAG_DEPTH);
        let (w, h) = (37u32, 29u32);
        let mut verts = Vec::new();
        verts.extend_from_slice(&full_depth_tri(0.2));
        verts.extend_from_slice(&depth_tri([0.3, 0.4, 0.6]));
        let face = StencilFace {
            func: CompareFunc::Always,
            ref_val: 0x3C,
            read_mask: 0xFF,
            write_mask: 0xFF,
            zpass: StencilOp::Replace,
            ..StencilFace::default()
        };
        let mut st = state(w, h);
        st.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        st.stencil = StencilState {
            enabled: true,
            front: face,
            back: face,
        };
        let draws = [Draw {
            verts: &verts,
            prog: &prog,
            state: &st,
        }];
        let (mut fast, rows) = render(w, h, false, false, default_init, &draws);
        let (mut slow, _) = render(w, h, true, true, default_init, &draws);
        assert_same(&mut fast, &mut slow, "frag depth stencil");
        assert!(rows > 0, "frag depth stencil must use the tile cache");
        fast.materialize_all();
        assert_eq!(fast.stencil.as_ref().expect("stencil")[0], 0x3C);

        let mut blend = state(w, h);
        blend.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        blend.blend = BlendState {
            enabled: true,
            src_rgb: BlendFactor::SrcAlpha,
            dst_rgb: BlendFactor::OneMinusSrcAlpha,
            src_alpha: BlendFactor::One,
            dst_alpha: BlendFactor::OneMinusSrcAlpha,
            ..BlendState::default()
        };
        let draws = [Draw {
            verts: &verts,
            prog: &prog,
            state: &blend,
        }];
        let (mut fast, rows) = render(w, h, false, false, default_init, &draws);
        let (mut slow, _) = render(w, h, true, true, default_init, &draws);
        assert_same(&mut fast, &mut slow, "frag depth blend");
        assert!(rows > 0, "frag depth blend must use the tile cache");
    }

    #[test]
    pub(super) fn frag_depth_persistent_hiz_sequence_matches_untiled() {
        let fd_prog = program(VS_DEPTH, FS_FRAG_DEPTH);
        let color_prog = program(VS_POS, FS_CONST);
        let (w, h) = (64u32, 64u32);
        let fd_verts = full_depth_tri(0.8);
        let normal_verts = full_pos_tri();
        let mut fd_state = state(w, h);
        fd_state.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Greater,
            ..DepthState::default()
        };
        let mut normal_state = state(w, h);
        normal_state.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        let draws = [
            Draw {
                verts: &fd_verts,
                prog: &fd_prog,
                state: &fd_state,
            },
            Draw {
                verts: &normal_verts,
                prog: &color_prog,
                state: &normal_state,
            },
        ];
        let (mut fast, _) = render(w, h, false, false, greater_hiz_init, &draws);
        let (mut slow, _) = render(w, h, true, true, greater_hiz_init, &draws);
        assert_same(&mut fast, &mut slow, "frag depth greater hiz sequence");
        fast.materialize_all();
        assert_eq!(pixel(&fast, 32, 32), [0, 255, 0, 255]);
    }

    #[allow(clippy::too_many_arguments)]
    fn stencil_case(
        w: u32,
        h: u32,
        mask_prog: &CompiledProgram,
        fill_prog: &CompiledProgram,
        mask_verts: &[ClipVertex],
        fill_verts: &[ClipVertex],
        mask_st: &DrawState,
        fill_st: &DrawState,
        init: fn(&mut RenderTarget),
        what: &str,
    ) -> RenderTarget {
        let draws = [
            Draw {
                verts: mask_verts,
                prog: mask_prog,
                state: mask_st,
            },
            Draw {
                verts: fill_verts,
                prog: fill_prog,
                state: fill_st,
            },
        ];
        let (mut fast, _) = render(w, h, false, false, init, &draws);
        let (mut slow, _) = render(w, h, true, true, init, &draws);
        assert_same(&mut fast, &mut slow, what);
        fast
    }

    #[test]
    pub(super) fn stencil_varying_color_pass_fail_matches_untiled() {
        let mask_prog = program(VS_POS, FS_CONST);
        let fill_prog = program(VS_COLOR, FS_COLOR);
        assert!(fill_prog.fs.reflection.trivial.is_none());
        let (w, h) = (70u32, 50u32);
        let mask_verts = left_mask_quad(w);
        let fill_verts = color_quad();
        let mask_st = mask_state(w, h);
        let face = StencilFace {
            func: CompareFunc::Equal,
            ref_val: 1,
            read_mask: 0xFF,
            write_mask: 0,
            ..StencilFace::default()
        };
        let fill_st = stencil_fill_state(w, h, face, None);
        let mut fast = stencil_case(
            w,
            h,
            &mask_prog,
            &fill_prog,
            &mask_verts,
            &fill_verts,
            &mask_st,
            &fill_st,
            default_init,
            "stencil equal mixed pass/fail",
        );
        fast.materialize_all();
        assert_ne!(
            pixel(&fast, 10, 10),
            pixel(&fast, 60, 10),
            "stencil must reject the right side"
        );
        let fail_face = StencilFace {
            func: CompareFunc::Equal,
            ref_val: 2,
            ..face
        };
        let fail_st = stencil_fill_state(w, h, fail_face, None);
        let mut fast = stencil_case(
            w,
            h,
            &mask_prog,
            &fill_prog,
            &mask_verts,
            &fill_verts,
            &mask_st,
            &fail_st,
            default_init,
            "stencil equal mismatch",
        );
        fast.materialize_all();
        assert_eq!(pixel(&fast, 10, 10), [64, 128, 191, 255]);
    }

    #[test]
    pub(super) fn stencil_varying_color_ops_match_untiled() {
        let mask_prog = program(VS_POS, FS_CONST);
        let fill_prog = program(VS_COLOR, FS_COLOR);
        let (w, h) = (70u32, 50u32);
        let mask_verts = left_mask_quad(w);
        let fill_verts = color_quad();
        let mask_st = mask_state(w, h);

        let pass_face = StencilFace {
            func: CompareFunc::Always,
            ref_val: 0x33,
            read_mask: 0xFF,
            write_mask: 0xFF,
            zpass: StencilOp::Replace,
            ..StencilFace::default()
        };
        let pass_st = stencil_fill_state(w, h, pass_face, None);
        let mut fast = stencil_case(
            w,
            h,
            &mask_prog,
            &fill_prog,
            &mask_verts,
            &fill_verts,
            &mask_st,
            &pass_st,
            default_init,
            "stencil zpass replace",
        );
        fast.materialize_all();
        assert!(fast
            .stencil
            .as_ref()
            .expect("stencil")
            .iter()
            .all(|&s| s == 0x33));
        assert_ne!(pixel(&fast, 10, 10), [64, 128, 191, 255]);

        let fail_face = StencilFace {
            func: CompareFunc::Equal,
            ref_val: 0x22,
            read_mask: 0xFF,
            write_mask: 0xFF,
            fail: StencilOp::Replace,
            ..StencilFace::default()
        };
        let fail_st = stencil_fill_state(w, h, fail_face, None);
        let mut fast = stencil_case(
            w,
            h,
            &mask_prog,
            &fill_prog,
            &mask_verts,
            &fill_verts,
            &mask_st,
            &fail_st,
            default_init,
            "stencil fail replace",
        );
        fast.materialize_all();
        assert!(fast
            .stencil
            .as_ref()
            .expect("stencil")
            .iter()
            .all(|&s| s == 0x22));
        assert_eq!(pixel(&fast, 10, 10), [64, 128, 191, 255]);

        let zfail_face = StencilFace {
            func: CompareFunc::Always,
            ref_val: 0x55,
            read_mask: 0xFF,
            write_mask: 0xFF,
            zfail: StencilOp::Replace,
            ..StencilFace::default()
        };
        let zfail_depth = DepthState {
            test_enabled: true,
            write_mask: false,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        let zfail_st = stencil_fill_state(w, h, zfail_face, Some(zfail_depth));
        let mut fast = stencil_case(
            w,
            h,
            &mask_prog,
            &fill_prog,
            &mask_verts,
            &fill_verts,
            &mask_st,
            &zfail_st,
            depth_init,
            "stencil zfail replace",
        );
        fast.materialize_all();
        assert!(fast
            .stencil
            .as_ref()
            .expect("stencil")
            .iter()
            .all(|&s| s == 0x55));
        assert_eq!(pixel(&fast, 10, 10), [64, 128, 191, 255]);

        let mixed_face = StencilFace {
            func: CompareFunc::Equal,
            ref_val: 1,
            read_mask: 0xFF,
            write_mask: 0xFF,
            fail: StencilOp::Invert,
            ..StencilFace::default()
        };
        let mixed_st = stencil_fill_state(w, h, mixed_face, None);
        let mut fast = stencil_case(
            w,
            h,
            &mask_prog,
            &fill_prog,
            &mask_verts,
            &fill_verts,
            &mask_st,
            &mixed_st,
            default_init,
            "stencil mixed fail invert",
        );
        fast.materialize_all();
        let stencil = fast.stencil.as_ref().expect("stencil");
        assert_eq!(stencil[10 * w as usize + 10], 1);
        assert_eq!(stencil[10 * w as usize + 60], 0xFF);
        assert_ne!(pixel(&fast, 10, 10), [64, 128, 191, 255]);
        assert_eq!(pixel(&fast, 60, 10), [64, 128, 191, 255]);
    }

    #[test]
    pub(super) fn incremental_tile_cursor_maps_multi_row_tile_bins() {
        let prog = program(VS_POS, FS_CONST);
        let (w, h) = (96u32, 64u32);
        let st = state(w, h);
        let cx = |x: f32| (x / w as f32) * 2.0 - 1.0;
        let cy = |y: f32| 1.0 - (y / h as f32) * 2.0;
        let quad = |x0: f32, y0: f32, x1: f32, y1: f32| {
            let (l, r, t, b) = (cx(x0), cx(x1), cy(y0), cy(y1));
            [
                vertex(l, t, 0.0, &[]),
                vertex(r, t, 0.0, &[]),
                vertex(r, b, 0.0, &[]),
                vertex(l, t, 0.0, &[]),
                vertex(r, b, 0.0, &[]),
                vertex(l, b, 0.0, &[]),
            ]
        };
        // Paint tiles (0,0), (1,0), (0,1), and (2,1); leave (2,0) and (1,1) empty so
        // the cursor must still advance across empty bins and wrap between tile rows.
        let mut verts = Vec::new();
        verts.extend_from_slice(&quad(0.0, 0.0, 8.0, 8.0));
        verts.extend_from_slice(&quad(36.0, 4.0, 44.0, 12.0));
        verts.extend_from_slice(&quad(4.0, 36.0, 12.0, 44.0));
        verts.extend_from_slice(&quad(68.0, 36.0, 76.0, 44.0));
        let draws = [Draw {
            verts: &verts,
            prog: &prog,
            state: &st,
        }];
        let (mut fast, _) = render(w, h, false, false, default_init, &draws);
        let (mut slow, _) = render(w, h, true, true, default_init, &draws);
        assert_same(&mut fast, &mut slow, "multi-row tile cursor");
        fast.materialize_all();
        let painted = [0, 255, 0, 255];
        let clear = [64, 128, 191, 255];
        assert_eq!(pixel(&fast, 4, 4), painted, "tile (0,0)");
        assert_eq!(pixel(&fast, 40, 8), painted, "tile (1,0)");
        assert_eq!(pixel(&fast, 8, 40), painted, "tile (0,1)");
        assert_eq!(pixel(&fast, 72, 40), painted, "tile (2,1)");
        assert_eq!(pixel(&fast, 72, 8), clear, "empty tile (2,0)");
        assert_eq!(pixel(&fast, 40, 40), clear, "empty tile (1,1)");
    }

    #[test]
    pub(super) fn non_hiz_tile_ignores_stale_written_state() {
        let prog = program(VS_POS, FS_CONST);
        let mut st = state(32, 32);
        st.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        let mut target = RenderTarget::new(32, 32, true, true).expect("target");
        default_init(&mut target);
        let mut cache = TileCache::default();
        let mut batch = Box::new(Batch::default());
        batch.reset(0);
        let mut vm = ShaderVm::new();
        let mut hiz = HizState::default();
        let mut consts = VrsConsts::default();
        let mut tile = Rect {
            x: 0,
            y: 0,
            w: 0,
            h: 0,
        };
        let tris = [PreparedTri {
            pos: [[-32.0, -32.0], [128.0, -32.0], [-32.0, 128.0]],
            z: [0.5; 3],
            inv_w: [1.0; 3],
            inv_area: 1.0,
            depth_bias: 0.0,
            min: [0, 0],
            max: [32, 32],
            front_facing: true,
            inv_inv_w: 1.0,
            vary_base: 0,
        }];
        let samplers = NullSampler;
        let mut ctx = Box::new(DrawCtx {
            program: &prog,
            fs_uniforms: &[],
            samplers: &samplers,
            state: &st,
            clip: Rect {
                x: 0,
                y: 0,
                w: 32,
                h: 32,
            },
            height: 32.0,
            vary_stride: 0,
            flat_mask: 0,
            uses_discard: true,
            fast_color: Some(TrivialFragment::ConstantColor([
                0,
                0x3f80_0000,
                0,
                0x3f80_0000,
            ])),
            fast_rgba: None,
            fast_packed: Some([0, 255, 0, 255]),
            color_outputs: 1,
            writes_color: true,
            has_depth: true,
            has_stencil: false,
            cache: CachePlan {
                color: true,
                depth_load: true,
                depth_store: true,
                stencil_load: false,
                stencil_store: false,
            },
            builtin_mask: 0,
            needs_depth: true,
            has_pixel_test: true,
            opaque_direct_color: false,
            color_is_rgba8: true,
            force_opaque_alpha: false,
            line_batching: false,
            frag_depth: false,
            vrs_2x2: false,
        });
        let mut raster = Raster::new(
            &mut ctx,
            &tris,
            &[],
            &mut batch,
            &mut target,
            Some(&mut cache),
            &mut vm,
            None,
            &mut hiz,
            &mut consts,
            &mut tile,
        );
        assert!(raster.opaque_const, "test needs the constant opaque path");
        assert!(!raster.hiz_track, "context setup must disable Hi-Z");
        // Stale coverage from a Hi-Z tile must not be read by a non-Hi-Z tile.
        raster.hiz.written = [u64::MAX; 16];
        raster.hiz.written_z = [0.0; 16];
        let mode = TileMode::new(&raster);
        assert!(!mode.has(TileMode::HIZ_TRACK));
        raster.run_tile(&[0], 0, 0, mode.flags);
        let _ = raster;
        target.materialize_all();
        assert_eq!(
            pixel(&target, 16, 16),
            [0, 255, 0, 255],
            "the constant opaque fill must draw"
        );
        assert_eq!(
            cache.hiz_max, [0.75; 16],
            "stale written_z must not tighten the Hi-Z bound"
        );
        assert!(!hiz.tainted, "stale written must not taint Hi-Z");
    }

    #[test]
    pub(super) fn hiz_tiles_still_reject_occluded_tiles_identically() {
        let prog = program(VS_COLOR, FS_COLOR);
        let (w, h) = (64u32, 64u32);
        let mut st = state(w, h);
        st.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        let fullscreen = |z: f32, color: [f32; 3]| {
            [
                vertex(-1.0, -1.0, z, &color),
                vertex(3.0, -1.0, z, &color),
                vertex(-1.0, 3.0, z, &color),
            ]
        };
        let front = fullscreen(-0.6, [1.0, 0.0, 0.0]);
        let back = fullscreen(0.6, [0.0, 1.0, 0.0]);
        let run_seq = |untiled: bool| {
            let mut t = RenderTarget::new(w, h, true, true).expect("target");
            default_init(&mut t);
            let mut raster = Rasterizer::new();
            raster.set_force_untiled(untiled);
            let mut vm = ShaderVm::new();
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &front,
                &prog,
                &[],
                &NullSampler,
                &st,
                &mut t,
                &mut vm,
            );
            raster.draw_primitives(
                PrimitiveMode::Triangles,
                &back,
                &prog,
                &[],
                &NullSampler,
                &st,
                &mut t,
                &mut vm,
            );
            (t, raster.hiz_tiles_skipped)
        };
        let (mut tiled, skips) = run_seq(false);
        assert!(skips > 0, "the persisted bound must reject occluded tiles");
        let (mut untiled, _) = run_seq(true);
        assert_same(&mut tiled, &mut untiled, "Hi-Z tile rejection");
        tiled.materialize_all();
        assert_eq!(
            pixel(&tiled, 32, 32),
            [255, 0, 0, 255],
            "the nearer front draw must survive"
        );
    }

    #[test]
    pub(super) fn column_clipped_tile_io_matches_full_tile_and_keeps_neighbors() {
        let prog = program(VS_POS, FS_CONST);
        let (w, h) = (64u32, 32u32);
        let mut st = state(w, h);
        st.depth = DepthState {
            test_enabled: true,
            write_mask: true,
            func: CompareFunc::Less,
            ..DepthState::default()
        };
        let tris = [PreparedTri {
            pos: [[11.0, 7.0], [19.0, 7.0], [11.0, 15.0]],
            z: [0.5; 3],
            inv_w: [1.0; 3],
            inv_area: 1.0 / 64.0,
            depth_bias: 0.0,
            min: [11, 7],
            max: [19, 15],
            front_facing: true,
            inv_inv_w: 1.0,
            vary_base: 0,
        }];
        let run = |full: bool| -> (RenderTarget, TileCache) {
            let mut target = RenderTarget::new(w, h, true, true).expect("target");
            default_init(&mut target);
            let mut cache = TileCache::default();
            {
                let mut batch = Box::new(Batch::default());
                batch.reset(0);
                let mut vm = ShaderVm::new();
                let mut hiz = HizState::default();
                let mut consts = VrsConsts::default();
                let mut tile = Rect {
                    x: 0,
                    y: 0,
                    w: 0,
                    h: 0,
                };
                let samplers = NullSampler;
                let mut ctx = Box::new(DrawCtx {
                    program: &prog,
                    fs_uniforms: &[],
                    samplers: &samplers,
                    state: &st,
                    clip: Rect {
                        x: 0,
                        y: 0,
                        w: w as i32,
                        h: h as i32,
                    },
                    height: h as f32,
                    vary_stride: 0,
                    flat_mask: 0,
                    uses_discard: false,
                    fast_color: Some(TrivialFragment::ConstantColor([
                        0,
                        0x3f80_0000,
                        0,
                        0x3f80_0000,
                    ])),
                    fast_rgba: None,
                    fast_packed: Some([0, 255, 0, 255]),
                    color_outputs: 1,
                    writes_color: true,
                    has_depth: true,
                    has_stencil: false,
                    cache: CachePlan {
                        color: true,
                        depth_load: true,
                        depth_store: true,
                        stencil_load: false,
                        stencil_store: false,
                    },
                    builtin_mask: 0,
                    needs_depth: true,
                    has_pixel_test: true,
                    opaque_direct_color: false,
                    color_is_rgba8: true,
                    force_opaque_alpha: false,
                    line_batching: false,
                    frag_depth: false,
                    vrs_2x2: false,
                });
                let mut raster = Raster::new(
                    &mut ctx,
                    &tris,
                    &[],
                    &mut batch,
                    &mut target,
                    Some(&mut cache),
                    &mut vm,
                    None,
                    &mut hiz,
                    &mut consts,
                    &mut tile,
                );
                raster.disable_col_clip = full;
                let mode = TileMode::new(&raster);
                raster.run_tile(&[0], 0, 0, mode.flags);
            }
            target.materialize_all();
            (target, cache)
        };
        let (mut clipped, clipped_cache) = run(false);
        let (mut full, _) = run(true);
        assert_same(&mut clipped, &mut full, "column-clipped tile load/store");
        assert_eq!(
            pixel(&clipped, 12, 8),
            [0, 255, 0, 255],
            "triangle must draw"
        );
        let depth = clipped.depth.as_ref().expect("depth");
        let at = |x: usize, y: usize| depth[y * w as usize + x];
        assert_eq!(at(12, 8).to_bits(), 0.5f32.to_bits());
        for (x, y) in [(8, 10), (22, 10), (13, 4), (13, 16)] {
            assert_eq!(
                pixel(&clipped, x, y),
                [64, 128, 191, 255],
                "pixel ({x},{y})"
            );
            assert_eq!(at(x, y).to_bits(), 0.75f32.to_bits(), "depth ({x},{y})");
        }
        let sentinel = 1.0f32.to_bits();
        let row = 10 * TILE_STRIDE;
        assert!(clipped_cache.depth[row..row + 10]
            .iter()
            .all(|z| z.to_bits() == sentinel));
        assert!(clipped_cache.depth[row + 20..row + TILE_STRIDE]
            .iter()
            .all(|z| z.to_bits() == sentinel));
    }

    #[test]
    pub(super) fn vrs_coarse_wide_accepts_4x4_and_rejects_thin_boxes() {
        let tile = Rect {
            x: 0,
            y: 0,
            w: TILE_SIZE,
            h: TILE_SIZE,
        };
        assert!(
            vrs_coarse_wide([0, 0], [6, 4], tile),
            "6x4 enters coarse VRS"
        );
        assert!(
            !vrs_coarse_wide([0, 0], [4, 4], tile),
            "4x4 stays crisp on 2x2 fine VRS"
        );
        assert!(
            !vrs_coarse_wide([0, 0], [3, 8], tile),
            "3px wide stays fine"
        );
        assert!(
            !vrs_coarse_wide([0, 0], [8, 3], tile),
            "3px tall stays fine"
        );
        let clipped = Rect {
            x: 10,
            y: 10,
            w: TILE_SIZE,
            h: TILE_SIZE,
        };
        assert!(
            vrs_coarse_wide([-5, -5], [16, 14], clipped),
            "clipped box keeps only its 6x4 tile overlap"
        );
        assert!(
            !vrs_coarse_wide([-5, -5], [13, 16], clipped),
            "clipped 3x6 overlap stays fine"
        );
    }
}
