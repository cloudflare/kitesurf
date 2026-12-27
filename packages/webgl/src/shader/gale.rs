// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Pure-safe Gale integration contract for pre-compiled fragment shader Wasm modules.
//! `packages/webgl` stays `#![forbid(unsafe_code)]`: this module defines the program digest,
//! ABI constants, emitted Wasm module descriptor, and safe invoker hook. The narrow `wasm32`
//! indirect-table FFI trampoline lives in `packages/core::webgl_gale`.

use crate::math::{Lane4, Lane16};
use crate::raster::Fast2DTable;
use crate::shader::ir::TextureSampler;
use crate::shader::CompiledProgram;

/// Fragment builtins and derivative scale for a tape that reads screen-space ops.
#[derive(Clone, Copy)]
pub struct TapeAux<'a> {
    /// `gl_FragCoord.x` per quad, matching the batch layout.
    pub frag_x: &'a [Lane4; 4],
    /// `gl_FragCoord.y` per quad, matching the batch layout.
    pub frag_y: &'a [Lane4; 4],
    /// Multiplier applied to `dFdx`/`dFdy`/`fwidth`; `0.5` on coarse super-quads.
    pub deriv_scale: f32,
}

/// ABI revision of `ShaderExecCtx` and the emitted module; mixed into every digest.
pub const COMPILED_SHADER_ABI_VERSION: u32 = 1;

/// Fixed `wasm32` byte offsets in `ShaderExecCtx` shared by `wasm_emit` and the host trampoline.
pub const CTX_OFF_INPUTS_PTR: u32 = 0;
pub const CTX_OFF_UNIFORMS_PTR: u32 = 4;
pub const CTX_OFF_OUTS_PTR: u32 = 8;
pub const CTX_OFF_ACTIVE_PTR: u32 = 12;
pub const CTX_OFF_SAMPLERS_CTX: u32 = 16;
pub const CTX_OFF_SAMPLE_SCRATCH_PTR: u32 = 20;
pub const CTX_OFF_DISCARD_MASK_PTR: u32 = 24;
pub const CTX_OFF_FRAG_X_PTR: u32 = 28;
pub const CTX_OFF_FRAG_Y_PTR: u32 = 32;
pub const CTX_OFF_DERIV_SCALE: u32 = 36;
pub const CTX_OFF_FAST_2D_PTR: u32 = 40;
pub const CTX_OFF_TEX2D_DESCS_PTR: u32 = 44;
pub const CTX_OFF_CUBE_DESCS_PTR: u32 = 48;

/// Maximum 2D texture units described in one `ShaderExecCtx` descriptor table.
pub const GALE_MAX_TEX2D_UNITS: usize = 8;

/// Maximum mip levels in one inline [`GaleTex2DDesc`].
pub const GALE_MAX_MIP_LEVELS: usize = 12;

/// Fixed byte size of [`GaleTex2DDesc`]: 12 level entries plus base dimensions and flags.
pub const GALE_TEX2D_DESC_BYTES: u32 = 208;

/// [`GaleTex2DDesc::flags`] bit: each level stores linear four-byte `TexelData::U8` texels.
pub const GALE_TEX2D_FLAG_U8: u32 = 1;

/// [`GaleTex2DDesc::flags`] bit: `wrap_s` repeats (otherwise clamp to edge).
pub const GALE_TEX2D_FLAG_X_REPEAT: u32 = 2;

/// [`GaleTex2DDesc::flags`] bit: `wrap_t` repeats (otherwise clamp to edge).
pub const GALE_TEX2D_FLAG_Y_REPEAT: u32 = 4;

/// [`GaleTex2DDesc::flags`] bit: nearest mip filtering over more than one level.
pub const GALE_TEX2D_FLAG_MIPMAPPED: u32 = 8;

/// [`GaleTex2DDesc::flags`] bit: each level stores two-byte linear `TexelData::Rgb565` words.
pub const GALE_TEX2D_FLAG_RGB565: u32 = 16;

/// [`GaleTex2DDesc::flags`] bit: mixed U8/RGB565 levels, typed per level by
/// [`GALE_LEVEL_RGB565_BIT`].
pub const GALE_TEX2D_FLAG_MIXED: u32 = 32;

/// [`GaleTex2DDesc::flags`] bit: nearest-texel filtering (otherwise bilinear).
pub const GALE_TEX2D_FLAG_NEAREST: u32 = 64;

