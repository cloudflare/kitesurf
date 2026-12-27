// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! `wasm32` indirect-table trampoline and host imports for Gale pre-compiled fragment
//! shaders loaded into `wave_wind.wasm` linear memory.

use kitesurf_webgl::math::{Lane4, Lane16};
use kitesurf_webgl::raster::Fast2DTable;
use kitesurf_webgl::shader::gale::CompiledFragShader;
#[cfg(target_arch = "wasm32")]
use kitesurf_webgl::shader::gale::TapeAux;
#[cfg(target_arch = "wasm32")]
use kitesurf_webgl::shader::gale::{
    CTX_OFF_ACTIVE_PTR, CTX_OFF_CUBE_DESCS_PTR, CTX_OFF_DERIV_SCALE, CTX_OFF_DISCARD_MASK_PTR,
    CTX_OFF_FAST_2D_PTR, CTX_OFF_FRAG_X_PTR, CTX_OFF_FRAG_Y_PTR, CTX_OFF_INPUTS_PTR,
    CTX_OFF_OUTS_PTR, CTX_OFF_SAMPLERS_CTX, CTX_OFF_SAMPLE_SCRATCH_PTR, CTX_OFF_TEX2D_DESCS_PTR,
    CTX_OFF_UNIFORMS_PTR,
};
use kitesurf_webgl::shader::ir::TextureSampler;

/// Host execution context shared with emitted Gale shader modules.
#[repr(C)]
pub struct ShaderExecCtx {
    pub inputs_ptr: *const Lane16,
    pub uniforms_ptr: *const f32,
    pub outs_ptr: *mut Lane16,
    pub active_ptr: *const Lane16,
    pub samplers_ctx: *const u8,
    pub sample_scratch_ptr: *mut Lane16,
    pub discard_mask_ptr: *mut u16,
    pub frag_x_ptr: *const Lane4,
    pub frag_y_ptr: *const Lane4,
    pub deriv_scale: f32,
    pub fast_2d_ptr: *const core::ffi::c_void,
    pub tex2d_descs_ptr: *const core::ffi::c_void,
    pub cube_descs_ptr: *const core::ffi::c_void,
}

#[cfg(target_arch = "wasm32")]
const _: () = {
    assert!(core::mem::offset_of!(ShaderExecCtx, inputs_ptr) == CTX_OFF_INPUTS_PTR as usize);
    assert!(core::mem::offset_of!(ShaderExecCtx, uniforms_ptr) == CTX_OFF_UNIFORMS_PTR as usize);
    assert!(core::mem::offset_of!(ShaderExecCtx, outs_ptr) == CTX_OFF_OUTS_PTR as usize);
    assert!(core::mem::offset_of!(ShaderExecCtx, active_ptr) == CTX_OFF_ACTIVE_PTR as usize);
    assert!(core::mem::offset_of!(ShaderExecCtx, samplers_ctx) == CTX_OFF_SAMPLERS_CTX as usize);
    assert!(
        core::mem::offset_of!(ShaderExecCtx, sample_scratch_ptr)
            == CTX_OFF_SAMPLE_SCRATCH_PTR as usize
    );
    assert!(
        core::mem::offset_of!(ShaderExecCtx, discard_mask_ptr) == CTX_OFF_DISCARD_MASK_PTR as usize
    );
    assert!(core::mem::offset_of!(ShaderExecCtx, frag_x_ptr) == CTX_OFF_FRAG_X_PTR as usize);
    assert!(core::mem::offset_of!(ShaderExecCtx, frag_y_ptr) == CTX_OFF_FRAG_Y_PTR as usize);
    assert!(core::mem::offset_of!(ShaderExecCtx, deriv_scale) == CTX_OFF_DERIV_SCALE as usize);
    assert!(core::mem::offset_of!(ShaderExecCtx, fast_2d_ptr) == CTX_OFF_FAST_2D_PTR as usize);
    assert!(
        core::mem::offset_of!(ShaderExecCtx, tex2d_descs_ptr) == CTX_OFF_TEX2D_DESCS_PTR as usize
    );
    assert!(
        core::mem::offset_of!(ShaderExecCtx, cube_descs_ptr) == CTX_OFF_CUBE_DESCS_PTR as usize
    );
    assert!(core::mem::size_of::<ShaderExecCtx>() == 52);
};

