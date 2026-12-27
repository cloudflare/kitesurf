// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Narrow `wasm32` FFI trampoline connecting Gale's `__indirect_function_table` slots
//! to `kitesurf_webgl::shader::gale::CompiledFragShader` so `packages/webgl` stays
//! strictly `#![forbid(unsafe_code)]`.

use kitesurf_webgl::math::Lane16;
use kitesurf_webgl::raster::TapeAux;
use kitesurf_webgl::shader::gale::{
    CompiledFragShader, CTX_OFF_ACTIVE_PTR, CTX_OFF_DERIV_SCALE, CTX_OFF_DISCARD_MASK_PTR,
    CTX_OFF_FRAG_X_PTR, CTX_OFF_FRAG_Y_PTR, CTX_OFF_INPUTS_PTR, CTX_OFF_OUTS_PTR,
    CTX_OFF_SAMPLERS_CTX, CTX_OFF_SAMPLE_SCRATCH_PTR, CTX_OFF_UNIFORMS_PTR,
};
use kitesurf_webgl::shader::ir::TextureSampler;

/// `#[repr(C)]` execution context passed to `shade_batch(ctx_ptr: *mut ShaderExecCtx) -> i32`.
#[repr(C)]
pub struct ShaderExecCtx {
    pub inputs_ptr: *const f32,
    pub uniforms_ptr: *const f32,
    pub outs_ptr: *mut f32,
    pub active_ptr: *const f32,
    pub samplers_ctx: *const core::ffi::c_void,
    pub sample_scratch_ptr: *mut f32,
    pub discard_mask_ptr: *mut u16,
    pub frag_x_ptr: *const f32,
    pub frag_y_ptr: *const f32,
    pub deriv_scale: f32,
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
};

struct SamplerBox<'a> {
    samplers: &'a dyn TextureSampler,
}

/// Host import `env.webgl_gale_sample_2d_16` called by Gale-linked shader Wasm modules.
///
/// # Safety
/// `ctx` must come from `invoke_table_slot`, and `u_ptr`/`v_ptr`/`out_ptr` must be valid
/// for 16, 16, and 64 `f32`s respectively.
#[no_mangle]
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
    let exec = &*ctx;
    if exec.samplers_ctx.is_null() || exec.active_ptr.is_null() {
        return;
    }
    let boxed = &*(exec.samplers_ctx as *const SamplerBox<'_>);
    let u = core::ptr::read_unaligned(u_ptr as *const Lane16);
    let v = core::ptr::read_unaligned(v_ptr as *const Lane16);
    let active = core::ptr::read_unaligned(exec.active_ptr as *const Lane16);
    let mut out = [Lane16::zero(); 4];
    boxed
        .samplers
        .sample_2d_16(sampler as u8, &u, &v, &active, &mut out);
    for (i, ch) in out.iter().enumerate() {
        core::ptr::write_unaligned(out_ptr.add(i * 16) as *mut Lane16, *ch);
    }
}

#[cfg(target_arch = "wasm32")]
type TableFragFn = extern "C" fn(*mut ShaderExecCtx) -> i32;

#[cfg(target_arch = "wasm32")]
std::thread_local! {
    static LIVE_SLOTS: core::cell::RefCell<Vec<u32>> = const { core::cell::RefCell::new(Vec::new()) };
}

#[cfg(target_arch = "wasm32")]
fn register_live_slot(slot: u32) {
    if slot == 0 {
        return;
    }
    LIVE_SLOTS.with(|slots| {
        let mut slots = slots.borrow_mut();
        if !slots.contains(&slot) {
            slots.push(slot);
        }
    });
}

#[cfg(target_arch = "wasm32")]
fn is_live_slot(slot: u32) -> bool {
    slot != 0 && LIVE_SLOTS.with(|slots| slots.borrow().contains(&slot))
}

#[cfg(target_arch = "wasm32")]
#[allow(clippy::too_many_arguments)]
fn invoke_table_slot(
    slot: u32,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    active: Lane16,
    outs: &mut [[Lane16; 4]],
    discard_mask: Option<&mut u16>,
    aux: Option<&TapeAux<'_>>,
) -> bool {
    if slot == 0 || !is_live_slot(slot) || outs.is_empty() {
        return false;
    }
    let sampler_box = SamplerBox { samplers };
    let mut sample_scratch = [Lane16::zero(); 6];
    let mut dummy_discard = 0u16;
    let dummy_aux_lane = Lane16::zero();
    let mut ctx = ShaderExecCtx {
        inputs_ptr: inputs.as_ptr().cast::<f32>(),
        uniforms_ptr: uniforms.as_ptr(),
        outs_ptr: outs[0].as_mut_ptr().cast::<f32>(),
        active_ptr: (&active as *const Lane16).cast::<f32>(),
        samplers_ctx: (&sampler_box as *const SamplerBox<'_>).cast::<core::ffi::c_void>(),
        sample_scratch_ptr: sample_scratch.as_mut_ptr().cast::<f32>(),
        discard_mask_ptr: discard_mask.map_or(&mut dummy_discard as *mut u16, |m| m as *mut u16),
        frag_x_ptr: aux.map_or((&dummy_aux_lane as *const Lane16).cast::<f32>(), |a| {
            a.frag_x.as_ptr().cast::<f32>()
        }),
        frag_y_ptr: aux.map_or((&dummy_aux_lane as *const Lane16).cast::<f32>(), |a| {
            a.frag_y.as_ptr().cast::<f32>()
        }),
        deriv_scale: aux.map_or(1.0, |a| a.deriv_scale),
    };
    // `compiled_frag_shader_from_table_index`, each a live `shade_batch` table entry.
    let func: TableFragFn = unsafe { core::mem::transmute::<usize, TableFragFn>(slot as usize) };
    func(&mut ctx) != 0
}

/// Builds a `CompiledFragShader` backed by a Gale-linked `__indirect_function_table` slot.
///
/// # Safety
/// `table_index` must be a live `shade_batch(ctx_ptr: *mut ShaderExecCtx) -> i32` entry
/// installed via `table.grow(1); table.set(index, shade_batch)` on this Wasm instance.
#[cfg(target_arch = "wasm32")]
pub unsafe fn compiled_frag_shader_from_table_index(
    table_index: u32,
    inputs: u8,
    uniforms: u8,
    has_discard: bool,
    uses_aux: bool,
) -> Option<CompiledFragShader> {
    if table_index == 0 {
        return None;
    }
    let shader = CompiledFragShader::new(
        invoke_table_slot,
        table_index,
        inputs,
        uniforms,
        has_discard,
        uses_aux,
    )?;
    register_live_slot(table_index);
    Some(shader)
}

/// Builds a `CompiledFragShader` from a live Gale table slot, or `None` when dynamic Wasm is
/// unavailable (native builds) or `table_index` is not a live `shade_batch` slot.
pub fn frag_shader_from_table_index(
    table_index: u32,
    inputs: u8,
    uniforms: u8,
    has_discard: bool,
    uses_aux: bool,
) -> Option<CompiledFragShader> {
    #[cfg(target_arch = "wasm32")]
    {
        // SAFETY: the callee rejects index 0 and any slot not registered as a live
        // `shade_batch` entry before a call through it is ever made.
        unsafe {
            compiled_frag_shader_from_table_index(
                table_index,
                inputs,
                uniforms,
                has_discard,
                uses_aux,
            )
        }
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let _ = (table_index, inputs, uniforms, has_discard, uses_aux);
        None
    }
}