/// [`GaleTex2DDesc::flags`] bit: texture rows are stored top-down (`UNPACK_FLIP_Y_WEBGL`).
pub const GALE_TEX2D_FLAG_Y_FLIP: u32 = 128;

/// [`GaleMipLevelDesc::w_shift`] bit: the level stores two-byte `TexelData::Rgb565` words;
/// clear means four-byte `TexelData::U8` texels. The shift is `w_shift & 31`.
pub const GALE_LEVEL_RGB565_BIT: u32 = 0x8000_0000;

/// One inline 2D texture mip level: a raw U8 or RGB565 pointer plus POT masks for shift lookups.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct GaleMipLevelDesc {
    pub pixels_ptr: u32,
    pub w_mask: i32,
    pub h_mask: i32,
    pub w_shift: u32,
}

/// Inline 2D texture descriptor read through `CTX_OFF_TEX2D_DESCS_PTR`, carrying POT U8 or
/// RGB565 levels with linear or nearest filtering; any other sampler keeps the host call.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct GaleTex2DDesc {
    pub levels: [GaleMipLevelDesc; GALE_MAX_MIP_LEVELS],
    pub base_w: f32,
    pub base_h: f32,
    pub max_level: u32,
    pub flags: u32,
}

const _: () = assert!(core::mem::size_of::<GaleMipLevelDesc>() == 16);
const _: () = assert!(core::mem::size_of::<GaleTex2DDesc>() == GALE_TEX2D_DESC_BYTES as usize);

/// Maximum cube texture units described in one `ShaderExecCtx` descriptor table.
pub const GALE_MAX_CUBE_UNITS: usize = 8;

/// Maximum mip levels per cube face in one inline [`GaleCubeDesc`].
pub const GALE_MAX_CUBE_LEVELS: usize = 10;

/// Fixed byte size of one [`GaleCubeLevelDesc`].
pub const GALE_CUBE_LEVEL_BYTES: u32 = 16;

/// Fixed byte size of [`GaleCubeDesc`]: six faces of ten level entries plus header fields.
pub const GALE_CUBE_DESC_BYTES: u32 = 976;

/// [`GaleCubeDesc::flags`] bit: the descriptor holds six valid bordered faces.
pub const GALE_CUBE_FLAG_VALID: u32 = 1;

/// [`GaleCubeDesc::flags`] bit: more than one reachable level, nearest-mip sampling.
pub const GALE_CUBE_FLAG_MIPMAPPED: u32 = 2;

/// [`GaleCubeLevelDesc::flags`] bit: the seamless grid stores two-byte RGB565 words.
pub const GALE_CUBE_LEVEL_RGB565: u32 = 1;

/// One cube face mip level: a `(size + 2) x (size + 2)` padded U8 or RGB565 seamless grid.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct GaleCubeLevelDesc {
    pub ptr: u32,
    pub size: i32,
    pub stride: i32,
    pub flags: u32,
}

/// Inline cube texture descriptor read through `CTX_OFF_CUBE_DESCS_PTR`, carrying six
/// seamless-bordered faces from the cached `CubeBorder` grids.
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
pub struct GaleCubeDesc {
    pub faces: [[GaleCubeLevelDesc; GALE_MAX_CUBE_LEVELS]; 6],
    pub base_size: f32,
    pub max_level: u32,
    pub flags: u32,
    pub _pad: u32,
}

const _: () = assert!(core::mem::size_of::<GaleCubeLevelDesc>() == GALE_CUBE_LEVEL_BYTES as usize);
const _: () = assert!(core::mem::size_of::<GaleCubeDesc>() == GALE_CUBE_DESC_BYTES as usize);

/// Build id of the running worker, parsed from the 64-hex-char `WEBGL_BUILD_ID` env var.
pub fn build_id() -> [u8; 32] {
    let Some(raw) = option_env!("WEBGL_BUILD_ID") else {
        return [0u8; 32];
    };
    let bytes = raw.as_bytes();
    if bytes.len() != 64 {
        return [0u8; 32];
    }
    let mut out = [0u8; 32];
    for (slot, pair) in out.iter_mut().zip(bytes.chunks_exact(2)) {
        let (Some(hi), Some(lo)) = (hex_nibble(pair[0]), hex_nibble(pair[1])) else {
            return [0u8; 32];
        };
        *slot = (hi << 4) | lo;
    }
    out
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

const FNV_OFFSET: u64 = 0xcbf2_9ce4_8422_2325;
const FNV_PRIME: u64 = 0x0000_0100_0000_01b3;
const SPLITMIX_GAMMA: u64 = 0x9e37_79b9_7f4a_7c15;

struct DigestHasher(u64);

impl DigestHasher {
    fn bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ u64::from(b)).wrapping_mul(FNV_PRIME);
        }
    }

    fn u64(&mut self, value: u64) {
        self.bytes(&value.to_le_bytes());
    }

    fn finish(self) -> [u8; 32] {
        let mut out = [0u8; 32];
        let mut lane = splitmix64(self.0);
        for chunk in out.chunks_exact_mut(8) {
            lane = splitmix64(lane);
            chunk.copy_from_slice(&lane.to_le_bytes());
        }
        out
    }
}

