// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Vertex-shader fast kernel: affine-in-attributes IR evaluated 16-wide. `detect` accepts
//! straight-line stages whose outputs are low-degree polynomials over attribute slots with
//! uniform coefficients; `prepare` folds uniforms once per draw into sparse 16-wide FMA steps.
//! A `divisor > 0` attribute folds into a bound coefficient, including dot/divide expressions.

mod eval;
mod exec;
mod plan;
#[cfg(test)]
mod tests;

pub use plan::{VsFastKernel, VsFastPlan, VsFastScratch};

/// Widest op stream a kernel accepts, so recognition stays a link-time cost.
const MAX_OPS: usize = 256;
/// Most terms one output value may keep; a longer polynomial is more work than the VM.
const MAX_TERMS: usize = 24;
/// Most bilinear terms one output value may keep. An expanded per-instance matrix product
/// costs several times the FMAs of the VM's fused `VecFmadd` stream, so it falls back.
const MAX_BILINEAR_TERMS: usize = 6;
/// Most per-instance attribute scalars one folded coefficient may combine: a `mat4` instance
/// attribute spans sixteen, and a wider form (two multiplied matrices) is more work than the VM.
const MAX_COEF_TERMS: usize = 16;
/// Most nonlinear per-instance expression nodes one coefficient pool may hold; a longer tape
/// costs more per instance than running the VM.
const MAX_EXPR_NODES: usize = 256;
/// Plan registers: one accumulator plus the three `normalize` reads and writes.
const PLAN_REGS: usize = 4;
/// Marks a linear monomial: the term carries one attribute slot, not a product.
const NO_SLOT: u16 = u16::MAX;
/// Inline term capacity of one pure-affine output row; `mat4 * vec4` and `mat3 * vec3` fit.
const AFFINE_INLINE_TERMS: usize = 4;
/// Bit marking an affine term slot that reads a computed nonlinear feature, not an attribute.
const FEATURE_BIT: u16 = 0x8000;
/// Most nonlinear features one plan evaluates, bounding the feature array on the stack.
const MAX_FEATURES: usize = 16;
