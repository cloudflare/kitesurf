// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Draw-time recognizer and SIMD executor for 1D separable weighted texture-tap sums.
//! A straight-line `MicroTape` whose output is `sum_k w_k * texture(uTex, vUv + offset_k)`
//! is resolved once per draw into concrete tap offsets and weights, then evaluated with one
//! unpack per source row instead of one full sampler dispatch per tap.

use super::*;
use crate::draw_state::DrawState;
use crate::target::{ColorPlane, Rect, RenderTarget};
use crate::texture::{
    f32x4_to_f16x4, FilterMode, MipFilterMode, MipLevel, SamplerState, TexFormat, TexelData,
    Texture, TextureTarget, WrapMode,
};
use std::cell::{RefCell, RefMut};
use std::rc::Rc;

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
use crate::texture::f16_to_f32;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
use core::arch::wasm32::v128;

/// Largest tap count the separable plan stores, covering the 23-tap bloom Gaussian blur.
pub(crate) const MAX_SEP_TAPS: usize = 24;
/// Smallest tap count accepted as a separable convolution.
const MIN_SEP_TAPS: usize = 3;
/// Axis-aligned tolerance for a tap's perpendicular offset, in UV units.
const AXIS_UV_EPS: f32 = 1e-6;
/// Largest difference from an integer or half-integer pixel step accepted at draw time.
const HALF_PIXEL_EPS: f32 = 1e-3;

/// One resolved tap: UV offset and per-channel weight.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SepTap {
    pub du: f32,
    pub dv: f32,
    pub w: [f32; 4],
}

impl SepTap {
    const ZERO: Self = Self {
        du: 0.0,
        dv: 0.0,
        w: [0.0; 4],
    };
}

/// A resolved 1D separable blur draw, ready for the SIMD executor.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SeparableDraw {
    pub sampler: u8,
    pub uv_slot: u16,
    pub taps: [SepTap; MAX_SEP_TAPS],
    pub tap_count: u8,
    /// `Some(v)` for output channels written as a constant (e.g. `alpha = 1.0`).
    pub out_const: [Option<f32>; 4],
    /// Optional per-channel clamp applied after the tap sum.
    pub clamp: [Option<(f32, f32)>; 4],
}

impl SeparableDraw {
    fn empty() -> Self {
        Self {
            sampler: 0,
            uv_slot: 0,
            taps: [SepTap::ZERO; MAX_SEP_TAPS],
            tap_count: 0,
            out_const: [None; 4],
            clamp: [None; 4],
        }
    }
}

/// Symbolic value of one temporary lane while walking a tape.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Val {
    Unknown,
    /// Compile-time literal or uniform scalar resolved at draw time.
    Scalar(f32),
    /// A raw interpolated varying slot.
    Varying(u16),
    /// A varying slot plus a constant/uniform scalar offset.
    Uv {
        slot: u16,
        off: f32,
    },
    /// Linear combination of sample taps for one output channel; weights live in the plan.
    Expr {
        mask: u32,
        ch: u8,
    },
}

struct Walk {
    plan: SeparableDraw,
    regs: [Val; MAX_TEMPS],
    /// Bit `i` marks a temporary lane holding an already-consumed sample expression.
    consumed: u32,
    uv_ops_i: usize,
    uv_slot: Option<u16>,
    sampler: Option<u8>,
    /// Bit `ch` marks an output channel already clamped; scaling after a clamp is rejected.
    clamped: u8,
}

impl Walk {
    fn new() -> Self {
        Self {
            plan: SeparableDraw::empty(),
            regs: [Val::Unknown; MAX_TEMPS],
            consumed: 0,
            uv_ops_i: 0,
            uv_slot: None,
            sampler: None,
            clamped: 0,
        }
    }

    fn src_val(&self, src: u8, off: usize, tape: &MicroTape, uniforms: &[f32]) -> Option<Val> {
        match src >> 6 {
            SRC_TEMP => {
                let idx = (usize::from(src & 63) + off) & (MAX_TEMPS - 1);
                Some(self.regs[idx])
            }
            SRC_INPUT => {
                let slot = u16::from(src & 63) + off as u16;
                (slot < 64).then_some(Val::Varying(slot))
            }
            SRC_UNIFORM => {
                let idx = usize::from(src & 63) + off;
                uniforms.get(idx).copied().map(Val::Scalar)
            }
            _ => {
                let idx = (usize::from(src) + off) & (MAX_TAPE_CONSTS - 1);
                Some(Val::Scalar(tape.consts[idx]))
            }
        }
    }

    /// Resolves one operand lane and consumes a temporary sample expression so no weight is
    /// shared by two live expressions.
    fn take_val(&mut self, src: u8, off: usize, tape: &MicroTape, uniforms: &[f32]) -> Option<Val> {
        if src >> 6 == SRC_TEMP {
            let idx = (usize::from(src & 63) + off) & (MAX_TEMPS - 1);
            if self.consumed & (1u32 << idx) != 0 {
                return None;
            }
            let val = self.regs[idx];
            if matches!(val, Val::Expr { .. }) {
                self.consumed |= 1u32 << idx;
            }
            return Some(val);
        }
        self.src_val(src, off, tape, uniforms)
    }

    fn write_val(&mut self, dst: usize, val: Val) {
        let idx = dst & (MAX_TEMPS - 1);
        self.regs[idx] = val;
        self.consumed &= !(1u32 << idx);
    }

    fn resolve_delta(&self, tape: &MicroTape, uniforms: &[f32], nibble: u8) -> Option<f32> {
        let id = usize::from(nibble & 7);
        if id >= usize::from(tape.uv_delta_count) || id >= MAX_UV_DELTAS {
            return None;
        }
        let src = tape.uv_deltas[id];
        let mut v = if src == ZERO_DELTA_BYTE {
            0.0f32
        } else {
            match src >> 6 {
                SRC_UNIFORM => *uniforms.get(usize::from(src & 63))?,
                SRC_CONST => tape.consts[(src as usize) & (MAX_TAPE_CONSTS - 1)],
                _ => return None,
            }
        };
        if nibble & 8 != 0 {
            v = f32::from_bits(v.to_bits() ^ 0x8000_0000);
        }
        Some(v)
    }

    fn uv_of(val: Val) -> Option<(u16, f32)> {
        match val {
            Val::Varying(slot) => Some((slot, 0.0)),
            Val::Uv { slot, off } => Some((slot, off)),
            _ => None,
        }
    }

    fn add_tap(&mut self, sampler: u8, u: Val, v: Val, w: [f32; 4]) -> Option<u8> {
        let (u_slot, du) = Self::uv_of(u)?;
        let (v_slot, dv) = Self::uv_of(v)?;
        if u_slot >= 64 || v_slot != u_slot + 1 {
            return None;
        }
        match self.sampler {
            Some(s) if s != sampler => return None,
            None => self.sampler = Some(sampler),
            _ => {}
        }
        match self.uv_slot {
            Some(s) if s != u_slot => return None,
            None => self.uv_slot = Some(u_slot),
            _ => {}
        }
        let id = usize::from(self.plan.tap_count);
        if id >= MAX_SEP_TAPS {
            return None;
        }
        self.plan.taps[id] = SepTap { du, dv, w };
        self.plan.tap_count += 1;
        Some(id as u8)
    }

    /// Reads a scalar operand lane that must not depend on varyings or samples.
    fn scalar(&mut self, src: u8, tape: &MicroTape, uniforms: &[f32]) -> Option<f32> {
        match self.take_val(src, 0, tape, uniforms)? {
            Val::Scalar(v) => Some(v),
            _ => None,
        }
    }

    /// Applies one weighted sample expression to a run of lanes.
    #[allow(clippy::too_many_arguments)]
    fn sample_fused(&mut self, op: &MicroOp, tape: &MicroTape, uniforms: &[f32]) -> Option<()> {
        let full = op.kind();
        let kind = full & 0x1f;
        let width = usize::from((full >> 5) & 3) + 1;
        let sampler = op.dst() >> 5;
        let base = usize::from(op.dst() & 31);
        if base + width > MAX_TEMPS {
            return None;
        }
        let weight = self.scalar(op.c(), tape, uniforms)?;
        let uv_path = full & 0x80 != 0;
        let (u, v) = if uv_path {
            let u = self.src_val(op.a(), 0, tape, uniforms)?;
            let v = self.src_val(op.b(), 0, tape, uniforms)?;
            let (u_slot, du0) = Self::uv_of(u)?;
            let (v_slot, dv0) = Self::uv_of(v)?;
            if u_slot >= 64 || v_slot != u_slot + 1 {
                return None;
            }
            let packed = *tape.uv_ops.get(self.uv_ops_i)?;
            self.uv_ops_i += 1;
            let du = du0 + self.resolve_delta(tape, uniforms, packed & 0x0f)?;
            let dv = dv0 + self.resolve_delta(tape, uniforms, packed >> 4)?;
            (
                Val::Uv {
                    slot: u_slot,
                    off: du,
                },
                Val::Uv {
                    slot: v_slot,
                    off: dv,
                },
            )
        } else {
            let u = self.src_val(op.a(), 0, tape, uniforms)?;
            let v = self.src_val(op.b(), 0, tape, uniforms)?;
            (u, v)
        };
        let mut w = [0.0f32; 4];
        for slot in w.iter_mut().take(width) {
            *slot = weight;
        }
        let tap = self.add_tap(sampler, u, v, w)?;
        let bit = 1u32 << tap;
        if kind == K_SAMPLE2D_MADD {
            let mut masks = [0u32; 4];
            for (k, slot) in masks.iter_mut().enumerate().take(width) {
                let Some(Val::Expr { mask, ch }) =
                    self.take_val(u8::try_from(base + k).ok()?, 0, tape, uniforms)
                else {
                    return None;
                };
                if usize::from(ch) != k {
                    return None;
                }
                *slot = mask | bit;
            }
            for (k, mask) in masks.iter().enumerate().take(width) {
                self.write_val(
                    base + k,
                    Val::Expr {
                        mask: *mask,
                        ch: k as u8,
                    },
                );
            }
        } else {
            for k in 0..width {
                self.write_val(
                    base + k,
                    Val::Expr {
                        mask: bit,
                        ch: k as u8,
                    },
                );
            }
        }
        Some(())
    }

    fn sample_raw(&mut self, op: &MicroOp, tape: &MicroTape, uniforms: &[f32]) -> Option<()> {
        if op.kind() & 0x80 != 0 {
            return None;
        }
        let dst = usize::from(op.dst() & 31);
        if dst + 4 > MAX_TEMPS {
            return None;
        }
        let u = self.src_val(op.a(), 0, tape, uniforms)?;
        let v = self.src_val(op.b(), 0, tape, uniforms)?;
        let sampler = op.c();
        let tap = self.add_tap(sampler, u, v, [1.0; 4])?;
        let bit = 1u32 << tap;
        for k in 0..4 {
            self.write_val(
                dst + k,
                Val::Expr {
                    mask: bit,
                    ch: k as u8,
                },
            );
        }
        Some(())
    }

    fn combine_expr_add(&mut self, a: Val, b: Val, ch: usize) -> Option<Val> {
        let (Val::Expr { mask: ma, ch: ca }, Val::Expr { mask: mb, ch: cb }) = (a, b) else {
            return None;
        };
        if ca != cb || usize::from(ca) != ch || ma & mb != 0 {
            return None;
        }
        Some(Val::Expr {
            mask: ma | mb,
            ch: ca,
        })
    }

    fn scale_expr(&mut self, val: Val, s: f32) -> Option<Val> {
        let Val::Expr { mask, ch } = val else {
            return None;
        };
        if self.clamped & (1 << ch) != 0 {
            return None;
        }
        let mut m = mask;
        while m != 0 {
            let tap = m.trailing_zeros() as usize;
            m &= m - 1;
            let slot = self.plan.taps.get_mut(tap)?;
            slot.w[usize::from(ch)] *= s;
        }
        Some(val)
    }