fn splitmix64(x: u64) -> u64 {
    let z = x.wrapping_add(SPLITMIX_GAMMA);
    let z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    let z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    z ^ (z >> 31)
}

/// Deterministic 32-byte digest of the fragment program for Gale cache keys.
pub fn program_digest(program: &CompiledProgram) -> [u8; 32] {
    let mut h = DigestHasher(FNV_OFFSET);
    h.u64(u64::from(COMPILED_SHADER_ABI_VERSION));
    h.u64(u64::from(program.total_varying_slots));
    h.u64(u64::from(program.fs_uniform_f32s));
    h.u64(program.flat_varying_mask);
    h.u64(program.fs.num_regs as u64);
    h.bytes(format!("{:?}", program.fs.setup_ops).as_bytes());
    h.bytes(format!("{:?}", program.fs.ops).as_bytes());
    h.bytes(format!("{:?}", program.fs.fast_ops).as_bytes());
    h.bytes(format!("{:?}", program.fs.const_inits).as_bytes());
    h.u64(program.fs.uniform_inits.len() as u64);
    for &(reg, slot) in &program.fs.uniform_inits {
        h.u64((u64::from(reg) << 16) | u64::from(slot));
    }
    for &c in &program.fs.const_pool {
        h.bytes(&c.to_le_bytes());
    }
    h.finish()
}

/// Safe host invoker callback for a pre-compiled fragment shader slot.
/// On `wasm32`, `packages/core::webgl_gale` resolves `slot` in `__indirect_function_table`
/// and invokes `shade_batch(ctx_ptr) -> i32`.
pub type CompiledFragInvoker = fn(
    slot: u32,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    fast_2d: &Fast2DTable<'_>,
    active: Lane16,
    outs: &mut [[Lane16; 4]],
    discard_mask: Option<&mut u16>,
    aux: Option<&TapeAux<'_>>,
) -> bool;

/// A pre-compiled fragment kernel and the buffer bounds it reads.
#[derive(Clone, Copy, Debug)]
pub struct CompiledFragShader {
    pub invoker: CompiledFragInvoker,
    pub slot: u32,
    pub inputs: u8,
    pub uniforms: u16,
    pub has_discard: bool,
    pub uses_aux: bool,
}

impl PartialEq for CompiledFragShader {
    fn eq(&self, other: &Self) -> bool {
        core::ptr::fn_addr_eq(self.invoker, other.invoker)
            && self.slot == other.slot
            && self.inputs == other.inputs
            && self.uniforms == other.uniforms
            && self.has_discard == other.has_discard
            && self.uses_aux == other.uses_aux
    }
}

impl Eq for CompiledFragShader {}

/// A fragment program emitted as a standalone `wasm32+simd128` module for Gale.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmittedShaderModule {
    pub abi_version: u32,
    pub build_id: [u8; 32],
    pub program_digest: [u8; 32],
    pub inputs: u8,
    pub uniforms: u16,
    pub has_discard: bool,
    pub uses_aux: bool,
    pub wasm_bytes: Vec<u8>,
}

const _: () = assert!(core::mem::size_of::<Lane16>() == 64);

/// Evaluates a pre-compiled fragment kernel for one 16-lane batch into `outs`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn eval_compiled_frag(
    shader: CompiledFragShader,
    inputs: &[Lane16],
    uniforms: &[f32],
    samplers: &dyn TextureSampler,
    fast_2d: &Fast2DTable<'_>,
    active: Lane16,
    outs: &mut [[Lane16; 4]],
    discard_mask: Option<&mut u16>,
    aux: Option<&TapeAux<'_>>,
) -> bool {
    if (shader.has_discard && discard_mask.is_none())
        || (shader.uses_aux && aux.is_none())
        || shader.slot == 0
        || inputs.len() < usize::from(shader.inputs)
        || uniforms.len() < usize::from(shader.uniforms)
        || outs.is_empty()
    {
        return false;
    }
    (shader.invoker)(
        shader.slot,
        inputs,
        uniforms,
        samplers,
        fast_2d,
        active,
        outs,
        discard_mask,
        aux,
    )
}