#[cfg(target_arch = "wasm32")]
type ShadeBatchFn = extern "C" fn(*mut ShaderExecCtx) -> i32;

#[cfg(target_arch = "wasm32")]
const _: () = assert!(core::mem::size_of::<ShadeBatchFn>() == core::mem::size_of::<usize>());

fn read_active(ctx: &ShaderExecCtx) -> Lane16 {
    if ctx.active_ptr.is_null() {
        Lane16::zero()
    } else {
        unsafe { ctx.active_ptr.read_unaligned() }
    }
}

/// Gale host import: 2D sampler batch call.
/// # Safety
/// `ctx`, `u_ptr`, `v_ptr` and `out_ptr` must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn webgl_gale_sample_2d_16(
    ctx: *mut ShaderExecCtx,
    sampler: u32,
    u_ptr: *const f32,
    v_ptr: *const f32,
    out_ptr: *mut f32,
) {
    if ctx.is_null() || u_ptr.is_null() || v_ptr.is_null() || out_ptr.is_null() {
        return;
    }
    let ctx = unsafe { &*ctx };
    if ctx.samplers_ctx.is_null() {
        return;
    }
    let u = unsafe { u_ptr.cast::<Lane16>().read_unaligned() };
    let v = unsafe { v_ptr.cast::<Lane16>().read_unaligned() };
    let active = read_active(ctx);
    let sampler_impl = unsafe { &*(ctx.samplers_ctx as *const &dyn TextureSampler) };
    let mut out = [Lane16::zero(); 4];
    if !ctx.fast_2d_ptr.is_null() {
        let fast_2d = unsafe { &*(ctx.fast_2d_ptr as *const Fast2DTable<'_>) };
        if let Some(unit) = fast_2d.get(sampler as u8) {
            unit.sample_into(&u, &v, &active, &mut out);
            unsafe { out_ptr.cast::<[Lane16; 4]>().write_unaligned(out) };
            return;
        }
    }
    sampler_impl.sample_2d_16(sampler as u8, &u, &v, &active, &mut out);
    unsafe { out_ptr.cast::<[Lane16; 4]>().write_unaligned(out) };
}

/// Gale host import: cube-map sampler batch call.
/// # Safety
/// `ctx`, `x_ptr`, `y_ptr`, `z_ptr` and `out_ptr` must be valid for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn webgl_gale_sample_cube_16(
    ctx: *mut ShaderExecCtx,
    sampler: u32,
    x_ptr: *const f32,
    y_ptr: *const f32,
    z_ptr: *const f32,
    out_ptr: *mut f32,
) {
    let missing =
        ctx.is_null() || x_ptr.is_null() || y_ptr.is_null() || z_ptr.is_null() || out_ptr.is_null();
    if missing {
        return;
    }
    let ctx = unsafe { &*ctx };
    if ctx.samplers_ctx.is_null() {
        return;
    }
    let x = unsafe { x_ptr.cast::<Lane16>().read_unaligned() };
    let y = unsafe { y_ptr.cast::<Lane16>().read_unaligned() };
    let z = unsafe { z_ptr.cast::<Lane16>().read_unaligned() };
    let active = read_active(ctx);
    let sampler_impl = unsafe { &*(ctx.samplers_ctx as *const &dyn TextureSampler) };
    let mut out = [Lane16::zero(); 4];
    sampler_impl.sample_cube_16(sampler as u8, &x, &y, &z, &active, &mut out);
    unsafe { out_ptr.cast::<[Lane16; 4]>().write_unaligned(out) };
}

/// Gale host import: `pow(base, exp)` for one 16-lane batch.
/// # Safety
/// `base_ptr`, `exp_ptr` and `out_ptr` must be valid `Lane16` buffers for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn webgl_gale_pow_16(
    base_ptr: *const f32,
    exp_ptr: *const f32,
    out_ptr: *mut f32,
) {
    if base_ptr.is_null() || exp_ptr.is_null() || out_ptr.is_null() {
        return;
    }
    let base = unsafe { base_ptr.cast::<Lane16>().read_unaligned() };
    let exp = unsafe { exp_ptr.cast::<Lane16>().read_unaligned() };
    let out = base.pow(exp);
    unsafe { out_ptr.cast::<Lane16>().write_unaligned(out) };
}