    fn add_scalar_pair(a: Val, b: Val, sub: bool) -> Option<Val> {
        match (a, b) {
            (Val::Scalar(x), Val::Scalar(y)) => Some(Val::Scalar(if sub { x - y } else { x + y })),
            (Val::Varying(slot), Val::Scalar(y)) => Some(Val::Uv {
                slot,
                off: if sub { -y } else { y },
            }),
            (Val::Uv { slot, off }, Val::Scalar(y)) => Some(Val::Uv {
                slot,
                off: if sub { off - y } else { off + y },
            }),
            (Val::Scalar(x), Val::Varying(slot)) if !sub => Some(Val::Uv { slot, off: x }),
            _ => None,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn vec_bin(
        &mut self,
        op: &MicroOp,
        tape: &MicroTape,
        uniforms: &[f32],
        sub: bool,
        mul: bool,
    ) -> Option<()> {
        let full = op.kind();
        if full & 0x80 != 0 {
            return None;
        }
        let width = usize::from((full >> 5) & 3) + 1;
        let dst = usize::from(op.dst() & 31);
        if dst + width > MAX_TEMPS {
            return None;
        }
        let mut out = [Val::Unknown; 4];
        for (k, slot) in out.iter_mut().enumerate().take(width) {
            let a = self.take_val(op.a(), k, tape, uniforms)?;
            let b = self.take_val(op.b(), k, tape, uniforms)?;
            *slot = if mul {
                match (a, b) {
                    (Val::Scalar(x), Val::Scalar(y)) => Val::Scalar(x * y),
                    (Val::Expr { .. }, Val::Scalar(s)) => self.scale_expr(a, s)?,
                    (Val::Scalar(s), Val::Expr { .. }) => self.scale_expr(b, s)?,
                    _ => return None,
                }
            } else if sub {
                Self::add_scalar_pair(a, b, true)?
            } else if let (Val::Expr { .. }, Val::Expr { .. }) = (a, b) {
                self.combine_expr_add(a, b, k)?
            } else {
                Self::add_scalar_pair(a, b, false)?
            };
        }
        for (k, val) in out.iter().enumerate().take(width) {
            self.write_val(dst + k, *val);
        }
        Some(())
    }

    fn vec_muls(&mut self, op: &MicroOp, tape: &MicroTape, uniforms: &[f32]) -> Option<()> {
        let full = op.kind();
        if full & 0x80 != 0 {
            return None;
        }
        let width = usize::from((full >> 5) & 3) + 1;
        let dst = usize::from(op.dst() & 31);
        if dst + width > MAX_TEMPS {
            return None;
        }
        let s = self.scalar(op.b(), tape, uniforms)?;
        let mut out = [Val::Unknown; 4];
        for (k, slot) in out.iter_mut().enumerate().take(width) {
            let a = self.take_val(op.a(), k, tape, uniforms)?;
            *slot = match a {
                Val::Scalar(v) => Val::Scalar(v * s),
                Val::Expr { .. } => self.scale_expr(a, s)?,
                _ => return None,
            };
        }
        for (k, val) in out.iter().enumerate().take(width) {
            self.write_val(dst + k, *val);
        }
        Some(())
    }

    #[allow(clippy::too_many_arguments)]
    fn vec_fmadd(
        &mut self,
        op: &MicroOp,
        tape: &MicroTape,
        uniforms: &[f32],
        scalar_factor: bool,
    ) -> Option<()> {
        let full = op.kind();
        if full & 0x80 != 0 {
            return None;
        }
        let width = usize::from((full >> 5) & 3) + 1;
        let dst = usize::from(op.dst() & 31);
        if dst + width > MAX_TEMPS {
            return None;
        }
        let s_scalar = if scalar_factor {
            Some(self.scalar(op.b(), tape, uniforms)?)
        } else {
            None
        };
        let mut out = [Val::Unknown; 4];
        for (k, slot) in out.iter_mut().enumerate().take(width) {
            let a = self.take_val(op.a(), k, tape, uniforms)?;
            let c = self.take_val(op.c(), k, tape, uniforms)?;
            let (base, factor) = if let Some(s) = s_scalar {
                (a, s)
            } else {
                let b = self.take_val(op.b(), k, tape, uniforms)?;
                match b {
                    Val::Scalar(s) => (a, s),
                    _ => match a {
                        Val::Scalar(s) => (b, s),
                        _ => return None,
                    },
                }
            };
            *slot = match (base, c) {
                (Val::Scalar(x), Val::Scalar(z)) => Val::Scalar(x.mul_add(factor, z)),
                (Val::Expr { .. }, Val::Expr { .. }) => {
                    let scaled = self.scale_expr(base, factor)?;
                    let (Val::Expr { mask: ma, ch: ca }, Val::Expr { mask: mb, ch: cb }) =
                        (scaled, c)
                    else {
                        return None;
                    };
                    if ca != cb || usize::from(ca) != k || ma & mb != 0 {
                        return None;
                    }
                    Val::Expr {
                        mask: ma | mb,
                        ch: ca,
                    }
                }
                _ => return None,
            };
        }
        for (k, val) in out.iter().enumerate().take(width) {
            self.write_val(dst + k, *val);
        }
        Some(())
    }

    fn clamp_expr(&mut self, op: &MicroOp, tape: &MicroTape, uniforms: &[f32]) -> Option<()> {
        let full = op.kind();
        let width = usize::from((full >> 5) & 3) + 1;
        let dst = usize::from(op.dst() & 31);
        if dst + width > MAX_TEMPS {
            return None;
        }
        let lo = self.scalar(op.b(), tape, uniforms)?;
        let hi = self.scalar(op.c(), tape, uniforms)?;
        let mut out = [Val::Unknown; 4];
        for (k, slot) in out.iter_mut().enumerate().take(width) {
            let a = self.take_val(op.a(), k, tape, uniforms)?;
            *slot = match a {
                Val::Scalar(v) => Val::Scalar(v.clamp(lo, hi)),
                Val::Expr { mask, ch } => {
                    if usize::from(ch) != k {
                        return None;
                    }
                    let slot = self.plan.clamp.get_mut(usize::from(ch))?;
                    *slot = Some(match *slot {
                        Some((old_lo, old_hi)) => (old_lo.max(lo), old_hi.min(hi)),
                        None => (lo, hi),
                    });
                    self.clamped |= 1 << ch;
                    Val::Expr { mask, ch }
                }
                _ => return None,
            };
        }
        for (k, val) in out.iter().enumerate().take(width) {
            self.write_val(dst + k, *val);
        }
        Some(())
    }

    fn load(&mut self, op: &MicroOp, tape: &MicroTape, uniforms: &[f32]) -> Option<()> {
        let full = op.kind();
        let width = usize::from((full >> 5) & 3) + 1;
        let dst = usize::from(op.dst() & 31);
        if dst + width > MAX_TEMPS {
            return None;
        }
        let base = usize::from(op.a() & 63) | (usize::from(op.c()) << 6);
        let mut out = [Val::Unknown; 4];
        for (k, slot) in out.iter_mut().enumerate().take(width) {
            *slot = match op.a() >> 6 {
                SRC_INPUT => {
                    let s = u16::try_from(base + k).ok()?;
                    if s >= 64 {
                        return None;
                    }
                    Val::Varying(s)
                }
                SRC_UNIFORM => Val::Scalar(*uniforms.get(base + k)?),
                _ => Val::Scalar(tape.consts[(base + k) & (MAX_TAPE_CONSTS - 1)]),
            };
        }
        for (k, val) in out.iter().enumerate().take(width) {
            self.write_val(dst + k, *val);
        }
        Some(())
    }

    fn step(&mut self, op: &MicroOp, tape: &MicroTape, uniforms: &[f32]) -> Option<()> {
        let full = op.kind();
        let kind = full & 0x1f;
        let width = usize::from((full >> 5) & 3) + 1;
        match kind {
            K_SAMPLE2D_MULS | K_SAMPLE2D_MADD => self.sample_fused(op, tape, uniforms),
            K_SAMPLE2D => self.sample_raw(op, tape, uniforms),
            K_LOAD => self.load(op, tape, uniforms),
            K_MOV => {
                if full & 0x80 != 0 || width != 1 {
                    return None;
                }
                let dst = usize::from(op.dst() & 31);
                let val = self.take_val(op.a(), 0, tape, uniforms)?;
                self.write_val(dst, val);
                Some(())
            }
            K_NEG => {
                if full & 0x80 != 0 || width != 1 {
                    return None;
                }
                let dst = usize::from(op.dst() & 31);
                match self.take_val(op.a(), 0, tape, uniforms)? {
                    Val::Scalar(v) => {
                        self.write_val(dst, Val::Scalar(-v));
                        Some(())
                    }
                    _ => None,
                }
            }
            K_ADD | K_SUB | K_MUL => {
                if full & 0x80 != 0 {
                    return None;
                }
                let dst = usize::from(op.dst() & 31);
                if width == 1 {
                    let a = self.take_val(op.a(), 0, tape, uniforms)?;
                    let b = self.take_val(op.b(), 0, tape, uniforms)?;
                    let val = if kind == K_MUL {
                        match (a, b) {
                            (Val::Scalar(x), Val::Scalar(y)) => Val::Scalar(x * y),
                            _ => return None,
                        }
                    } else {
                        Self::add_scalar_pair(a, b, kind == K_SUB)?
                    };
                    self.write_val(dst, val);
                    Some(())
                } else {
                    self.vec_bin(op, tape, uniforms, kind == K_SUB, kind == K_MUL)
                }
            }
            K_DIV => {
                if full & 0x80 != 0 || width != 1 {
                    return None;
                }
                let dst = usize::from(op.dst() & 31);
                let (Val::Scalar(x), Val::Scalar(y)) = (
                    self.take_val(op.a(), 0, tape, uniforms)?,
                    self.take_val(op.b(), 0, tape, uniforms)?,
                ) else {
                    return None;
                };
                self.write_val(dst, Val::Scalar(x / y));
                Some(())
            }
            K_VADD | K_VSUB | K_VMUL => {
                self.vec_bin(op, tape, uniforms, kind == K_VSUB, kind == K_VMUL)
            }
            K_VMULS => self.vec_muls(op, tape, uniforms),
            K_VFMADD => self.vec_fmadd(op, tape, uniforms, false),
            K_VFMADDS => self.vec_fmadd(op, tape, uniforms, true),
            K_CLAMP => {
                if full & 0x80 != 0 || width != 1 {
                    return None;
                }
                self.clamp_expr(op, tape, uniforms)
            }
            K_MIN if full & 0x80 != 0 => self.clamp_expr(op, tape, uniforms),
            _ => None,
        }
    }

    fn finish(mut self, tape: &MicroTape, uniforms: &[f32]) -> Option<SeparableDraw> {
        let out_src = u32::from_le_bytes(tape.out);
        let mut used_mask = 0u32;
        for ch in 0..4 {
            let src = (out_src >> (ch * 8)) as u8;
            if src < 64 {
                let val = self.regs[usize::from(src) & (MAX_TEMPS - 1)];
                match val {
                    Val::Expr { mask, ch: vch } => {
                        if usize::from(vch) != ch {
                            return None;
                        }
                        used_mask |= mask;
                    }
                    Val::Scalar(v) => self.plan.out_const[ch] = Some(v),
                    _ => return None,
                }
            } else {
                match src >> 6 {
                    SRC_UNIFORM => {
                        self.plan.out_const[ch] = Some(*uniforms.get(usize::from(src & 63))?);
                    }
                    SRC_CONST => {
                        self.plan.out_const[ch] =
                            Some(tape.consts[(src as usize) & (MAX_TAPE_CONSTS - 1)]);
                    }
                    _ => return None,
                }
            }
        }
        if used_mask == 0 {
            return None;
        }
        let mut kept = 0usize;
        let mut compacted = [SepTap::ZERO; MAX_SEP_TAPS];
        for (i, tap) in self
            .plan
            .taps
            .iter()
            .enumerate()
            .take(usize::from(self.plan.tap_count))
        {
            if used_mask & (1u32 << i) == 0 {
                continue;
            }
            if !tap.du.is_finite() || !tap.dv.is_finite() || tap.w.iter().any(|w| !w.is_finite()) {
                return None;
            }
            if tap.w.iter().all(|w| *w == 0.0) {
                continue;
            }
            compacted[kept] = *tap;
            kept += 1;
        }
        if !(MIN_SEP_TAPS..=MAX_SEP_TAPS).contains(&kept) {
            return None;
        }
        // Require one pure axis in UV space; diagonal offsets are not a 1D separable blur.
        let any_h = compacted[..kept].iter().any(|t| t.du.abs() > AXIS_UV_EPS);
        let any_v = compacted[..kept].iter().any(|t| t.dv.abs() > AXIS_UV_EPS);
        if any_h && any_v {
            return None;
        }
        if !any_h && !any_v {
            return None;
        }
        self.plan.taps = compacted;
        self.plan.tap_count = kept as u8;
        self.plan.sampler = self.sampler?;
        self.plan.uv_slot = self.uv_slot?;
        Some(self.plan)
    }
}

/// Extracts a 1D separable convolution plan from a compiled tape using the draw's uniforms.
/// Returns `None` for any tape outside the recognized weighted-tap sum shape.
pub(crate) fn try_extract_separable_draw(
    tape: &MicroTape,
    uniforms: &[f32],
) -> Option<SeparableDraw> {
    if tape.has_discard() || tape.uses_aux() {
        return None;
    }
    if usize::from(tape.uniforms) > uniforms.len() {
        return None;
    }
    let ops = tape.ops.get(..usize::from(tape.len))?;
    let mut walk = Walk::new();
    for op in ops {
        walk.step(op, tape, uniforms)?;
    }
    walk.finish(tape, uniforms)
}

/// Screen rect and UV affine of an axis-aligned fullscreen-quad draw. A continuous top-down
/// screen point `(x, y)` maps to `u = u0 + x * du_dx` and `v = v0 + y * dv_dy`; pixel centres
/// sit at `(px + 0.5, py + 0.5)` and 2x2 VRS blocks sample at `(qx + 1, qy + 1)`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct SeparableQuad {
    pub x0: i32,
    pub y0: i32,
    pub x1: i32,
    pub y1: i32,
    pub u0: f32,
    pub du_dx: f32,
    pub v0: f32,
    pub dv_dy: f32,
    pub vrs_2x2: bool,
}

/// Bound texture pixels for the separable executor, borrowing the level's own storage.
#[derive(Clone, Copy)]
enum SepPixels<'a> {
    U8(&'a [u8]),
    F16(&'a [u16]),
    F32(&'a [f32]),
}

enum PlaneMut<'a> {
    U8 {
        bytes: &'a mut [u8],
        stride: usize,
    },
    F16 {
        halves: &'a mut [u16],
        stride: usize,
    },
    F32 {
        floats: &'a mut [f32],
        stride: usize,
    },
}

const INV_255: f32 = 1.0 / 255.0;

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn select_i32(a: v128, b: v128, mask: v128) -> v128 {
    #[cfg(target_feature = "relaxed-simd")]
    {
        core::arch::wasm32::i32x4_relaxed_laneselect(a, b, mask)
    }
    #[cfg(not(target_feature = "relaxed-simd"))]
    {
        core::arch::wasm32::v128_bitselect(a, b, mask)
    }
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn u8x4_to_lane(px: [u8; 4]) -> Lane4 {
    use core::arch::wasm32::{
        f32x4_convert_i32x4, f32x4_mul, f32x4_splat, i32x4, u16x8_extend_low_u8x16,
        u32x4_extend_low_u16x8,
    };
    let word = u32::from_le_bytes(px);
    let v = i32x4(word as i32, 0, 0, 0);
    let u16s = u16x8_extend_low_u8x16(v);
    let u32s = u32x4_extend_low_u16x8(u16s);
    let f = f32x4_convert_i32x4(u32s);
    Lane4(f32x4_mul(f, f32x4_splat(INV_255)))
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn u8x4_to_lane(px: [u8; 4]) -> Lane4 {
    Lane4::from_f32s(
        px[0] as f32 * INV_255,
        px[1] as f32 * INV_255,
        px[2] as f32 * INV_255,
        px[3] as f32 * INV_255,
    )
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn f16x4_to_lane(px: [u16; 4]) -> Lane4 {
    use core::arch::wasm32::{
        f32x4_convert_i32x4, f32x4_mul, f32x4_splat, i32x4_add, i32x4_eq, i32x4_shl, i32x4_splat,
        u32x4_extend_low_u16x8, u32x4_shr, u64x2, v128_and, v128_or,
    };
    let raw64 = u64::from(px[0])
        | (u64::from(px[1]) << 16)
        | (u64::from(px[2]) << 32)
        | (u64::from(px[3]) << 48);
    let raw = u32x4_extend_low_u16x8(u64x2(raw64, 0));
    let sign = i32x4_shl(v128_and(raw, i32x4_splat(0x8000)), 16);
    let abs = v128_and(raw, i32x4_splat(0x7fff));
    let exp = u32x4_shr(abs, 10);
    let mant = v128_and(raw, i32x4_splat(0x03ff));
    let normal = v128_or(
        sign,
        i32x4_add(i32x4_shl(abs, 13), i32x4_splat(0x3800_0000)),
    );
    let sub = v128_or(
        sign,
        f32x4_mul(f32x4_convert_i32x4(mant), f32x4_splat(1.0 / 16_777_216.0)),
    );
    let inf = v128_or(sign, i32x4_splat(0x7f80_0000));
    let special = select_i32(
        inf,
        i32x4_splat(0x7fc0_0000),
        i32x4_eq(mant, i32x4_splat(0)),
    );
    let low = select_i32(sub, normal, i32x4_eq(exp, i32x4_splat(0)));
    let bits = select_i32(special, low, i32x4_eq(exp, i32x4_splat(31)));
    Lane4(bits)
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn f16x4_to_lane(px: [u16; 4]) -> Lane4 {
    Lane4::from_f32s(
        f16_to_f32(px[0]),
        f16_to_f32(px[1]),
        f16_to_f32(px[2]),
        f16_to_f32(px[3]),
    )
}

fn pixels_from_level(level: &MipLevel) -> Option<SepPixels<'_>> {
    if level.width == 0 || level.height == 0 || level.is_srgb() || level.is_integer() {
        return None;
    }
    let count = (level.width as usize).checked_mul(level.height as usize)?;
    let floats = count.checked_mul(4)?;
    match (&level.data, level.format) {
        (TexelData::U8(d), TexFormat::Rgba8) if d.len() >= floats => {
            Some(SepPixels::U8(&d[..floats]))
        }
        (TexelData::F16(d), TexFormat::Rgba16F) if d.len() >= floats => {
            Some(SepPixels::F16(&d[..floats]))
        }
        (TexelData::F32(d), TexFormat::Rgba32F | TexFormat::Rgba16F) if d.len() >= floats => {
            Some(SepPixels::F32(&d[..floats]))
        }
        _ => None,
    }
}

fn validate_texture(tex: &Texture, sampler: &SamplerState) -> Option<(u32, u32)> {
    if tex.target != TextureTarget::Tex2D {
        return None;
    }
    if sampler.min_filter != sampler.mag_filter
        || sampler.wrap_s != WrapMode::ClampToEdge
        || sampler.wrap_t != WrapMode::ClampToEdge
        || sampler.base_level != 0
    {
        return None;
    }
    if sampler.mip_filter != MipFilterMode::None && tex.mip_count() > 1 {
        return None;
    }
    let (w, h) = tex.level_dims(0, 0)?;
    if w == 0 || h == 0 {
        return None;
    }
    match tex.level_format(0, 0)? {
        TexFormat::Rgba8 | TexFormat::Rgba16F | TexFormat::Rgba32F => Some((w, h)),
        _ => None,
    }
}

fn unpack_row(pixels: SepPixels<'_>, row: usize, w: usize, out: &mut [Lane4]) {
    let base = row.saturating_mul(w);
    match pixels {
        SepPixels::U8(d) => {
            let Some(src) = d.get(base * 4..(base + w) * 4) else {
                out[..w].fill(Lane4::zero());
                return;
            };
            for (dst, px) in out.iter_mut().take(w).zip(src.chunks_exact(4)) {
                *dst = u8x4_to_lane([px[0], px[1], px[2], px[3]]);
            }
        }
        SepPixels::F16(d) => {
            let Some(src) = d.get(base * 4..(base + w) * 4) else {
                out[..w].fill(Lane4::zero());
                return;
            };
            for (dst, px) in out.iter_mut().take(w).zip(src.chunks_exact(4)) {
                *dst = f16x4_to_lane([px[0], px[1], px[2], px[3]]);
            }
        }
        SepPixels::F32(d) => {
            let Some(src) = d.get(base * 4..(base + w) * 4) else {
                out[..w].fill(Lane4::zero());
                return;
            };
            for (dst, px) in out.iter_mut().take(w).zip(src.chunks_exact(4)) {
                *dst = Lane4::from_f32s(px[0], px[1], px[2], px[3]);
            }
        }
    }
}

fn push_term(out: &mut Vec<(i32, Lane4)>, d: i32, w: Lane4) {
    if let Some(slot) = out.iter_mut().find(|(existing, _)| *existing == d) {
        slot.1 = slot.1.add(w);
        return;
    }
    out.push((d, w));
}

fn add_weighted_taps(
    taps: &[(i32, Lane4)],
    frac: f32,
    linear: bool,
    out: &mut Vec<(i32, Lane4)>,
) -> Option<()> {
    out.clear();
    for &(off2, w) in taps {
        if w.to_f32s().iter().all(|x| *x == 0.0) {
            continue;
        }
        let off = off2 as f32 * 0.5;
        let xk = frac + off;
        let fl = xk.floor();
        if !fl.is_finite() || fl.abs() > 1e9 {
            return None;
        }
        let d0 = fl as i32;
        if linear {
            let f = xk - fl;
            if f < 1.0 {
                push_term(out, d0, w.mul(Lane4::splat_f32(1.0 - f)));
            }
            if f > 0.0 {
                push_term(out, d0 + 1, w.mul(Lane4::splat_f32(f)));
            }
        } else {
            push_term(out, d0, w);
        }
    }
    out.retain(|(_, w)| w.to_f32s().iter().any(|x| *x != 0.0));
    (!out.is_empty()).then_some(())
}

fn dense_from_terms(terms: &[(i32, Lane4)], dense: &mut Vec<Lane4>) -> Option<i32> {
    let mut dmin = i32::MAX;
    let mut dmax = i32::MIN;
    for &(d, _) in terms {
        dmin = dmin.min(d);
        dmax = dmax.max(d);
    }
    let len = i32::checked_sub(dmax, dmin)?.checked_add(1)?;
    if len <= 0 || len > 2048 {
        return None;
    }
    dense.clear();
    if !checked_resize_scratch(dense, len as usize, 2048, Lane4::zero()) {
        return None;
    }
    for &(d, w) in terms {
        if let Some(slot) = dense.get_mut((d - dmin) as usize) {
            *slot = slot.add(w);
        }
    }
    Some(dmin)
}

/// Per-draw post-processing folded into lane masks and bounds so the row loop has no
/// per-channel `Option` branches. `force_alpha` overrides channel 3's output constant.
#[derive(Clone, Copy)]
struct RowOut {
    const_mask: Lane4,
    const_vals: Lane4,
    lo: Lane4,
    hi: Lane4,
    has_clamp: bool,
    has_const: bool,
}

impl RowOut {
    fn new(plan: &SeparableDraw, force_alpha: bool) -> Self {
        let mut const_bools = [false; 4];
        let mut const_vals = [0.0f32; 4];
        let mut lo = [f32::NEG_INFINITY; 4];
        let mut hi = [f32::INFINITY; 4];
        for ch in 0..4 {
            let constant = if ch == 3 && force_alpha {
                Some(1.0)
            } else {
                plan.out_const[ch]
            };
            if let Some(v) = constant {
                const_bools[ch] = true;
                const_vals[ch] = v;
            } else if let Some((l, h)) = plan.clamp[ch] {
                lo[ch] = l;
                hi[ch] = h;
            }
        }
        let has_clamp = lo
            .iter()
            .zip(hi.iter())
            .any(|(l, h)| *l != f32::NEG_INFINITY || *h != f32::INFINITY);
        let has_const = const_bools.iter().any(|b| *b);
        let out = Self {
            const_mask: Lane4::mask_from_bools(const_bools),
            const_vals: Lane4::from_f32s(
                const_vals[0],
                const_vals[1],
                const_vals[2],
                const_vals[3],
            ),
            lo: Lane4::from_f32s(lo[0], lo[1], lo[2], lo[3]),
            hi: Lane4::from_f32s(hi[0], hi[1], hi[2], hi[3]),
            has_clamp,
            has_const,
        };
        debug_assert_eq!(
            out.has_clamp,
            out.lo
                .to_f32s()
                .iter()
                .zip(out.hi.to_f32s().iter())
                .any(|(l, h)| *l != f32::NEG_INFINITY || *h != f32::INFINITY)
        );
        debug_assert_eq!(
            out.has_const,
            out.const_mask.to_bits().iter().any(|b| *b != 0)
        );
        out
    }

    /// Applies per-channel clamp and constant overrides branchlessly; `lo`/`hi` are `-inf`/`+inf`
    /// for unclamped channels and `const_mask` is zero for non-constant channels, so the same
    /// select sequence is an identity there. Comparisons keep a NaN input instead of picking a
    /// bound, matching `f32::clamp`.
    #[inline(always)]
    fn apply(self, px: Lane4) -> Lane4 {
        let below = px.lt(self.lo);
        let above = px.gt(self.hi);
        let clamped = Lane4::select(below, self.lo, px);
        let clamped = Lane4::select(above, self.hi, clamped);
        Lane4::select(self.const_mask, self.const_vals, clamped)
    }
}

fn write_row(
    plane: &mut PlaneMut<'_>,
    y: usize,
    x0: usize,
    samples: &[Lane4],
    vrs: bool,
    out: RowOut,
) {
    match plane {
        PlaneMut::U8 { bytes, stride } => {
            write_u8_row(bytes, *stride, y, x0, samples, vrs, out);
        }
        PlaneMut::F16 { halves, stride } => {
            write_f16_row(halves, *stride, y, x0, samples, vrs, out);
        }
        PlaneMut::F32 { floats, stride } => {
            write_f32_row(floats, *stride, y, x0, samples, vrs, out);
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn write_u8_row(
    bytes: &mut [u8],
    stride: usize,
    y: usize,
    x0: usize,
    samples: &[Lane4],
    vrs: bool,
    out: RowOut,
) {
    let count_px = samples.len() * if vrs { 2 } else { 1 };
    if count_px == 0 {
        return;
    }
    let row_start = (y * stride + x0) * 4;
    let row_end = row_start + count_px * 4;
    let Some(dst) = bytes.get_mut(row_start..row_end) else {
        return;
    };
    if vrs {
        let (chunks, _) = dst.as_chunks_mut::<8>();
        for (px, chunk) in samples.iter().zip(chunks.iter_mut()) {
            let word = u32::from_le_bytes(out.apply(*px).to_u8x4());
            let pair = u64::from(word) | (u64::from(word) << 32);
            *chunk = pair.to_le_bytes();
        }
    } else {
        let (chunks, _) = dst.as_chunks_mut::<4>();
        for (px, chunk) in samples.iter().zip(chunks.iter_mut()) {
            *chunk = out.apply(*px).to_u8x4();
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn write_f32_row(
    floats: &mut [f32],
    stride: usize,
    y: usize,
    x0: usize,
    samples: &[Lane4],
    vrs: bool,
    out: RowOut,
) {
    let count_px = samples.len() * if vrs { 2 } else { 1 };
    if count_px == 0 {
        return;
    }
    let row_start = (y * stride + x0) * 4;
    let row_end = row_start + count_px * 4;
    let Some(dst) = floats.get_mut(row_start..row_end) else {
        return;
    };
    if vrs {
        let (chunks, _) = dst.as_chunks_mut::<8>();
        for (px, chunk) in samples.iter().zip(chunks.iter_mut()) {
            let c = out.apply(*px).to_f32s();
            *chunk = [c[0], c[1], c[2], c[3], c[0], c[1], c[2], c[3]];
        }
    } else {
        let (chunks, _) = dst.as_chunks_mut::<4>();
        for (px, chunk) in samples.iter().zip(chunks.iter_mut()) {
            *chunk = out.apply(*px).to_f32s();
        }
    }
}

/// Writes one `Rgba16F` row through the SIMD `f32x4_to_f16x4`, duplicating halves for VRS.
#[allow(clippy::too_many_arguments)]
fn write_f16_row(
    halves: &mut [u16],
    stride: usize,
    y: usize,
    x0: usize,
    samples: &[Lane4],
    vrs: bool,
    out: RowOut,
) {
    let count_px = samples.len() * if vrs { 2 } else { 1 };
    if count_px == 0 {
        return;
    }
    let row_start = (y * stride + x0) * 4;
    let row_end = row_start + count_px * 4;
    let Some(dst) = halves.get_mut(row_start..row_end) else {
        return;
    };
    if vrs {
        let (chunks, _) = dst.as_chunks_mut::<8>();
        for (px, chunk) in samples.iter().zip(chunks.iter_mut()) {
            let h = f32x4_to_f16x4(out.apply(*px));
            *chunk = [h[0], h[1], h[2], h[3], h[0], h[1], h[2], h[3]];
        }
    } else {
        let (chunks, _) = dst.as_chunks_mut::<4>();
        for (px, chunk) in samples.iter().zip(chunks.iter_mut()) {
            *chunk = f32x4_to_f16x4(out.apply(*px));
        }
    }
}

/// Duplicates the written row `y` into `y + 1` for 2x2 VRS without recomputing the samples.
fn duplicate_row(plane: &mut PlaneMut<'_>, y: usize, x0: usize, count_px: usize) {
    match plane {
        PlaneMut::U8 { bytes, stride } => {
            let row_start = (y * *stride + x0) * 4;
            let row_end = row_start + count_px * 4;
            let next_start = row_start + *stride * 4;
            if next_start + count_px * 4 <= bytes.len() {
                bytes.copy_within(row_start..row_end, next_start);
            }
        }
        PlaneMut::F16 { halves, stride } => {
            let row_start = (y * *stride + x0) * 4;
            let row_end = row_start + count_px * 4;
            let next_start = row_start + *stride * 4;
            if next_start + count_px * 4 <= halves.len() {
                halves.copy_within(row_start..row_end, next_start);
            }
        }
        PlaneMut::F32 { floats, stride } => {
            let row_start = (y * *stride + x0) * 4;
            let row_end = row_start + count_px * 4;
            let next_start = row_start + *stride * 4;
            if next_start + count_px * 4 <= floats.len() {
                floats.copy_within(row_start..row_end, next_start);
            }
        }
    }
}

/// Reusable per-thread scratch buffers for the separable executor.
#[derive(Default)]
struct SeparableScratch {
    cache_keys: Vec<i32>,
    cache_data: Vec<Lane4>,
    row_scratch: Vec<Lane4>,
    out_row: Vec<Lane4>,
    terms: Vec<(i32, Lane4)>,
    slots: Vec<usize>,
    cols: Vec<(usize, usize, f32)>,
    dense: Vec<Lane4>,
    h_row0: Vec<Lane4>,
    h_row1: Vec<Lane4>,
    h_buf: Vec<Lane4>,
}

thread_local! {
    static SEP_SCRATCH: RefCell<SeparableScratch> = RefCell::new(SeparableScratch::default());
}

/// Element capacity a `Lane4` scratch vector retains between passes (64 KiB).
const SEP_SCRATCH_RETAIN_CAP_LANE4: usize = 4096;
/// Byte capacity any scratch vector retains between passes.
const SEP_SCRATCH_RETAIN_BYTES: usize =
    SEP_SCRATCH_RETAIN_CAP_LANE4 * core::mem::size_of::<Lane4>();
/// Largest `h_buf` length the horizontal pass accepts (1 MiB of `Lane4`).
const MAX_SEP_HBUF_ELEMS: usize = 1 << 16;

/// Clears a scratch buffer and frees it when it outgrew the retained byte cap.
fn release_sep_vec<T>(values: &mut Vec<T>) {
    values.clear();
    let keep = (SEP_SCRATCH_RETAIN_BYTES / core::mem::size_of::<T>().max(1)).max(1);
    if values.capacity() > keep {
        *values = Vec::new();
    }
}

/// Clears and shrinks every scratch buffer so no pixel data stays pinned in TLS.
fn release_sep_scratch(scratch: &mut SeparableScratch) {
    release_sep_vec(&mut scratch.cache_keys);
    release_sep_vec(&mut scratch.cache_data);
    release_sep_vec(&mut scratch.row_scratch);
    release_sep_vec(&mut scratch.out_row);
    release_sep_vec(&mut scratch.terms);
    release_sep_vec(&mut scratch.slots);
    release_sep_vec(&mut scratch.cols);
    release_sep_vec(&mut scratch.dense);
    release_sep_vec(&mut scratch.h_row0);
    release_sep_vec(&mut scratch.h_row1);
    release_sep_vec(&mut scratch.h_buf);
}

/// RAII guard that releases the thread-local scratch on drop, including early
/// returns and unwinds, so buffers never stay pinned across contexts.
struct SepScratchGuard<'a> {
    scratch: Option<RefMut<'a, SeparableScratch>>,
}

impl Drop for SepScratchGuard<'_> {
    fn drop(&mut self) {
        if let Some(scratch) = self.scratch.as_mut() {
            release_sep_scratch(scratch);
        }
    }
}

/// Resizes a scratch vector to `len`, rejecting lengths above `cap_limit` and
/// returning `false` when the allocation fails instead of panicking or OOMing.
fn checked_resize_scratch<T: Clone>(
    values: &mut Vec<T>,
    len: usize,
    cap_limit: usize,
    fill: T,
) -> bool {
    if len > cap_limit {
        return false;
    }
    if values.len() < len && values.try_reserve(len - values.len()).is_err() {
        return false;
    }
    values.resize(len, fill);
    true
}

/// Runs `f` against the thread-local scratch, or private vectors when it is unavailable.
fn with_sep_scratch<R>(mut f: impl FnMut(&mut SeparableScratch) -> R) -> R {
    let done = SEP_SCRATCH.try_with(|cell| {
        let mut guard = SepScratchGuard {
            scratch: cell.try_borrow_mut().ok(),
        };
        let scratch = guard.scratch.as_mut()?;
        Some(f(scratch))
    });
    done.ok()
        .flatten()
        .unwrap_or_else(|| f(&mut SeparableScratch::default()))
}

/// Checked span of `h_buf` for the integer-step horizontal path: returns
/// `(padded_origin, start0, plen, guard)` or `None` when the UV step or sample
/// count overflows `i32` or needs more than `MAX_SEP_HBUF_ELEMS` elements.
fn horizontal_span(
    base0: i32,
    step_i: i32,
    n_samples: usize,
    dmin: i32,
    dense_len: usize,
) -> Option<(i32, i32, usize, usize)> {
    let n_last = i64::try_from(n_samples).ok()?.checked_sub(1)?;
    let base0_i = i64::from(base0);
    let base_last = n_last
        .checked_mul(i64::from(step_i))?
        .checked_add(base0_i)?;
    let (lo_base, hi_base) = if base_last >= base0_i {
        (base0_i, base_last)
    } else {
        (base_last, base0_i)
    };
    let dmin_i = i64::from(dmin);
    let padded_origin_i = lo_base.checked_add(dmin_i)?;
    let hi = hi_base
        .checked_add(dmin_i)?
        .checked_add(i64::try_from(dense_len).ok()?.checked_sub(1)?)?;
    let plen_i = hi.checked_sub(padded_origin_i)?.checked_add(1)?;
    let plen = usize::try_from(plen_i).ok()?;
    if plen == 0 || plen > MAX_SEP_HBUF_ELEMS {
        return None;
    }
    let start0 = i32::try_from(base0_i.checked_sub(padded_origin_i)?.checked_add(dmin_i)?).ok()?;
    let padded_origin = i32::try_from(padded_origin_i).ok()?;
    let rem = (plen_i - i64::from(start0)).rem_euclid(256) as usize;
    let guard = if dense_len < 256 {
        dense_len.saturating_sub(rem)
    } else {
        0
    };
    Some((padded_origin, start0, plen, guard))
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn run_horizontal(
    taps: &[(i32, Lane4)],
    out: RowOut,
    pixels: SepPixels<'_>,
    src_w: usize,
    src_h: usize,
    filter: FilterMode,
    quad: SeparableQuad,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    vrs: bool,
    flip_v: bool,
    plane: &mut PlaneMut<'_>,
    scratch: &mut SeparableScratch,
) -> bool {
    let w = src_w;
    let h = src_h;
    let linear = filter == FilterMode::Linear;
    let Some(span_x) = x1.checked_sub(x0) else {
        return false;
    };
    let n_samples = if vrs { span_x / 2 } else { span_x };
    if n_samples == 0 || n_samples > MAX_SEP_HBUF_ELEMS {
        return false;
    }
    let (row0, terms) = (&mut scratch.h_row0, &mut scratch.terms);
    let buf = &mut scratch.h_buf;
    let (row1, dense) = (&mut scratch.h_row1, &mut scratch.dense);
    if !checked_resize_scratch(row0, w, MAX_SEP_HBUF_ELEMS, Lane4::zero())
        || !checked_resize_scratch(row1, w, MAX_SEP_HBUF_ELEMS, Lane4::zero())
    {
        return false;
    }
    let x_s0 = if vrs {
        x0 as f32 + 1.0
    } else {
        x0 as f32 + 0.5
    };
    let sample_step = if vrs { 2.0 } else { 1.0 };
    let cx_of = |x_s: f32| {
        let u = quad.u0 + x_s * quad.du_dx;
        if linear {
            u * w as f32 - 0.5
        } else {
            u * w as f32
        }
    };
    let cx0 = cx_of(x_s0);
    if !cx0.is_finite() || cx0.abs() > 1e9 {
        return false;
    }
    let step_texels = quad.du_dx * w as f32 * sample_step;
    if !step_texels.is_finite() {
        return false;
    }
    let integer_step = (step_texels - step_texels.round()).abs() <= 1e-4;
    let mut step_i = 0i32;
    let mut padded_origin = 0i32;
    let mut plen = 0usize;
    let mut start0 = 0i32;
    let mut guard = 0usize;
    if integer_step {
        let step_f = step_texels.round();
        if !step_f.is_finite() || step_f.abs() > 1e9 {
            return false;
        }
        step_i = step_f as i32;
        let fl0 = cx0.floor();
        if !fl0.is_finite() || fl0.abs() > 1e9 {
            return false;
        }
        let base0 = fl0 as i32;
        let frac = cx0 - fl0;
        if add_weighted_taps(taps, frac, linear, terms).is_none() {
            return false;
        }
        let Some(dmin) = dense_from_terms(terms, dense) else {
            return false;
        };
        let Some((origin, start, len, pad)) =
            horizontal_span(base0, step_i, n_samples, dmin, dense.len())
        else {
            return false;
        };
        padded_origin = origin;
        start0 = start;
        plen = len;
        guard = pad;
    }
    let Some(buf_len) = plen
        .checked_add(guard)
        .and_then(|v| v.checked_add(n_samples))
    else {
        return false;
    };
    if !checked_resize_scratch(buf, buf_len, MAX_SEP_HBUF_ELEMS, Lane4::zero()) {
        return false;
    }
    let Some((padded, samples)) = buf.get_mut(..buf_len).and_then(|b| {
        let (padded, samples) = b.split_at_mut_checked(plen + guard)?;
        Some((padded.get_mut(..plen)?, samples))
    }) else {
        return false;
    };
    // Row-loop invariants: the padded fill span and the fast-path window bound never change.
    let left = (-padded_origin).clamp(0, plen as i32) as usize;
    let src_start = (padded_origin + left as i32).max(0) as usize;
    let mid = w.saturating_sub(src_start).min(plen - left);
    let fast_dense = integer_step && step_i == 1 && !dense.is_empty();
    let s0 = if start0 < 0 { 0 } else { start0 as usize };
    let fits = start0 >= 0
        && s0
            .checked_add(n_samples)
            .and_then(|v| v.checked_add(dense.len().saturating_sub(1)))
            .is_some_and(|v| v <= plen);
    if fast_dense && !fits {
        return false;
    }
    let row_step = if vrs { 2 } else { 1 };
    let wm1 = w as i32 - 1;
    for py in (y0..y1).step_by(row_step) {
        let sy = if vrs {
            py as f32 + 1.0
        } else {
            py as f32 + 0.5
        };
        let mut v = quad.v0 + sy * quad.dv_dy;
        if flip_v {
            v = 1.0 - v;
        }
        if !v.is_finite() {
            return false;
        }
        let cy = if linear {
            v * h as f32 - 0.5
        } else {
            v * h as f32
        };
        if !cy.is_finite() || cy.abs() > 1e9 {
            return false;
        }
        let fy_floor = cy.floor();
        let fy = cy - fy_floor;
        let iy = fy_floor as i32;
        let r0 = iy.clamp(0, h as i32 - 1) as usize;
        unpack_row(pixels, r0, w, row0);
        let r1 = (iy + 1).clamp(0, h as i32 - 1) as usize;
        if linear && fy != 0.0 && r1 != r0 {
            unpack_row(pixels, r1, w, row1);
            let fy_l = Lane4::splat_f32(fy);
            for (a, b) in row0.iter_mut().zip(row1.iter()) {
                *a = b.sub(*a).mul(fy_l).add(*a);
            }
        }
        if integer_step {
            let first = row0.first().copied().unwrap_or_else(Lane4::zero);
            let last = row0.last().copied().unwrap_or(first);
            let Some(head) = padded.get_mut(..left) else {
                return false;
            };
            head.fill(first);
            if mid > 0 {
                let (Some(dst), Some(src)) = (
                    padded.get_mut(left..left + mid),
                    row0.get(src_start..src_start + mid),
                ) else {
                    return false;
                };
                dst.copy_from_slice(src);
            }
            let Some(tail) = padded.get_mut(left + mid..) else {
                return false;
            };
            tail.fill(last);
            if fast_dense {
                let Some(w0) = dense.first().copied() else {
                    return false;
                };
                let Some(base) = padded.get(s0..s0 + n_samples) else {
                    return false;
                };
                for (out, &px) in samples.iter_mut().zip(base) {
                    *out = px.mul(w0);
                }
                let mut k = 1usize;
                while let Some([wa, wb, wc, wd]) = dense.get(k..k + 4) {
                    let Some(win) = padded.get(s0 + k..s0 + k + n_samples + 3) else {
                        return false;
                    };
                    for (out, w4) in samples.iter_mut().zip(win.windows(4)) {
                        let &[a, b, c, d] = w4 else {
                            continue;
                        };
                        *out = d.mul_add(*wd, c.mul_add(*wc, b.mul_add(*wb, a.mul_add(*wa, *out))));
                    }
                    k += 4;
                }
                while let Some(wk) = dense.get(k).copied() {
                    let Some(pk) = padded.get(s0 + k..s0 + k + n_samples) else {
                        return false;
                    };
                    for (out, &px) in samples.iter_mut().zip(pk) {
                        *out = px.mul_add(wk, *out);
                    }
                    k += 1;
                }
            } else {
                for (j, out) in samples.iter_mut().enumerate() {
                    let start = (start0 + j as i32 * step_i) as usize;
                    let Some(window) = start
                        .checked_add(dense.len())
                        .and_then(|end| padded.get(start..end))
                    else {
                        return false;
                    };
                    let mut acc = Lane4::zero();
                    for (px, wgt) in window.iter().zip(dense.iter()) {
                        acc = px.mul_add(*wgt, acc);
                    }
                    *out = acc;
                }
            }
        } else {
            for (j, out) in samples.iter_mut().enumerate() {
                let cx = cx0 + j as f32 * step_texels;
                let fl = cx.floor();
                if !fl.is_finite() || fl.abs() > 1e9 {
                    return false;
                }
                let base = fl as i32;
                let frac = cx - fl;
                let mut acc = Lane4::zero();
                for &(off2, wgt) in taps {
                    let xk = frac + off2 as f32 * 0.5;
                    let d0 = xk.floor() as i32;
                    let i0 = (base + d0).clamp(0, wm1) as usize;
                    let Some(&px0) = row0.get(i0) else {
                        return false;
                    };
                    if linear {
                        let f = xk - d0 as f32;
                        let i1 = (base + d0 + 1).clamp(0, wm1) as usize;
                        let w0 = wgt.mul(Lane4::splat_f32(1.0 - f));
                        let w1 = wgt.mul(Lane4::splat_f32(f));
                        let Some(&px1) = row0.get(i1) else {
                            return false;
                        };
                        acc = px0.mul_add(w0, acc);
                        acc = px1.mul_add(w1, acc);
                    } else {
                        acc = px0.mul_add(wgt, acc);
                    }
                }
                *out = acc;
            }
        }
        write_row(plane, py, x0, samples, vrs, out);
        if vrs {
            duplicate_row(plane, py, x0, x1 - x0);
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
#[inline(never)]
fn run_vertical(
    taps: &[(i32, Lane4)],
    out: RowOut,
    pixels: SepPixels<'_>,
    src_w: usize,
    src_h: usize,
    filter: FilterMode,
    quad: SeparableQuad,
    x0: usize,
    y0: usize,
    x1: usize,
    y1: usize,
    vrs: bool,
    flip_v: bool,
    plane: &mut PlaneMut<'_>,
    scratch: &mut SeparableScratch,
) -> bool {
    let w = src_w;
    let h = src_h;
    let linear = filter == FilterMode::Linear;
    let Some(span_x) = x1.checked_sub(x0) else {
        return false;
    };
    let n_samples = if vrs { span_x / 2 } else { span_x };
    if n_samples == 0 {
        return false;
    }
    let (cache_keys, cache_data) = (&mut scratch.cache_keys, &mut scratch.cache_data);
    let (row_scratch, out_row) = (&mut scratch.row_scratch, &mut scratch.out_row);
    let (terms, slots) = (&mut scratch.terms, &mut scratch.slots);
    let cols = &mut scratch.cols;
    cols.clear();
    if cols.try_reserve(n_samples).is_err() {
        return false;
    }
    let wm1 = w as i32 - 1;
    let mut identity_x = n_samples == w;
    for j in 0..n_samples {
        let x_s = if vrs {
            x0 as f32 + 1.0 + 2.0 * j as f32
        } else {
            x0 as f32 + 0.5 + j as f32
        };
        let u = quad.u0 + x_s * quad.du_dx;
        if !u.is_finite() {
            return false;
        }
        let cx = if linear {
            u * w as f32 - 0.5
        } else {
            u * w as f32
        };
        if !cx.is_finite() || cx.abs() > 1e9 {
            return false;
        }
        let fl = cx.floor();
        let t0 = fl as i32;
        let c0 = t0.clamp(0, wm1) as usize;
        let c1 = (t0 + 1).clamp(0, wm1) as usize;
        let f = cx - fl;
        if c0 != j || (linear && f != 0.0) {
            identity_x = false;
        }
        cols.push((c0, c1, f));
    }
    let mut off_min = f32::INFINITY;
    let mut off_max = f32::NEG_INFINITY;
    for &(off2, _) in taps {
        let off = off2 as f32 * 0.5;
        off_min = off_min.min(off);
        off_max = off_max.max(off);
    }
    let span = ((off_max - off_min).ceil() as i64 + 3).max(1) as usize;
    let cap = span.min(h).max(1);
    if span > 64 || cap.saturating_mul(n_samples) > (1 << 16) {
        return false;
    }
    // Pad strides that are multiples of 64 Lane4 (1 KiB) by 3 Lane4 (48 B) so neither
    // 4 KiB page offsets (256 Lane4) nor 1 KiB set-associativity groups alias across the
    // concurrent vertical gather streams.
    let row_stride = n_samples + usize::from(n_samples.is_multiple_of(64)) * 3;
    // Accumulate in 64-pixel strips (1 KiB per tap strip) so every active tap strip stays
    // resident in the 32 KiB L1D instead of evicting its neighbours.
    const STRIP: usize = 64;
    cache_keys.clear();
    let cache_len = cap.saturating_mul(row_stride);
    if !checked_resize_scratch(cache_keys, cap, MAX_SEP_HBUF_ELEMS, i32::MIN)
        || !checked_resize_scratch(cache_data, cache_len, MAX_SEP_HBUF_ELEMS, Lane4::zero())
        || !checked_resize_scratch(out_row, n_samples, MAX_SEP_HBUF_ELEMS, Lane4::zero())
    {
        return false;
    }
    if !identity_x && !checked_resize_scratch(row_scratch, w, MAX_SEP_HBUF_ELEMS, Lane4::zero()) {
        return false;
    }
    let row_step = if vrs { 2 } else { 1 };
    for py in (y0..y1).step_by(row_step) {
        let sy = if vrs {
            py as f32 + 1.0
        } else {
            py as f32 + 0.5
        };
        let mut v = quad.v0 + sy * quad.dv_dy;
        if flip_v {
            v = 1.0 - v;
        }
        if !v.is_finite() {
            return false;
        }
        let cy = if linear {
            v * h as f32 - 0.5
        } else {
            v * h as f32
        };
        if !cy.is_finite() || cy.abs() > 1e9 {
            return false;
        }
        let fl = cy.floor();
        let base_y = fl as i32;
        let frac = cy - fl;
        if add_weighted_taps(taps, frac, linear, terms).is_none() {
            return false;
        }
        slots.clear();
        for &(d, _) in terms.iter() {
            let row_i = (base_y + d).clamp(0, h as i32 - 1);
            let slot = (row_i as usize) % cap;
            let Some(key) = cache_keys.get_mut(slot) else {
                return false;
            };
            if *key != row_i {
                let r = row_i as usize;
                let Some(base) = slot.checked_mul(row_stride) else {
                    return false;
                };
                let Some(dst) = cache_data.get_mut(base..base + n_samples) else {
                    return false;
                };
                if identity_x {
                    unpack_row(pixels, r, w, dst);
                } else {
                    unpack_row(pixels, r, w, row_scratch);
                    if linear {
                        for (d, &(c0, c1, f)) in dst.iter_mut().zip(cols.iter()) {
                            let (Some(&a), Some(&b)) = (row_scratch.get(c0), row_scratch.get(c1))
                            else {
                                return false;
                            };
                            *d = b.sub(a).mul(Lane4::splat_f32(f)).add(a);
                        }
                    } else {
                        for (d, &(c0, _, _)) in dst.iter_mut().zip(cols.iter()) {
                            let Some(&a) = row_scratch.get(c0) else {
                                return false;
                            };
                            *d = a;
                        }
                    }
                }
                *key = row_i;
            }
            slots.push(slot);
        }
        if terms.is_empty() {
            out_row.fill(Lane4::zero());
        } else {
            let (Some(&slot0), Some(&(_, w0))) = (slots.first(), terms.first()) else {
                return false;
            };
            let Some(s0) = slot0.checked_mul(row_stride) else {
                return false;
            };
            for xs in (0..n_samples).step_by(STRIP) {
                let xe = (xs + STRIP).min(n_samples);
                let len = xe - xs;
                let Some(out_s) = out_row.get_mut(xs..xe) else {
                    return false;
                };
                let Some(p0) = cache_data.get(s0 + xs..s0 + xe) else {
                    return false;
                };
                for (acc, &px) in out_s.iter_mut().zip(p0) {
                    *acc = px.mul(w0);
                }
                let win = |ti: usize, k: usize| {
                    let s = slots.get(ti + k).copied()?.checked_mul(row_stride)? + xs;
                    cache_data.get(s..s + len)
                };
                let mut ti = 1usize;
                while let Some([ta, tb, tc, td]) = terms.get(ti..ti + 4) {
                    let (Some(pa), Some(pb), Some(pc), Some(pd)) =
                        (win(ti, 0), win(ti, 1), win(ti, 2), win(ti, 3))
                    else {
                        return false;
                    };
                    for ((((out, &a), &b), &c), &d) in
                        out_s.iter_mut().zip(pa).zip(pb).zip(pc).zip(pd)
                    {
                        *out = d.mul_add(
                            td.1,
                            c.mul_add(tc.1, b.mul_add(tb.1, a.mul_add(ta.1, *out))),
                        );
                    }
                    ti += 4;
                }
                while let Some(&(_, wk)) = terms.get(ti) {
                    let Some(pk) = win(ti, 0) else {
                        return false;
                    };
                    for (acc, &px) in out_s.iter_mut().zip(pk) {
                        *acc = px.mul_add(wk, *acc);
                    }
                    ti += 1;
                }
            }
        }
        write_row(plane, py, x0, out_row, vrs, out);
        if vrs {
            duplicate_row(plane, py, x0, x1 - x0);
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn run_plan(
    plan: &SeparableDraw,
    state: &DrawState,
    target: &mut RenderTarget,
    pixels: SepPixels<'_>,
    src_w: u32,
    src_h: u32,
    sampler: &SamplerState,
    quad: SeparableQuad,
    flip_v: bool,
) -> bool {
    if src_w == 0 || src_h == 0 {
        return false;
    }
    if state.depth.test_enabled || state.stencil.enabled || state.blend.enabled {
        return false;
    }
    if state.color_mask != [true; 4] {
        return false;
    }
    if state.draw_buffers[0] != Some(0) || state.draw_buffers[1..].iter().any(|b| b.is_some()) {
        return false;
    }
    if sampler.min_filter != sampler.mag_filter
        || sampler.wrap_s != WrapMode::ClampToEdge
        || sampler.wrap_t != WrapMode::ClampToEdge
        || sampler.base_level != 0
    {
        return false;
    }
    let Some(clip) = super::super::clip::clip_rect(state, target) else {
        return false;
    };
    if quad.x0 > clip.x
        || quad.y0 > clip.y
        || quad.x1 < clip.x + clip.w
        || quad.y1 < clip.y + clip.h
    {
        return false;
    }
    let x0 = clip.x as usize;
    let y0 = clip.y as usize;
    let x1 = (clip.x + clip.w) as usize;
    let y1 = (clip.y + clip.h) as usize;
    let vrs = quad.vrs_2x2;
    if vrs && ((x0 & 1) != 0 || (y0 & 1) != 0 || (x1 & 1) != 0 || (y1 & 1) != 0) {
        return false;
    }
    let count = usize::from(plan.tap_count);
    if !(MIN_SEP_TAPS..=MAX_SEP_TAPS).contains(&count) {
        return false;
    }
    let horizontal = plan.taps[..count].iter().any(|t| t.du.abs() > AXIS_UV_EPS);
    let wf = src_w as f32;
    let hf = src_h as f32;
    let mut taps: [(i32, Lane4); MAX_SEP_TAPS] = [(0, Lane4::zero()); MAX_SEP_TAPS];
    for (i, t) in plan.taps[..count].iter().enumerate() {
        let (along, perp) = if horizontal {
            (t.du * wf, t.dv * hf)
        } else {
            (t.dv * hf, t.du * wf)
        };
        if !along.is_finite() || !perp.is_finite() || perp.abs() >= 1e-4 {
            return false;
        }
        let along2 = along * 2.0;
        let off2 = along2.round();
        if !off2.is_finite() || (along2 - off2).abs() > HALF_PIXEL_EPS {
            return false;
        }
        let off2 = off2 as i32;
        if off2.abs() > 512 {
            return false;
        }
        taps[i] = (off2, Lane4::from_f32s(t.w[0], t.w[1], t.w[2], t.w[3]));
    }
    let width = target.width as usize;
    let Some(plane_ref) = target.colors[0].as_mut() else {
        return false;
    };
    let mut plane = match plane_ref {
        ColorPlane::Rgba8(px) if !px.srgb => PlaneMut::U8 {
            bytes: &mut px.bytes,
            stride: width,
        },
        ColorPlane::Rgba16F(rc) => PlaneMut::F16 {
            halves: Rc::make_mut(rc).as_mut_slice(),
            stride: width,
        },
        ColorPlane::Rgba32F(v) => match Rc::get_mut(v) {
            Some(v) => PlaneMut::F32 {
                floats: v.as_mut_slice(),
                stride: width,
            },
            None => return false,
        },
        _ => return false,
    };
    let out = RowOut::new(plan, state.force_opaque_alpha);
    let ok = with_sep_scratch(|scratch| {
        let taps = &taps[..count];
        if horizontal {
            run_horizontal(
                taps,
                out,
                pixels,
                src_w as usize,
                src_h as usize,
                sampler.min_filter,
                quad,
                x0,
                y0,
                x1,
                y1,
                vrs,
                flip_v,
                &mut plane,
                scratch,
            )
        } else {
            run_vertical(
                taps,
                out,
                pixels,
                src_w as usize,
                src_h as usize,
                sampler.min_filter,
                quad,
                x0,
                y0,
                x1,
                y1,
                vrs,
                flip_v,
                &mut plane,
                scratch,
            )
        }
    });
    if ok {
        target.mark_color0_dirty(Rect {
            x: clip.x,
            y: clip.y,
            w: clip.w,
            h: clip.h,
        });
    }
    ok
}

/// Runs a separable blur draw from a bound `Texture`, snapshotting the base level as f32.
#[allow(dead_code)]
pub(crate) fn try_run_separable_draw(
    tape: &MicroTape,
    uniforms: &[f32],
    state: &DrawState,
    target: &mut RenderTarget,
    tex: &Texture,
    sampler: &SamplerState,
    quad: SeparableQuad,
) -> bool {
    let Some(plan) = try_extract_separable_draw(tape, uniforms) else {
        return false;
    };
    let Some((w, h)) = validate_texture(tex, sampler) else {
        return false;
    };
    let Some(count) = (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
    else {
        return false;
    };
    if count > (1usize << 26) {
        return false;
    }
    let mut buf = vec![0.0f32; count];
    if !tex.copy_level_rgba32f(0, 0, &mut buf) {
        return false;
    }
    run_plan(
        &plan,
        state,
        target,
        SepPixels::F32(&buf),
        w,
        h,
        sampler,
        quad,
        false,
    )
}

/// Runs a separable blur draw against one borrowed `MipLevel`, with no texture copy.
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn try_run_separable_level(
    tape: &MicroTape,
    uniforms: &[f32],
    state: &DrawState,
    target: &mut RenderTarget,
    level: &MipLevel,
    sampler: &SamplerState,
    quad: SeparableQuad,
) -> bool {
    let Some(plan) = try_extract_separable_draw(tape, uniforms) else {
        return false;
    };
    if sampler.min_filter != sampler.mag_filter
        || sampler.wrap_s != WrapMode::ClampToEdge
        || sampler.wrap_t != WrapMode::ClampToEdge
        || sampler.base_level != 0
    {
        return false;
    }
    let Some(pixels) = pixels_from_level(level) else {
        return false;
    };
    run_plan(
        &plan,
        state,
        target,
        pixels,
        level.width,
        level.height,
        sampler,
        quad,
        level.y_flipped(),
    )
}

/// Runs an extracted separable blur plan zero-copy against a bound `Tex2D` level 0.
pub(crate) fn try_run_separable_plan_bound(
    plan: &SeparableDraw,
    state: &DrawState,
    target: &mut RenderTarget,
    samplers: &dyn crate::shader::ir::TextureSampler,
    quad: SeparableQuad,
) -> bool {
    let Some((level, sampler)) = samplers.separable_2d_level(plan.sampler) else {
        return false;
    };
    if sampler.min_filter != sampler.mag_filter
        || sampler.wrap_s != WrapMode::ClampToEdge
        || sampler.wrap_t != WrapMode::ClampToEdge
        || sampler.base_level != 0
    {
        return false;
    }
    let Some(pixels) = pixels_from_level(level) else {
        return false;
    };
    run_plan(
        plan,
        state,
        target,
        pixels,
        level.width,
        level.height,
        sampler,
        quad,
        level.y_flipped(),
    )
}

/// Runs a separable blur draw using the unit bound in a `BoundSamplers` table.
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn try_run_separable_bound(
    tape: &MicroTape,
    uniforms: &[f32],
    state: &DrawState,
    target: &mut RenderTarget,
    samplers: &crate::texture::BoundSamplers<'_>,
    quad: SeparableQuad,
) -> bool {
    let Some(plan) = try_extract_separable_draw(tape, uniforms) else {
        return false;
    };
    try_run_separable_plan_bound(&plan, state, target, samplers, quad)
}

/// Derives the fullscreen-quad screen rect and UV affine for a fullscreen draw (one
/// collapsed rect, one oversized fullscreen triangle, or a coplanar two-triangle quad),
/// or `None` when the geometry does not cover the viewport/scissor rectangle.
pub(in crate::raster) fn separable_quad_from_tris(
    tris: &[super::super::PreparedTri],
    vary: &[f32],
    vary_stride: usize,
    state: &DrawState,
    target: &RenderTarget,
    uv_slot: u16,
    vrs_2x2: bool,
) -> Option<SeparableQuad> {
    let clip = super::super::clip::clip_rect(state, target)?;
    let collapsed = tris.len() == 1 && tris[0].is_rect();
    if collapsed {
        let t = &tris[0];
        if t.min[0] > clip.x
            || t.min[1] > clip.y
            || t.max[0] < clip.x + clip.w
            || t.max[1] < clip.y + clip.h
        {
            return None;
        }
    } else if tris.len() == 1 {
        // Single oversized fullscreen triangle (e.g. (-1,-1),(3,-1),(-1,3)): every clip
        // corner pixel center must lie strictly inside all three half-planes.
        let edges = tris[0].edges();
        let corners = [
            [clip.x as f32 + 0.5, clip.y as f32 + 0.5],
            [(clip.x + clip.w) as f32 - 0.5, clip.y as f32 + 0.5],
            [clip.x as f32 + 0.5, (clip.y + clip.h) as f32 - 0.5],
            [
                (clip.x + clip.w) as f32 - 0.5,
                (clip.y + clip.h) as f32 - 0.5,
            ],
        ];
        for c in corners {
            for e in &edges {
                if e.a * c[0] + e.b * c[1] + e.c < -1e-3 {
                    return None;
                }
            }
        }
    } else if tris.len() != 2 {
        return None;
    } else {
        let p0 = tris[0].pos;
        let p1 = tris[1].pos;
        let close = |a: [f32; 2], b: [f32; 2]| {
            let dx = a[0] - b[0];
            let dy = a[1] - b[1];
            dx * dx + dy * dy <= 1e-4
        };
        let mut shared = [false; 3];
        let mut matches = 0usize;
        for a in p0.iter() {
            for (j, b) in p1.iter().enumerate() {
                if close(*a, *b) && !shared[j] {
                    shared[j] = true;
                    matches += 1;
                    break;
                }
            }
        }
        if matches != 2 {
            return None;
        }
        // Deduplicate the six vertices into the four corners of the quad.
        let mut pts = [[0.0f32; 2]; 4];
        let mut filled = 0usize;
        for p in p0.iter().chain(p1.iter()) {
            if !pts[..filled].iter().any(|q| close(*q, *p)) {
                if filled >= 4 {
                    return None;
                }
                pts[filled] = *p;
                filled += 1;
            }
        }
        if filled != 4 {
            return None;
        }
        let mut hull = [pts[0]; 4];
        let mut hull_n = 0usize;
        // Gift-wrap hull over four points.
        let mut start = 0usize;
        for i in 1..4 {
            if pts[i][0] < pts[start][0]
                || (pts[i][0] == pts[start][0] && pts[i][1] < pts[start][1])
            {
                start = i;
            }
        }
        let mut cur = start;
        for _ in 0..4 {
            hull[hull_n] = pts[cur];
            hull_n += 1;
            let mut next = (cur + 1) % 4;
            for i in 0..4 {
                if i == cur {
                    continue;
                }
                let ax = pts[next][0] - pts[cur][0];
                let ay = pts[next][1] - pts[cur][1];
                let bx = pts[i][0] - pts[cur][0];
                let by = pts[i][1] - pts[cur][1];
                let cross = ax * by - ay * bx;
                if cross < -1e-6 {
                    next = i;
                }
            }
            cur = next;
            if cur == start {
                break;
            }
        }
        if hull_n != 4 {
            return None;
        }
        // Reject a self-intersecting or concave ordering: all consecutive turns must agree.
        let mut turn_sign = 0.0f32;
        for i in 0..4 {
            let a = hull[i];
            let b = hull[(i + 1) % 4];
            let c = hull[(i + 2) % 4];
            let cross = (b[0] - a[0]) * (c[1] - b[1]) - (b[1] - a[1]) * (c[0] - b[0]);
            if cross.abs() < 1e-6 {
                return None;
            }
            if turn_sign == 0.0 {
                turn_sign = cross.signum();
            } else if cross.signum() != turn_sign {
                return None;
            }
        }
        // The hull must cover every corner of the clip rectangle.
        let corners = [
            [clip.x as f32 + 0.5, clip.y as f32 + 0.5],
            [(clip.x + clip.w) as f32 - 0.5, clip.y as f32 + 0.5],
            [clip.x as f32 + 0.5, (clip.y + clip.h) as f32 - 0.5],
            [
                (clip.x + clip.w) as f32 - 0.5,
                (clip.y + clip.h) as f32 - 0.5,
            ],
        ];
        for c in corners {
            for i in 0..4 {
                let a = hull[i];
                let b = hull[(i + 1) % 4];
                let cross = (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0]);
                if cross * turn_sign < -1e-3 {
                    return None;
                }
            }
        }
    }
    // Derive the affine varying planes for the two UV slots from triangle 0.
    let stride = vary_stride;
    let s = usize::from(uv_slot);
    if s + 1 >= stride {
        return None;
    }
    let plane_for = |tri: &super::super::PreparedTri, slot: usize| -> Option<(f32, f32, f32)> {
        let src = vary.get(tri.vary_base..tri.vary_base + 3 * stride)?;
        let [a, d1, d2] = <[f32; 3]>::try_from(&src[slot * 3..slot * 3 + 3]).ok()?;
        let inv_inv_w = tri.inv_inv_w.abs();
        if !(inv_inv_w > 0.0 && inv_inv_w.is_finite()) {
            return None;
        }
        let scale = tri.inv_area * inv_inv_w;
        let edges = tri.edges();
        let s1 = d1 * scale;
        let s2 = d2 * scale;
        let tx = s1 * edges[2].a;
        let ty = s2 * edges[0].a;
        let mut dx = tx + ty;
        if dx.abs() <= 1e-7 * (tx.abs() + ty.abs()) {
            dx = 0.0;
        }
        let ux = s1 * edges[2].b;
        let uy = s2 * edges[0].b;
        let mut dy = ux + uy;
        if dy.abs() <= 1e-7 * (ux.abs() + uy.abs()) {
            dy = 0.0;
        }
        let base = a + s1 * edges[2].c + s2 * edges[0].c;
        Some((base, dx, dy))
    };
    let (u0, du_dx, du_dy) = plane_for(&tris[0], s)?;
    let (v0, dv_dx, dv_dy) = plane_for(&tris[0], s + 1)?;
    if du_dy != 0.0 || dv_dx != 0.0 {
        return None;
    }
    if tris.len() == 2 {
        let (u1, du1_dx, du1_dy) = plane_for(&tris[1], s)?;
        let (v1, dv1_dx, dv1_dy) = plane_for(&tris[1], s + 1)?;
        let tol = 1e-4;
        if du1_dy != 0.0
            || dv1_dx != 0.0
            || (u1 - u0).abs() > tol
            || (du1_dx - du_dx).abs() > tol
            || (v1 - v0).abs() > tol
            || (dv1_dy - dv_dy).abs() > tol
        {
            return None;
        }
    }
    Some(SeparableQuad {
        x0: clip.x,
        y0: clip.y,
        x1: clip.x + clip.w,
        y1: clip.y + clip.h,
        u0,
        du_dx,
        v0,
        dv_dy,
        vrs_2x2,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shader::compile_and_link;
    use crate::shader::ir::GlApi;
    use crate::shader::CompiledProgram;

    const BLUR_VS: &str = r#"precision highp float;
attribute vec2 aPos;
varying vec2 vUv;
void main() {
  vUv = aPos * 0.5 + 0.5;
  gl_Position = vec4(aPos, 0.0, 1.0);
}"#;

    const BLUR_FS: &str = r#"precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uOff1;
uniform vec2 uOff2;
uniform vec2 uOff3;
uniform vec2 uOff4;
void main() {
  vec4 s = texture2D(uTex, vUv) * 0.2042;
  s += texture2D(uTex, vUv + uOff1) * 0.1802;
  s += texture2D(uTex, vUv - uOff1) * 0.1802;
  s += texture2D(uTex, vUv + uOff2) * 0.1238;
  s += texture2D(uTex, vUv - uOff2) * 0.1238;
  s += texture2D(uTex, vUv + uOff3) * 0.0663;
  s += texture2D(uTex, vUv - uOff3) * 0.0663;
  s += texture2D(uTex, vUv + uOff4) * 0.0276;
  s += texture2D(uTex, vUv - uOff4) * 0.0276;
  gl_FragColor = vec4(s.rgb, 1.0);
}"#;

    const BLUR_RGBA_FS: &str = r#"precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uOff1;
uniform vec2 uOff2;
uniform vec2 uOff3;
uniform vec2 uOff4;
void main() {
  vec4 s = texture2D(uTex, vUv) * 0.2042;
  s += texture2D(uTex, vUv + uOff1) * 0.1802;
  s += texture2D(uTex, vUv - uOff1) * 0.1802;
  s += texture2D(uTex, vUv + uOff2) * 0.1238;
  s += texture2D(uTex, vUv - uOff2) * 0.1238;
  s += texture2D(uTex, vUv + uOff3) * 0.0663;
  s += texture2D(uTex, vUv - uOff3) * 0.0663;
  s += texture2D(uTex, vUv + uOff4) * 0.0276;
  s += texture2D(uTex, vUv - uOff4) * 0.0276;
  gl_FragColor = s;
}"#;

    const BLOOM_VS: &str = r#"#version 300 es
precision highp float;
layout(location = 0) in vec2 aPos;
out vec2 vUv;
void main() { vUv = aPos * 0.5 + 0.5; gl_Position = vec4(aPos, 0.0, 1.0); }"#;

    const BLOOM_FS: &str = r#"#version 300 es
precision highp float;
in vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uDir;
out vec4 fragColor;
void main() {
  vec3 sum = texture(uTex, vUv).rgb * 0.1346;
  sum += (texture(uTex, vUv + uDir * 1.0).rgb + texture(uTex, vUv - uDir * 1.0).rgb) * 0.1273;
  sum += (texture(uTex, vUv + uDir * 2.0).rgb + texture(uTex, vUv - uDir * 2.0).rgb) * 0.1078;
  sum += (texture(uTex, vUv + uDir * 3.0).rgb + texture(uTex, vUv - uDir * 3.0).rgb) * 0.0816;
  sum += (texture(uTex, vUv + uDir * 4.0).rgb + texture(uTex, vUv - uDir * 4.0).rgb) * 0.0553;
  sum += (texture(uTex, vUv + uDir * 5.0).rgb + texture(uTex, vUv - uDir * 5.0).rgb) * 0.0336;
  sum += (texture(uTex, vUv + uDir * 6.0).rgb + texture(uTex, vUv - uDir * 6.0).rgb) * 0.0182;
  sum += (texture(uTex, vUv + uDir * 7.0).rgb + texture(uTex, vUv - uDir * 7.0).rgb) * 0.0088;
  fragColor = vec4(sum, 1.0);
}"#;

    fn program(vs: &str, fs: &str, api: GlApi) -> CompiledProgram {
        compile_and_link(vs, fs, api, &[]).expect("program links")
    }

    fn tape_of(prog: &CompiledProgram) -> MicroTape {
        let kernel = recognize(prog, true).expect("recognized");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected micro tape");
        };
        tape
    }

    fn blur9_uniforms(step: f32, vertical: bool) -> [f32; 8] {
        let mut u = [0.0f32; 8];
        for k in 0..4 {
            if vertical {
                u[k * 2 + 1] = (k as f32 + 1.0) * step;
            } else {
                u[k * 2] = (k as f32 + 1.0) * step;
            }
        }
        u
    }

    #[test]
    fn blur9_extracts_exact_taps_horizontal_and_vertical() {
        let prog = program(BLUR_VS, BLUR_FS, GlApi::WebGl1);
        let tape = tape_of(&prog);
        let step = 1.0f32 / 128.0;
        let weights = [
            0.2042f32, 0.1802, 0.1802, 0.1238, 0.1238, 0.0663, 0.0663, 0.0276, 0.0276,
        ];
        for vertical in [false, true] {
            let uniforms = blur9_uniforms(step, vertical);
            let plan = try_extract_separable_draw(&tape, &uniforms).expect("blur9 extracts");
            assert_eq!(plan.sampler, 0);
            assert_eq!(plan.uv_slot, 0);
            assert_eq!(usize::from(plan.tap_count), 9);
            assert_eq!(plan.out_const, [None, None, None, Some(1.0)]);
            assert_eq!(plan.clamp, [None; 4]);
            assert_eq!(plan.taps[0].du, 0.0);
            assert_eq!(plan.taps[0].dv, 0.0);
            for (k, &w) in weights.iter().enumerate() {
                let tap = plan.taps[k];
                assert!((tap.w[0] - w).abs() < 1e-6, "tap {k} r weight");
                assert!((tap.w[1] - w).abs() < 1e-6, "tap {k} g weight");
                assert!((tap.w[2] - w).abs() < 1e-6, "tap {k} b weight");
                assert_eq!(tap.w[3], 0.0, "tap {k} alpha weight");
                let idx = k.div_ceil(2);
                let sign = if k % 2 == 1 { 1.0 } else { -1.0 };
                let expect = if k == 0 {
                    0.0
                } else {
                    sign * idx as f32 * step
                };
                if vertical {
                    assert_eq!(tap.du, 0.0);
                    assert!((tap.dv - expect).abs() < 1e-6, "tap {k} dv");
                } else {
                    assert_eq!(tap.dv, 0.0);
                    assert!((tap.du - expect).abs() < 1e-6, "tap {k} du");
                }
            }
        }
    }

    #[test]
    fn bloom_blur_extracts_exact_taps_horizontal_and_vertical() {
        let prog = program(BLOOM_VS, BLOOM_FS, GlApi::WebGl2);
        let tape = tape_of(&prog);
        let weights = [
            0.1346f32, 0.1273, 0.1273, 0.1078, 0.1078, 0.0816, 0.0816, 0.0553, 0.0553, 0.0336,
            0.0336, 0.0182, 0.0182, 0.0088, 0.0088,
        ];
        for vertical in [false, true] {
            let dir = if vertical {
                [0.0f32, 1.0 / 300.0]
            } else {
                [1.0 / 400.0, 0.0]
            };
            let plan = try_extract_separable_draw(&tape, &dir).expect("bloom blur extracts");
            assert_eq!(plan.sampler, 0);
            assert_eq!(plan.uv_slot, 0);
            assert_eq!(usize::from(plan.tap_count), 15);
            assert_eq!(plan.out_const, [None, None, None, Some(1.0)]);
            for (k, &w) in weights.iter().enumerate() {
                let tap = plan.taps[k];
                for ch in 0..3 {
                    assert!((tap.w[ch] - w).abs() < 1e-6, "tap {k} ch {ch}");
                }
                let idx = k.div_ceil(2);
                let sign = if k % 2 == 1 { 1.0 } else { -1.0 };
                let expect = if k == 0 {
                    0.0
                } else {
                    sign * idx as f32 * dir[0].max(dir[1])
                };
                if vertical {
                    assert!(tap.du.abs() < 1e-9);
                    assert!((tap.dv - expect).abs() < 1e-6, "tap {k} dv");
                } else {
                    assert!(tap.dv.abs() < 1e-9);
                    assert!((tap.du - expect).abs() < 1e-6, "tap {k} du");
                }
            }
        }
    }

    #[test]
    fn diagonal_blur_is_rejected() {
        const FS: &str = r#"precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uOff;
void main() {
  vec4 s = texture2D(uTex, vUv) * 0.4;
  s += texture2D(uTex, vUv + uOff) * 0.3;
  s += texture2D(uTex, vUv - uOff) * 0.3;
  gl_FragColor = vec4(s.rgb, 1.0);
}"#;
        let prog = program(BLUR_VS, FS, GlApi::WebGl1);
        let tape = tape_of(&prog);
        let uniforms = [0.01f32, 0.01];
        assert_eq!(try_extract_separable_draw(&tape, &uniforms), None);
    }

    #[test]
    fn bilateral_blur_is_rejected() {
        const FS: &str = r#"precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uOff;
void main() {
  vec4 c0 = texture2D(uTex, vUv);
  float w = clamp(c0.r * 0.5 + 0.5, 0.0, 1.0);
  vec4 s = c0 * (1.0 - w);
  s += texture2D(uTex, vUv + uOff) * w;
  s += texture2D(uTex, vUv - uOff) * w;
  gl_FragColor = vec4(s.rgb, 1.0);
}"#;
        let prog = program(BLUR_VS, FS, GlApi::WebGl1);
        let kernel = recognize(&prog, true).expect("bilateral compiles to a tape");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected micro tape");
        };
        let uniforms = [0.01f32, 0.0];
        assert_eq!(try_extract_separable_draw(&tape, &uniforms), None);
    }

    #[test]
    fn discard_blur_is_rejected() {
        const FS: &str = r#"precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uOff;
void main() {
  vec4 s = texture2D(uTex, vUv) * 0.5;
  s += texture2D(uTex, vUv + uOff) * 0.25;
  s += texture2D(uTex, vUv - uOff) * 0.25;
  if (s.a < 0.1) discard;
  gl_FragColor = vec4(s.rgb, 1.0);
}"#;
        let prog = program(BLUR_VS, FS, GlApi::WebGl1);
        let kernel = recognize_opts(&prog, true, true).expect("discard tape");
        let NativeFragKernel::Micro(tape) = kernel else {
            panic!("expected micro tape");
        };
        assert!(tape.has_discard());
        let uniforms = [0.01f32, 0.0];
        assert_eq!(try_extract_separable_draw(&tape, &uniforms), None);
    }

    #[test]
    fn two_sampler_blur_is_rejected() {
        const FS: &str = r#"precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform sampler2D uTex2;
uniform vec2 uOff;
void main() {
  vec4 s = texture2D(uTex, vUv) * 0.4;
  s += texture2D(uTex2, vUv + uOff) * 0.3;
  s += texture2D(uTex, vUv - uOff) * 0.3;
  gl_FragColor = vec4(s.rgb, 1.0);
}"#;
        let prog = program(BLUR_VS, FS, GlApi::WebGl1);
        let tape = tape_of(&prog);
        let uniforms = [0.01f32, 0.0];
        assert_eq!(try_extract_separable_draw(&tape, &uniforms), None);
    }

    #[test]
    fn non_additive_tap_product_is_rejected() {
        const FS: &str = r#"precision mediump float;
varying vec2 vUv;
uniform sampler2D uTex;
uniform vec2 uOff;
void main() {
  vec4 a = texture2D(uTex, vUv + uOff);
  vec4 b = texture2D(uTex, vUv - uOff);
  gl_FragColor = vec4(a.rgb * b.rgb + a.rgb * 0.5, 1.0);
}"#;
        let prog = program(BLUR_VS, FS, GlApi::WebGl1);
        let tape = tape_of(&prog);
        let uniforms = [0.01f32, 0.0];
        assert_eq!(try_extract_separable_draw(&tape, &uniforms), None);
    }

    use crate::draw_state::DrawState;
    use crate::target::{ColorFormat, ColorPlane, Rect, RenderTarget};
    use crate::texture::{f32_to_f16, BoundSamplers, TexDataType, Texture, TextureTarget, UnpackParams};

    fn linear_sampler() -> SamplerState {
        SamplerState {
            min_filter: FilterMode::Linear,
            mag_filter: FilterMode::Linear,
            wrap_s: WrapMode::ClampToEdge,
            wrap_t: WrapMode::ClampToEdge,
            base_level: 0,
            mip_filter: MipFilterMode::None,
            ..SamplerState::default()
        }
    }

    fn state_for(w: u32, h: u32) -> DrawState {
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

    fn fullscreen_quad(w: u32, h: u32, vrs_2x2: bool) -> SeparableQuad {
        SeparableQuad {
            x0: 0,
            y0: 0,
            x1: w as i32,
            y1: h as i32,
            u0: 0.0,
            du_dx: 1.0 / w as f32,
            v0: 1.0,
            dv_dy: -1.0 / h as f32,
            vrs_2x2,
        }
    }

    fn rgba8_pattern(w: u32, h: u32) -> Vec<u8> {
        let mut bytes = vec![0u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                bytes[o] = ((x * 7 + y * 13) & 0xFF) as u8;
                bytes[o + 1] = ((x * 29 + y * 3 + 40) & 0xFF) as u8;
                bytes[o + 2] = ((x ^ (y * 5)) + 17) as u8;
                bytes[o + 3] = ((x * 3 + y * 11 + 9) & 0xFF) as u8;
            }
        }
        bytes
    }

    fn rgba16f_pattern(w: u32, h: u32) -> Vec<f32> {
        let mut out = vec![0.0f32; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let o = ((y * w + x) * 4) as usize;
                let fx = x as f32 / w as f32;
                let fy = y as f32 / h as f32;
                out[o] = 0.5 + fx * 1.7 + ((x * 5 + y * 3) % 7) as f32 * 0.11;
                out[o + 1] = 0.25 + fy * 2.1 + ((x + y * 2) % 5) as f32 * 0.07;
                out[o + 2] = 0.75 + (fx * fy) * 1.3;
                out[o + 3] = 1.0;
            }
        }
        out
    }

    fn upload_rgba8(w: u32, h: u32, bytes: &[u8]) -> Texture {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_2d(
            0,
            0,
            w,
            h,
            TexFormat::Rgba8,
            TexDataType::UnsignedByte,
            Some(bytes),
            UnpackParams::default(),
        )
        .expect("upload rgba8");
        tex
    }

    fn upload_f16(w: u32, h: u32, rgba: &[f32]) -> Texture {
        let mut tex = Texture::new(TextureTarget::Tex2D);
        tex.upload_rgba16f(0, 0, w, h, rgba).expect("upload f16");
        tex
    }

    /// Evaluates the tape at every pixel centre of a `w` x `h` target with the given quad UV
    /// affine and returns packed RGBA8 or RGBA32F output.
    fn reference_rgba8(
        tape: &MicroTape,
        uniforms: &[f32],
        bound: &BoundSamplers<'_>,
        w: u32,
        h: u32,
        quad: SeparableQuad,
    ) -> Vec<u8> {
        let kernel = NativeFragKernel::Micro(*tape);
        let mut out = vec![0u8; (w * h * 4) as usize];
        let mut regs = [Lane16::zero(); 32];
        let mut outs = [[Lane16::zero(); 4]; 1];
        if quad.vrs_2x2 {
            let mut by = 0i32;
            while by < h as i32 {
                let mut bx = 0i32;
                while bx < w as i32 {
                    let mut quads = [Lane4::zero(); 4];
                    let mut vquads = [Lane4::zero(); 4];
                    for q in 0..4 {
                        let origin_x = bx + 2 * q as i32;
                        let u = quad.u0 + (origin_x as f32 + 1.0) * quad.du_dx;
                        let v = quad.v0 + (by as f32 + 1.0) * quad.dv_dy;
                        quads[q] = Lane4::splat_f32(u);
                        vquads[q] = Lane4::splat_f32(v);
                    }
                    let inputs = [Lane16(quads), Lane16(vquads)];
                    assert!(kernel.eval_color(
                        &inputs,
                        uniforms,
                        bound,
                        Lane16::all_ones(),
                        &mut outs,
                        &mut regs,
                    ));
                    for q in 0..4 {
                        let origin_x = bx + 2 * q as i32;
                        if origin_x >= w as i32 {
                            continue;
                        }
                        let r = outs[0][0].0[q].to_f32s();
                        let g = outs[0][1].0[q].to_f32s();
                        let b = outs[0][2].0[q].to_f32s();
                        let a = outs[0][3].0[q].to_f32s();
                        let packed = Lane4::from_f32s(r[0], g[0], b[0], a[0]).to_u8x4();
                        for dy in 0..2 {
                            for dx in 0..2 {
                                let at =
                                    (((by + dy) as u32 * w + (origin_x + dx) as u32) * 4) as usize;
                                out[at..at + 4].copy_from_slice(&packed);
                            }
                        }
                    }
                    bx += 8;
                }
                by += 2;
            }
            return out;
        }
        let mut qy = 0i32;
        while qy < h as i32 {
            let mut qx = 0i32;
            while qx < w as i32 {
                let mut quads = [Lane4::zero(); 4];
                let mut vquads = [Lane4::zero(); 4];
                for q in 0..4 {
                    let bx = qx + (q as i32 & 1) * 2;
                    let by = qy + (q as i32 >> 1) * 2;
                    let xs = [
                        bx as f32 + 0.5,
                        bx as f32 + 1.5,
                        bx as f32 + 0.5,
                        bx as f32 + 1.5,
                    ];
                    let ys = [
                        by as f32 + 0.5,
                        by as f32 + 0.5,
                        by as f32 + 1.5,
                        by as f32 + 1.5,
                    ];
                    let us = xs.map(|x| quad.u0 + x * quad.du_dx);
                    let vs = ys.map(|y| quad.v0 + y * quad.dv_dy);
                    quads[q] = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
                    vquads[q] = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
                }
                let inputs = [Lane16(quads), Lane16(vquads)];
                assert!(kernel.eval_color(
                    &inputs,
                    uniforms,
                    bound,
                    Lane16::all_ones(),
                    &mut outs,
                    &mut regs,
                ));
                for q in 0..4 {
                    let bx = qx + (q as i32 & 1) * 2;
                    let by = qy + (q as i32 >> 1) * 2;
                    if bx >= w as i32 || by >= h as i32 {
                        continue;
                    }
                    let r = outs[0][0].0[q].to_f32s();
                    let g = outs[0][1].0[q].to_f32s();
                    let b = outs[0][2].0[q].to_f32s();
                    let a = outs[0][3].0[q].to_f32s();
                    for l in 0..4 {
                        let px = bx + (l as i32 & 1);
                        let py = by + (l as i32 >> 1);
                        let packed = Lane4::from_f32s(r[l], g[l], b[l], a[l]).to_u8x4();
                        let at = ((py as u32 * w + px as u32) * 4) as usize;
                        out[at..at + 4].copy_from_slice(&packed);
                    }
                }
                qx += 4;
            }
            qy += 4;
        }
        out
    }

    #[allow(clippy::needless_range_loop)]
    fn reference_f32(
        tape: &MicroTape,
        uniforms: &[f32],
        bound: &BoundSamplers<'_>,
        w: u32,
        h: u32,
        quad: SeparableQuad,
    ) -> Vec<f32> {
        let kernel = NativeFragKernel::Micro(*tape);
        let mut out = vec![0.0f32; (w * h * 4) as usize];
        let mut regs = [Lane16::zero(); 32];
        let mut outs = [[Lane16::zero(); 4]; 1];
        if quad.vrs_2x2 {
            let mut by = 0i32;
            while by < h as i32 {
                let mut bx = 0i32;
                while bx < w as i32 {
                    let mut quads = [Lane4::zero(); 4];
                    let mut vquads = [Lane4::zero(); 4];
                    for q in 0..4 {
                        let origin_x = bx + 2 * q as i32;
                        let u = quad.u0 + (origin_x as f32 + 1.0) * quad.du_dx;
                        let v = quad.v0 + (by as f32 + 1.0) * quad.dv_dy;
                        quads[q] = Lane4::splat_f32(u);
                        vquads[q] = Lane4::splat_f32(v);
                    }
                    let inputs = [Lane16(quads), Lane16(vquads)];
                    assert!(kernel.eval_color(
                        &inputs,
                        uniforms,
                        bound,
                        Lane16::all_ones(),
                        &mut outs,
                        &mut regs,
                    ));
                    for q in 0..4 {
                        let origin_x = bx + 2 * q as i32;
                        if origin_x >= w as i32 {
                            continue;
                        }
                        let chans = [
                            outs[0][0].0[q].to_f32s(),
                            outs[0][1].0[q].to_f32s(),
                            outs[0][2].0[q].to_f32s(),
                            outs[0][3].0[q].to_f32s(),
                        ];
                        for dy in 0..2 {
                            for dx in 0..2 {
                                let at =
                                    (((by + dy) as u32 * w + (origin_x + dx) as u32) * 4) as usize;
                                for ch in 0..4 {
                                    out[at + ch] = chans[ch][0];
                                }
                            }
                        }
                    }
                    bx += 8;
                }
                by += 2;
            }
            return out;
        }
        let mut qy = 0i32;
        while qy < h as i32 {
            let mut qx = 0i32;
            while qx < w as i32 {
                let mut quads = [Lane4::zero(); 4];
                let mut vquads = [Lane4::zero(); 4];
                for q in 0..4 {
                    let bx = qx + (q as i32 & 1) * 2;
                    let by = qy + (q as i32 >> 1) * 2;
                    let xs = [
                        bx as f32 + 0.5,
                        bx as f32 + 1.5,
                        bx as f32 + 0.5,
                        bx as f32 + 1.5,
                    ];
                    let ys = [
                        by as f32 + 0.5,
                        by as f32 + 0.5,
                        by as f32 + 1.5,
                        by as f32 + 1.5,
                    ];
                    let us = xs.map(|x| quad.u0 + x * quad.du_dx);
                    let vs = ys.map(|y| quad.v0 + y * quad.dv_dy);
                    quads[q] = Lane4::from_f32s(us[0], us[1], us[2], us[3]);
                    vquads[q] = Lane4::from_f32s(vs[0], vs[1], vs[2], vs[3]);
                }
                let inputs = [Lane16(quads), Lane16(vquads)];
                assert!(kernel.eval_color(
                    &inputs,
                    uniforms,
                    bound,
                    Lane16::all_ones(),
                    &mut outs,
                    &mut regs,
                ));
                for q in 0..4 {
                    let bx = qx + (q as i32 & 1) * 2;
                    let by = qy + (q as i32 >> 1) * 2;
                    if bx >= w as i32 || by >= h as i32 {
                        continue;
                    }
                    let chans = [
                        outs[0][0].0[q].to_f32s(),
                        outs[0][1].0[q].to_f32s(),
                        outs[0][2].0[q].to_f32s(),
                        outs[0][3].0[q].to_f32s(),
                    ];
                    for l in 0..4 {
                        let px = bx + (l as i32 & 1);
                        let py = by + (l as i32 >> 1);
                        let at = ((py as u32 * w + px as u32) * 4) as usize;
                        for ch in 0..4 {
                            out[at + ch] = chans[ch][l];
                        }
                    }
                }
                qx += 2;
            }
            qy += 2;
        }
        out
    }

    fn run_level(
        tape: &MicroTape,
        uniforms: &[f32],
        state: &DrawState,
        target: &mut RenderTarget,
        level: &MipLevel,
        sampler: &SamplerState,
        quad: SeparableQuad,
    ) -> bool {
        try_run_separable_level(tape, uniforms, state, target, level, sampler, quad)
    }

    fn max_u8_diff(a: &[u8], b: &[u8]) -> i32 {
        assert_eq!(a.len(), b.len());
        a.iter()
            .zip(b.iter())
            .map(|(x, y)| (*x as i32 - *y as i32).abs())
            .max()
            .unwrap_or(0)
    }

    fn max_f32_diff(a: &[f32], b: &[f32]) -> f32 {
        assert_eq!(a.len(), b.len());
        a.iter()
            .zip(b.iter())
            .map(|(x, y)| (x - y).abs())
            .fold(0.0f32, f32::max)
    }

    #[test]
    fn blur9_horizontal_matches_micro_tape_and_texture_path() {
        let prog = program(BLUR_VS, BLUR_FS, GlApi::WebGl1);
        let tape = tape_of(&prog);
        let (w, h) = (64u32, 64u32);
        let bytes = rgba8_pattern(w, h);
        let tex = upload_rgba8(w, h, &bytes);
        let level = MipLevel::new(w, h, 1, TexFormat::Rgba8, TexelData::U8(Rc::new(bytes)));
        let sampler = linear_sampler();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, sampler));
        let uniforms = blur9_uniforms(1.0 / w as f32, false);
        let state = state_for(w, h);
        let quad = fullscreen_quad(w, h, false);
        let mut target =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba8], false, false).expect("target");
        assert!(run_level(
            &tape,
            &uniforms,
            &state,
            &mut target,
            &level,
            &sampler,
            quad
        ));
        let got = target.primary_rgba8().expect("rgba8").to_vec();
        let want = reference_rgba8(&tape, &uniforms, &bound, w, h, quad);
        assert!(
            max_u8_diff(&got, &want) <= 1,
            "blur9 horizontal diff {}",
            max_u8_diff(&got, &want)
        );
        let mut target2 =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba8], false, false).expect("target");
        assert!(try_run_separable_draw(
            &tape,
            &uniforms,
            &state,
            &mut target2,
            &tex,
            &sampler,
            quad
        ));
        assert_eq!(target2.primary_rgba8().expect("rgba8"), &got[..]);
    }

    #[test]
    fn blur9_vertical_matches_micro_tape() {
        let prog = program(BLUR_VS, BLUR_FS, GlApi::WebGl1);
        let tape = tape_of(&prog);
        let (w, h) = (64u32, 64u32);
        let bytes = rgba8_pattern(w, h);
        let tex = upload_rgba8(w, h, &bytes);
        let level = MipLevel::new(w, h, 1, TexFormat::Rgba8, TexelData::U8(Rc::new(bytes)));
        let sampler = linear_sampler();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, sampler));
        let uniforms = blur9_uniforms(1.0 / h as f32, true);
        let state = state_for(w, h);
        let quad = fullscreen_quad(w, h, false);
        let mut target =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba8], false, false).expect("target");
        assert!(run_level(
            &tape,
            &uniforms,
            &state,
            &mut target,
            &level,
            &sampler,
            quad
        ));
        let got = target.primary_rgba8().expect("rgba8").to_vec();
        let want = reference_rgba8(&tape, &uniforms, &bound, w, h, quad);
        assert!(
            max_u8_diff(&got, &want) <= 1,
            "blur9 vertical diff {}",
            max_u8_diff(&got, &want)
        );
    }

    #[test]
    fn blur9_vertical_upscale_and_horizontal_downscale_match_micro_tape() {
        let prog = program(BLUR_VS, BLUR_FS, GlApi::WebGl1);
        let tape = tape_of(&prog);
        let (sw, sh) = (64u32, 64u32);
        let bytes = rgba8_pattern(sw, sh);
        let tex = upload_rgba8(sw, sh, &bytes);
        let level = MipLevel::new(sw, sh, 1, TexFormat::Rgba8, TexelData::U8(Rc::new(bytes)));
        let sampler = linear_sampler();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, sampler));
        // Vertical upscale: 64x64 -> 128x96, taps one source texel apart.
        let (dw, dh) = (128u32, 96u32);
        let uniforms = blur9_uniforms(1.0 / sh as f32, true);
        let state = state_for(dw, dh);
        let quad = fullscreen_quad(dw, dh, false);
        let mut target =
            RenderTarget::with_colors(dw, dh, &[ColorFormat::Rgba8], false, false).expect("target");
        assert!(run_level(
            &tape,
            &uniforms,
            &state,
            &mut target,
            &level,
            &sampler,
            quad
        ));
        let got = target.primary_rgba8().expect("rgba8").to_vec();
        let want = reference_rgba8(&tape, &uniforms, &bound, dw, dh, quad);
        assert!(
            max_u8_diff(&got, &want) <= 1,
            "blur9 upscale diff {}",
            max_u8_diff(&got, &want)
        );
        // Horizontal downscale: 64x64 -> 32x24, tap offsets two source texels apart.
        let (dw, dh) = (32u32, 24u32);
        let uniforms = blur9_uniforms(1.0 / 32.0, false);
        let state = state_for(dw, dh);
        let quad = fullscreen_quad(dw, dh, false);
        let mut target =
            RenderTarget::with_colors(dw, dh, &[ColorFormat::Rgba8], false, false).expect("target");
        assert!(run_level(
            &tape,
            &uniforms,
            &state,
            &mut target,
            &level,
            &sampler,
            quad
        ));
        let got = target.primary_rgba8().expect("rgba8").to_vec();
        let want = reference_rgba8(&tape, &uniforms, &bound, dw, dh, quad);
        assert!(
            max_u8_diff(&got, &want) <= 1,
            "blur9 downscale diff {}",
            max_u8_diff(&got, &want)
        );
    }

    #[test]
    fn bloom_blur_matches_micro_tape_in_f32_and_f16() {
        let prog = program(BLOOM_VS, BLOOM_FS, GlApi::WebGl2);
        let tape = tape_of(&prog);
        let (w, h) = (64u32, 48u32);
        let rgba = rgba16f_pattern(w, h);
        let tex = upload_f16(w, h, &rgba);
        let half: Vec<u16> = rgba.iter().map(|v| f32_to_f16(*v)).collect();
        let level = MipLevel::new(w, h, 1, TexFormat::Rgba16F, TexelData::F16(Rc::new(half)));
        let sampler = linear_sampler();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, sampler));
        for vertical in [false, true] {
            let dir = if vertical {
                [0.0f32, 1.0 / h as f32]
            } else {
                [1.0 / w as f32, 0.0]
            };
            let state = state_for(w, h);
            let quad = fullscreen_quad(w, h, false);
            let mut target = RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], false, false)
                .expect("target");
            assert!(run_level(
                &tape,
                &dir,
                &state,
                &mut target,
                &level,
                &sampler,
                quad
            ));
            let got = match &target.colors[0] {
                Some(ColorPlane::Rgba32F(v)) => v.clone(),
                _ => panic!("f32 target"),
            };
            let want = reference_f32(&tape, &dir, &bound, w, h, quad);
            let diff = max_f32_diff(&got, &want);
            assert!(diff <= 1e-4, "bloom vertical={vertical} diff {diff}");
        }
        // 2x horizontal downscale: 64x48 -> 32x24 with taps two source texels apart.
        let (dw, dh) = (32u32, 24u32);
        let dir = [1.0f32 / dw as f32, 0.0];
        let state = state_for(dw, dh);
        let quad = fullscreen_quad(dw, dh, false);
        let mut target = RenderTarget::with_colors(dw, dh, &[ColorFormat::Rgba32F], false, false)
            .expect("target");
        assert!(run_level(
            &tape,
            &dir,
            &state,
            &mut target,
            &level,
            &sampler,
            quad
        ));
        let got = match &target.colors[0] {
            Some(ColorPlane::Rgba32F(v)) => v.clone(),
            _ => panic!("f32 target"),
        };
        let want = reference_f32(&tape, &dir, &bound, dw, dh, quad);
        let diff = max_f32_diff(&got, &want);
        assert!(diff <= 1e-4, "bloom downscale diff {diff}");
    }

    #[test]
    fn bloom_f32_vrs_2x2_matches_block_centres_and_rejects_odd_rects() {
        let prog = program(BLOOM_VS, BLOOM_FS, GlApi::WebGl2);
        let tape = tape_of(&prog);
        let (w, h) = (32u32, 24u32);
        let rgba = rgba16f_pattern(w, h);
        let tex = upload_f16(w, h, &rgba);
        let half: Vec<u16> = rgba.iter().map(|v| f32_to_f16(*v)).collect();
        let level = MipLevel::new(w, h, 1, TexFormat::Rgba16F, TexelData::F16(Rc::new(half)));
        let sampler = linear_sampler();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, sampler));
        for vertical in [false, true] {
            let dir = if vertical {
                [0.0f32, 1.0 / h as f32]
            } else {
                [1.0 / w as f32, 0.0]
            };
            let state = state_for(w, h);
            let quad = fullscreen_quad(w, h, true);
            let mut target = RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], false, false)
                .expect("target");
            assert!(run_level(
                &tape,
                &dir,
                &state,
                &mut target,
                &level,
                &sampler,
                quad
            ));
            let got = match &target.colors[0] {
                Some(ColorPlane::Rgba32F(v)) => v.clone(),
                _ => panic!("f32 target"),
            };
            let want = reference_f32(&tape, &dir, &bound, w, h, quad);
            let diff = max_f32_diff(&got, &want);
            assert!(diff <= 1e-4, "bloom vrs vertical={vertical} diff {diff}");
        }
        let state = state_for(w, h);
        let mut odd = fullscreen_quad(w, h, true);
        odd.y1 = 23;
        let mut target =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba32F], false, false).expect("target");
        assert!(!run_level(
            &tape,
            &[1.0 / w as f32, 0.0],
            &state,
            &mut target,
            &level,
            &sampler,
            odd
        ));
    }

    #[test]
    fn blur_rgba_scissor_and_force_opaque_alpha_match_micro_tape() {
        let prog = program(BLUR_VS, BLUR_RGBA_FS, GlApi::WebGl1);
        let tape = tape_of(&prog);
        let (w, h) = (64u32, 64u32);
        let bytes = rgba8_pattern(w, h);
        let tex = upload_rgba8(w, h, &bytes);
        let level = MipLevel::new(w, h, 1, TexFormat::Rgba8, TexelData::U8(Rc::new(bytes)));
        let sampler = linear_sampler();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, sampler));
        let uniforms = blur9_uniforms(1.0 / w as f32, false);
        let quad = fullscreen_quad(w, h, false);
        let mut state = state_for(w, h);
        state.scissor = Some(Rect {
            x: 5,
            y: 7,
            w: 21,
            h: 13,
        });
        let want_full = reference_rgba8(&tape, &uniforms, &bound, w, h, quad);
        let (cx0, cy0, cx1, cy1) = (5u32, 44u32, 26u32, 57u32);
        for force in [false, true] {
            state.force_opaque_alpha = force;
            let mut target = RenderTarget::with_colors(w, h, &[ColorFormat::Rgba8], false, false)
                .expect("target");
            assert!(run_level(
                &tape,
                &uniforms,
                &state,
                &mut target,
                &level,
                &sampler,
                quad
            ));
            let got = target.primary_rgba8().expect("rgba8").to_vec();
            for y in 0..h {
                for x in 0..w {
                    let at = ((y * w + x) * 4) as usize;
                    if x >= cx0 && x < cx1 && y >= cy0 && y < cy1 {
                        let mut want = [
                            want_full[at],
                            want_full[at + 1],
                            want_full[at + 2],
                            want_full[at + 3],
                        ];
                        if force {
                            want[3] = 255;
                        }
                        for c in 0..4 {
                            let d = (i32::from(got[at + c]) - i32::from(want[c])).abs();
                            assert!(d <= 1, "pixel ({x},{y}) ch {c} diff {d} force={force}");
                        }
                    } else {
                        assert_eq!(
                            &got[at..at + 4],
                            &[0, 0, 0, 0],
                            "outside scissor ({x},{y}) force={force}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn blur9_vrs_2x2_matches_block_centres_and_rejects_odd_rects() {
        let prog = program(BLUR_VS, BLUR_FS, GlApi::WebGl1);
        let tape = tape_of(&prog);
        let (w, h) = (64u32, 64u32);
        let bytes = rgba8_pattern(w, h);
        let tex = upload_rgba8(w, h, &bytes);
        let level = MipLevel::new(w, h, 1, TexFormat::Rgba8, TexelData::U8(Rc::new(bytes)));
        let sampler = linear_sampler();
        let mut bound = BoundSamplers::new();
        assert!(bound.bind(0, &tex, sampler));
        let uniforms = blur9_uniforms(1.0 / w as f32, false);
        let state = state_for(w, h);
        let quad = fullscreen_quad(w, h, true);
        let mut target =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba8], false, false).expect("target");
        assert!(run_level(
            &tape,
            &uniforms,
            &state,
            &mut target,
            &level,
            &sampler,
            quad
        ));
        let got = target.primary_rgba8().expect("rgba8").to_vec();
        let want = reference_rgba8(&tape, &uniforms, &bound, w, h, quad);
        assert!(
            max_u8_diff(&got, &want) <= 1,
            "blur9 vrs diff {}",
            max_u8_diff(&got, &want)
        );
        let mut odd = quad;
        odd.x1 = 63;
        let mut target =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba8], false, false).expect("target");
        assert!(!run_level(
            &tape,
            &uniforms,
            &state,
            &mut target,
            &level,
            &sampler,
            odd
        ));
    }

    #[test]
    fn repeat_wrap_and_invalid_draw_state_are_rejected() {
        let prog = program(BLUR_VS, BLUR_FS, GlApi::WebGl1);
        let tape = tape_of(&prog);
        let (w, h) = (64u32, 64u32);
        let bytes = rgba8_pattern(w, h);
        let tex = upload_rgba8(w, h, &bytes);
        let level = MipLevel::new(w, h, 1, TexFormat::Rgba8, TexelData::U8(Rc::new(bytes)));
        let uniforms = blur9_uniforms(1.0 / w as f32, false);
        let state = state_for(w, h);
        let quad = fullscreen_quad(w, h, false);
        let mut repeat = linear_sampler();
        repeat.wrap_s = WrapMode::Repeat;
        let mut target =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba8], false, false).expect("target");
        assert!(!run_level(
            &tape,
            &uniforms,
            &state,
            &mut target,
            &level,
            &repeat,
            quad
        ));
        assert!(!try_run_separable_draw(
            &tape,
            &uniforms,
            &state,
            &mut target,
            &tex,
            &repeat,
            quad
        ));
        let sampler = linear_sampler();
        let mut blended = state_for(w, h);
        blended.blend.enabled = true;
        assert!(!run_level(
            &tape,
            &uniforms,
            &blended,
            &mut target,
            &level,
            &sampler,
            quad
        ));
        let mut masked = state_for(w, h);
        masked.color_mask = [true, true, true, false];
        assert!(!run_level(
            &tape,
            &uniforms,
            &masked,
            &mut target,
            &level,
            &sampler,
            quad
        ));
    }

    fn prepared(pos: [[f32; 2]; 3], inv_area: f32, vary_base: usize) -> crate::raster::PreparedTri {
        crate::raster::PreparedTri {
            pos,
            z: [0.0; 3],
            inv_w: [1.0; 3],
            inv_area,
            depth_bias: 0.0,
            min: [0, 0],
            max: [64, 64],
            front_facing: true,
            inv_inv_w: 1.0,
            vary_base,
        }
    }

    #[test]
    fn fullscreen_tris_derive_screen_rect_and_uv_affine() {
        let (w, h) = (64u32, 64u32);
        let (wf, hf) = (w as f32, h as f32);
        let inv_area = 1.0 / (wf * hf);
        let tris = [
            prepared([[0.0, hf], [0.0, 0.0], [wf, hf]], inv_area, 0),
            prepared([[wf, hf], [0.0, 0.0], [wf, 0.0]], inv_area, 6),
        ];
        // u = x / w, v = 1 - y / h as affine varying triples for both triangles.
        let vary = [
            0.0f32, 0.0, 1.0, 0.0, 1.0, 0.0, // tri 0: (0,h),(0,0),(w,h)
            1.0, -1.0, 0.0, 0.0, 1.0, 1.0, // tri 1: (w,h),(0,0),(w,0)
        ];
        let state = state_for(w, h);
        let target =
            RenderTarget::with_colors(w, h, &[ColorFormat::Rgba8], false, false).expect("target");
        let quad = separable_quad_from_tris(&tris, &vary, 2, &state, &target, 0, true)
            .expect("fullscreen quad recognized");
        assert_eq!((quad.x0, quad.y0, quad.x1, quad.y1), (0, 0, 64, 64));
        assert!(quad.u0.abs() < 1e-6);
        assert!((quad.du_dx - 1.0 / wf).abs() < 1e-6);
        assert!((quad.v0 - 1.0).abs() < 1e-6);
        assert!((quad.dv_dy + 1.0 / hf).abs() < 1e-6);
        assert!(quad.vrs_2x2);
        // A collapsed rect pair carries the same affine plane with a negative inv_inv_w marker.
        let rect = [prepared([[0.0, hf], [0.0, 0.0], [wf, hf]], inv_area, 0)];
        let mut collapsed = rect;
        collapsed[0].inv_inv_w = -1.0;
        collapsed[0].min = [0, 0];
        collapsed[0].max = [64, 64];
        let rect_quad = separable_quad_from_tris(&collapsed, &vary, 2, &state, &target, 0, false)
            .expect("collapsed rect recognized");
        assert_eq!(
            (rect_quad.x0, rect_quad.y0, rect_quad.x1, rect_quad.y1),
            (0, 0, 64, 64)
        );
        assert!(rect_quad.u0.abs() < 1e-6);
        assert!((rect_quad.du_dx - 1.0 / wf).abs() < 1e-6);
        assert!((rect_quad.v0 - 1.0).abs() < 1e-6);
        assert!((rect_quad.dv_dy + 1.0 / hf).abs() < 1e-6);
        // A second slot pair past the stride is rejected.
        assert!(separable_quad_from_tris(&tris, &vary, 2, &state, &target, 1, false).is_none());
        // A triangle that does not cover the viewport is rejected.
        let short = [
            prepared([[0.0, 32.0], [0.0, 0.0], [64.0, 32.0]], inv_area, 0),
            prepared([[64.0, 32.0], [0.0, 0.0], [64.0, 0.0]], inv_area, 6),
        ];
        assert!(separable_quad_from_tris(&short, &vary, 2, &state, &target, 0, false).is_none());
    }

    fn scalar_post(
        px: [f32; 4],
        out_const: &[Option<f32>; 4],
        clamp: &[Option<(f32, f32)>; 4],
        force_alpha: bool,
    ) -> [f32; 4] {
        let mut c = px;
        for ch in 0..4 {
            if let Some(v) = out_const[ch] {
                c[ch] = v;
            } else if let Some((lo, hi)) = clamp[ch] {
                c[ch] = c[ch].clamp(lo, hi);
            }
        }
        if force_alpha {
            c[3] = 1.0;
        }
        c
    }

    struct PostConfig {
        out_const: [Option<f32>; 4],
        clamp: [Option<(f32, f32)>; 4],
        force_alpha: bool,
    }

    #[test]
    fn write_row_matches_scalar_postprocessing_for_u8_and_f32() {
        let edge = [
            f32::NAN,
            f32::NEG_INFINITY,
            -1.5,
            -0.0,
            0.0,
            0.25,
            0.5,
            0.999_999_94,
            1.0,
            1.5,
            f32::INFINITY,
        ];
        let configs = [
            PostConfig {
                out_const: [None; 4],
                clamp: [None; 4],
                force_alpha: false,
            },
            PostConfig {
                out_const: [None, None, None, Some(1.0)],
                clamp: [None; 4],
                force_alpha: false,
            },
            PostConfig {
                out_const: [None; 4],
                clamp: [Some((-0.25, 0.5)), Some((0.0, 1.0)), None, Some((0.1, 0.9))],
                force_alpha: false,
            },
            PostConfig {
                out_const: [Some(0.25), None, Some(0.8), Some(0.3)],
                clamp: [Some((0.0, 1.0)), Some((-1.0, 0.5)), Some((0.2, 0.7)), None],
                force_alpha: true,
            },
            PostConfig {
                out_const: [None; 4],
                clamp: [Some((0.0, 1.0)), None, None, None],
                force_alpha: true,
            },
        ];
        let stride = 16usize;
        let height = 3usize;
        let y = 1usize;
        for PostConfig {
            out_const,
            clamp,
            force_alpha,
        } in configs
        {
            for vrs in [false, true] {
                let (x0, width) = if vrs {
                    (2usize, 8usize)
                } else {
                    (3usize, 7usize)
                };
                let n = if vrs { width / 2 } else { width };
                let samples: Vec<Lane4> = (0..n)
                    .map(|i| {
                        let at = |k: usize| edge[(i * 5 + k * 3) % edge.len()];
                        Lane4::from_f32s(at(0), at(1), at(2), at(3))
                    })
                    .collect();
                let mut plan = SeparableDraw::empty();
                plan.out_const = out_const;
                plan.clamp = clamp;
                let out = RowOut::new(&plan, force_alpha);

                let mut bytes = vec![0xABu8; stride * height * 4];
                {
                    let mut plane = PlaneMut::U8 {
                        bytes: &mut bytes,
                        stride,
                    };
                    write_row(&mut plane, y, x0, &samples, vrs, out);
                    if vrs {
                        duplicate_row(&mut plane, y, x0, width);
                    }
                }
                let mut want_bytes = vec![0xABu8; stride * height * 4];
                for (i, px) in samples.iter().enumerate() {
                    let c = scalar_post(px.to_f32s(), &out_const, &clamp, force_alpha);
                    let packed = Lane4::from_f32s(c[0], c[1], c[2], c[3]).to_u8x4();
                    let x = x0 + i * if vrs { 2 } else { 1 };
                    for dy in 0..if vrs { 2 } else { 1 } {
                        for dx in 0..if vrs { 2 } else { 1 } {
                            let at = ((y + dy) * stride + x + dx) * 4;
                            want_bytes[at..at + 4].copy_from_slice(&packed);
                        }
                    }
                }
                assert_eq!(bytes, want_bytes, "u8 vrs={vrs} force={force_alpha}");

                let sentinel = -1234.5f32;
                let mut floats = vec![sentinel; stride * height * 4];
                {
                    let mut plane = PlaneMut::F32 {
                        floats: &mut floats,
                        stride,
                    };
                    write_row(&mut plane, y, x0, &samples, vrs, out);
                    if vrs {
                        duplicate_row(&mut plane, y, x0, width);
                    }
                }
                let mut want_floats = vec![sentinel; stride * height * 4];
                for (i, px) in samples.iter().enumerate() {
                    let c = scalar_post(px.to_f32s(), &out_const, &clamp, force_alpha);
                    let x = x0 + i * if vrs { 2 } else { 1 };
                    for dy in 0..if vrs { 2 } else { 1 } {
                        for dx in 0..if vrs { 2 } else { 1 } {
                            let at = ((y + dy) * stride + x + dx) * 4;
                            want_floats[at..at + 4].copy_from_slice(&c);
                        }
                    }
                }
                assert_eq!(
                    floats.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    want_floats.iter().map(|v| v.to_bits()).collect::<Vec<_>>(),
                    "f32 vrs={vrs} force={force_alpha}"
                );
            }
        }
    }

    #[test]
    fn run_horizontal_rejects_overflowing_uv_span_without_allocating() {
        let w = 8usize;
        let h = 8usize;
        let src: Vec<f32> = (0..(w * h * 4)).map(|i| i as f32).collect();
        let taps = [(0i32, Lane4::from_f32s(1.0, 1.0, 1.0, 1.0))];
        let plan = SeparableDraw::empty();
        let out = RowOut::new(&plan, false);
        let mut bytes = vec![0u8; w * h * 4];
        let mut scratch = SeparableScratch::default();
        // 6.25e7 * 8 = 5e8 texel step: base_last overflows i32 across 8 samples.
        let quad = SeparableQuad {
            x0: 0,
            y0: 0,
            x1: w as i32,
            y1: h as i32,
            u0: 0.0,
            du_dx: 6.25e7,
            v0: 1.0,
            dv_dy: -1.0 / h as f32,
            vrs_2x2: false,
        };
        let mut plane = PlaneMut::U8 {
            bytes: &mut bytes,
            stride: w,
        };
        let ok = run_horizontal(
            &taps,
            out,
            SepPixels::F32(&src),
            w,
            h,
            FilterMode::Linear,
            quad,
            0,
            0,
            w,
            h,
            false,
            false,
            &mut plane,
            &mut scratch,
        );
        assert!(!ok, "overflowing UV span must fall back");
        assert!(
            scratch.h_buf.is_empty(),
            "rejected pass must not size h_buf"
        );
        assert!(scratch.h_buf.capacity() <= MAX_SEP_HBUF_ELEMS);
    }

    #[test]
    fn sep_scratch_guard_clears_and_shrinks_on_early_return() {
        let ok = with_sep_scratch(|scratch| {
            let big = SEP_SCRATCH_RETAIN_CAP_LANE4 * 2;
            let big_keys = SEP_SCRATCH_RETAIN_BYTES / core::mem::size_of::<i32>() + 1;
            scratch.h_buf.resize(big, Lane4::zero());
            scratch.out_row.resize(big, Lane4::zero());
            scratch.cache_data.resize(big, Lane4::zero());
            scratch.cache_keys.resize(big_keys, 7);
            false
        });
        assert!(!ok, "early return must propagate");
        SEP_SCRATCH.with(|cell| {
            let scratch = cell.borrow();
            assert!(scratch.h_buf.is_empty());
            assert!(scratch.out_row.is_empty());
            assert!(scratch.cache_data.is_empty());
            assert!(scratch.cache_keys.is_empty());
            assert!(scratch.h_buf.capacity() <= SEP_SCRATCH_RETAIN_CAP_LANE4);
            assert!(scratch.out_row.capacity() <= SEP_SCRATCH_RETAIN_CAP_LANE4);
            assert!(scratch.cache_data.capacity() <= SEP_SCRATCH_RETAIN_CAP_LANE4);
            assert!(
                scratch.cache_keys.capacity() * core::mem::size_of::<i32>()
                    <= SEP_SCRATCH_RETAIN_BYTES
            );
        });
    }
}