/// Emits a standalone `wasm32+simd128` module for a recognized `MicroTape` fragment shader.
pub fn emit_frag_wasm(program: &CompiledProgram) -> Option<EmittedShaderModule> {
    crate::shader::wasm_emit::emit_frag_wasm(program)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{GlApi, NullSampler};

    fn link(fs: &str) -> CompiledProgram {
        let vs = "attribute vec4 a_pos; void main() { gl_Position = a_pos; }";
        compile_and_link(vs, fs, GlApi::WebGl1, &[("a_pos".into(), 0)]).expect("link")
    }

    #[test]
    fn program_digest_is_deterministic_and_sensitive_to_fs_changes() {
        let a = link(
            "precision mediump float; void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }",
        );
        let a2 = link(
            "precision mediump float; void main() { gl_FragColor = vec4(1.0, 0.0, 0.0, 1.0); }",
        );
        let b = link(
            "precision mediump float; void main() { gl_FragColor = vec4(0.0, 1.0, 0.0, 1.0); }",
        );
        assert_eq!(program_digest(&a), program_digest(&a2));
        assert_ne!(program_digest(&a), program_digest(&b));
    }

    #[allow(clippy::too_many_arguments)]
    fn mock_uniform_kernel(
        slot: u32,
        _inputs: &[Lane16],
        uniforms: &[f32],
        _samplers: &dyn TextureSampler,
        _fast_2d: &Fast2DTable<'_>,
        _active: Lane16,
        outs: &mut [[Lane16; 4]],
        _discard_mask: Option<&mut u16>,
        _aux: Option<&TapeAux<'_>>,
    ) -> bool {
        if slot == 0 {
            return false;
        }
        outs[0][0] = Lane16::splat_f32(uniforms[0]);
        outs[0][1] = Lane16::splat_f32(uniforms[1]);
        outs[0][2] = Lane16::splat_f32(uniforms[2]);
        outs[0][3] = Lane16::splat_f32(uniforms[3]);
        true
    }

    #[test]
    fn eval_compiled_frag_runs_invoker_and_writes_rgba() {
        let shader = CompiledFragShader {
            invoker: mock_uniform_kernel,
            slot: 7,
            inputs: 0,
            uniforms: 4,
            has_discard: false,
            uses_aux: false,
        };
        let mut outs = [[Lane16::zero(); 4]];
        let ok = eval_compiled_frag(
            shader,
            &[],
            &[0.25, 0.5, 0.75, 1.0],
            &NullSampler,
            &Fast2DTable::empty(),
            Lane16::splat_f32(1.0),
            &mut outs,
            None,
            None,
        );
        assert!(ok);
        assert_eq!(outs[0][0].0[0].0, [0.25f32.to_bits(); 4]);
        assert_eq!(outs[0][1].0[0].0, [0.5f32.to_bits(); 4]);
        assert_eq!(outs[0][2].0[0].0, [0.75f32.to_bits(); 4]);
        assert_eq!(outs[0][3].0[0].0, [1.0f32.to_bits(); 4]);
    }

    #[test]
    fn eval_compiled_frag_returns_false_on_short_inputs_or_zero_return() {
        let short_inputs = CompiledFragShader {
            invoker: mock_uniform_kernel,
            slot: 7,
            inputs: 2,
            uniforms: 4,
            has_discard: false,
            uses_aux: false,
        };
        let mut outs = [[Lane16::zero(); 4]];
        assert!(!eval_compiled_frag(
            short_inputs,
            &[],
            &[1.0; 4],
            &NullSampler,
            &Fast2DTable::empty(),
            Lane16::splat_f32(1.0),
            &mut outs,
            None,
            None,
        ));
        let fallback_slot = CompiledFragShader {
            invoker: mock_uniform_kernel,
            slot: 0,
            inputs: 0,
            uniforms: 4,
            has_discard: false,
            uses_aux: false,
        };
        assert!(!eval_compiled_frag(
            fallback_slot,
            &[],
            &[1.0; 4],
            &NullSampler,
            &Fast2DTable::empty(),
            Lane16::splat_f32(1.0),
            &mut outs,
            None,
            None,
        ));
    }
}