/// Runs `shade_batch(ctx_ptr) -> i32` at `slot` in `__indirect_function_table`.
/// # Safety
/// `slot` must index a valid `shade_batch` table entry for a live shader module.
#[cfg(target_arch = "wasm32")]
#[allow(clippy::too_many_arguments)]
fn invoke_table_slot(
    slot: u32,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    fast_2d: &Fast2DTable<'_>,
    active: Lane16,
    outs: &mut [[Lane16; 4]],
    discard_mask: Option<&mut u16>,
    aux: Option<&TapeAux<'_>>,
) -> bool {
    if slot == 0 || outs.is_empty() {
        return false;
    }
    let sampler_ref: &dyn TextureSampler = samplers;
    let sampler_slot: *const &dyn TextureSampler = &sampler_ref;
    let mut sample_scratch = [Lane16::zero(); 7];
    let mut discard_mask = discard_mask;
    let mut ctx = ShaderExecCtx {
        inputs_ptr: inputs.as_ptr(),
        uniforms_ptr: uniforms.as_ptr(),
        outs_ptr: outs[0].as_mut_ptr(),
        active_ptr: &active as *const Lane16,
        samplers_ctx: sampler_slot.cast::<u8>(),
        sample_scratch_ptr: sample_scratch.as_mut_ptr(),
        discard_mask_ptr: discard_mask
            .as_deref_mut()
            .map_or(core::ptr::null_mut(), |mask| mask as *mut u16),
        frag_x_ptr: aux.map_or(core::ptr::null(), |a| a.frag_x.as_ptr()),
        frag_y_ptr: aux.map_or(core::ptr::null(), |a| a.frag_y.as_ptr()),
        deriv_scale: aux.map_or(fast_2d.gale_deriv_scale, |a| a.deriv_scale),
        fast_2d_ptr: fast_2d as *const Fast2DTable<'_> as *const core::ffi::c_void,
        tex2d_descs_ptr: fast_2d.gale_descs_ptr as *const core::ffi::c_void,
        cube_descs_ptr: fast_2d.gale_cube_descs_ptr as *const core::ffi::c_void,
    };
    let func: ShadeBatchFn = unsafe { core::mem::transmute::<usize, ShadeBatchFn>(slot as usize) };
    func(&mut ctx as *mut ShaderExecCtx) != 0
}

/// Builds a compiled fragment shader descriptor for table index `table_index`.
/// # Safety
/// On `wasm32`, `table_index` must be a live `shade_batch` table entry.
pub unsafe fn compiled_frag_shader_from_table_index(
    table_index: u32,
    inputs: u8,
    uniforms: u16,
    has_discard: bool,
    uses_aux: bool,
) -> Option<CompiledFragShader> {
    if table_index == 0 {
        return None;
    }
    #[cfg(target_arch = "wasm32")]
    {
        Some(CompiledFragShader {
            invoker: invoke_table_slot,
            slot: table_index,
            inputs,
            uniforms,
            has_discard,
            uses_aux,
        })
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (inputs, uniforms, has_discard, uses_aux);
        None
    }
}
