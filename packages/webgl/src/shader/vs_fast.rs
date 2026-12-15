// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Vertex-shader fast kernel: affine-in-attributes IR evaluated 16-wide. `detect` accepts
//! straight-line stages whose outputs are low-degree polynomials over attribute slots with
//! uniform coefficients; `prepare` folds uniforms once per draw into sparse 16-wide FMA steps.
//! A `divisor > 0` attribute is one value per instance, so it folds into a bound coefficient.

use core::mem::size_of;

use crate::math::{Lane16, Lane4};
use crate::shader::ir::{CompiledShader, Op, VecBinOp, VecUnOp, MAX_ATTRIB_SLOTS};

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
/// Plan registers: one accumulator plus the three `normalize` reads and writes.
const PLAN_REGS: usize = 4;
/// Marks a linear monomial: the term carries one attribute slot, not a product.
const NO_SLOT: u16 = u16::MAX;
/// Inline term capacity of one pure-affine output row; `mat4 * vec4` and `mat3 * vec3` fit.
const AFFINE_INLINE_TERMS: usize = 4;

/// One `k * instance_attr_scalar` term of a folded coefficient.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CoefTerm {
    slot: u16,
    k: f32,
}

/// `bias + sum(terms)`: the value one step's splatted constant takes once an instance is bound.
/// A `divisor > 0` attribute contributes one term here instead of a polynomial monomial, so a
/// coefficient with no terms is uniform-only and never depends on the instance.
#[derive(Clone, Copy, Debug)]
struct Coef {
    bias: f32,
    terms: [CoefTerm; MAX_COEF_TERMS],
    len: u8,
}

/// `f32` equality by bits: `+0 == -0`, and NaN is never equal to anything.
#[inline(always)]
fn f32_bits_eq(a: f32, b: f32) -> bool {
    let (x, y) = (a.to_bits(), b.to_bits());
    let nan = (x & 0x7fff_ffff) > 0x7f80_0000 || (y & 0x7fff_ffff) > 0x7f80_0000;
    !nan && (x == y || ((x | y) & 0x7fff_ffff) == 0)
}

impl PartialEq for Coef {
    /// Compares only the active terms, so a stale compacted tail never splits an intern hit.
    fn eq(&self, other: &Self) -> bool {
        f32_bits_eq(self.bias, other.bias)
            && self.len == other.len
            && self.terms() == other.terms()
    }
}

impl Coef {
    /// The uniform-only zero coefficient, always interned at pool index 0.
    const ZERO: Self =
        Self { bias: 0.0, terms: [CoefTerm { slot: 0, k: 0.0 }; MAX_COEF_TERMS], len: 0 };

    fn terms(&self) -> &[CoefTerm] {
        let len = usize::from(self.len).min(MAX_COEF_TERMS);
        &self.terms[..len]
    }

    fn is_constant(&self) -> bool {
        self.len == 0
    }

    /// Negates `other` into this zeroed coefficient, keeping its active term count.
    fn neg_into(&mut self, other: &Self) {
        self.bias = -other.bias;
        self.len = other.len;
        for (dst, term) in self.terms.iter_mut().zip(other.terms()) {
            *dst = CoefTerm { k: -term.k, ..*term };
        }
    }

    /// Compacts away the terms whose weight is zero. Such a term adds `±0.0` to the sum for
    /// any finite instance scalar, so dropping it keeps the value exact and stops one zeroed
    /// matrix column from inflating every coefficient to the whole attribute.
    fn retain_nonzero(&mut self) {
        let mut write = 0usize;
        let len = usize::from(self.len).min(MAX_COEF_TERMS);
        for read in 0..len {
            let term = self.terms[read];
            if term.k != 0.0 {
                self.terms[write] = term;
                write += 1;
            }
        }
        self.len = write as u8;
    }

    /// Adds two coefficients into this zeroed one; a form spanning more than `MAX_COEF_TERMS`
    /// scalars is refused.
    fn add_into(&mut self, a: &Self, b: &Self) -> bool {
        self.bias = a.bias + b.bias;
        self.len = 0;
        for term in a.terms().iter().chain(b.terms()) {
            let existing = self.terms().iter().position(|slot| slot.slot == term.slot);
            match existing {
                Some(index) => {
                    if let Some(slot) = self.terms.get_mut(index) {
                        slot.k += term.k;
                    }
                }
                None => {
                    if usize::from(self.len) >= MAX_COEF_TERMS {
                        return false;
                    }
                    if let Some(slot) = self.terms.get_mut(usize::from(self.len)) {
                        *slot = *term;
                    }
                    self.len += 1;
                }
            }
        }
        self.retain_nonzero();
        true
    }

    /// Scales one side by the other into this zeroed coefficient; two instance-dependent
    /// factors have no affine form.
    fn mul_into(&mut self, a: &Self, b: &Self) -> bool {
        let (other, form) = if b.is_constant() {
            (b, a)
        } else if a.is_constant() {
            (a, b)
        } else {
            return false;
        };
        self.terms = form.terms;
        let scale = other.bias;
        self.bias = form.bias * scale;
        self.len = form.len;
        for term in self.terms.iter_mut() {
            term.k *= scale;
        }
        self.retain_nonzero();
        true
    }
}

/// Fallback coefficient for out-of-range pool indices, so `get` never copies a `Coef`.
static ZERO_COEF: Coef = Coef::ZERO;

/// Interned coefficients for one symbolic run, so a term and a step carry a small index.
#[derive(Debug)]
struct CoefPool {
    coefs: Vec<Coef>,
}

impl Default for CoefPool {
    fn default() -> Self {
        Self { coefs: vec![Coef::ZERO] }
    }
}

impl CoefPool {
    /// Resets to the zero coefficient at index 0, so `Poly::default()` is the zero value.
    fn clear(&mut self) {
        self.coefs.clear();
        self.coefs.push(Coef::ZERO);
    }

    /// Pushes a zero coefficient and returns its index, for an in-place fill before `intern_last`.
    fn push_zero(&mut self) -> usize {
        let index = self.coefs.len();
        self.coefs.push(Coef::ZERO);
        index
    }

    /// Returns the last pushed coefficient's index, popping it when an earlier equal one exists.
    #[inline(never)]
    fn intern_last(&mut self, len: usize) -> u32 {
        let found = match self.coefs.split_last() {
            Some((candidate, existing)) => existing.iter().position(|other| other == candidate),
            None => None,
        };
        match found {
            Some(index) => {
                self.coefs.pop();
                index as u32
            }
            None => len as u32,
        }
    }

    fn get(&self, index: u32) -> &Coef {
        self.coefs.get(index as usize).unwrap_or(&ZERO_COEF)
    }

    #[inline(never)]
    fn constant(&mut self, bias: f32) -> u32 {
        let index = self.push_zero();
        if let Some(coef) = self.coefs.last_mut() {
            coef.bias = bias;
        }
        self.intern_last(index)
    }

    /// One per-instance attribute scalar, read as a coefficient.
    #[inline(never)]
    fn symbol(&mut self, slot: u16) -> u32 {
        let index = self.push_zero();
        if let Some(coef) = self.coefs.last_mut() {
            coef.terms[0] = CoefTerm { slot, k: 1.0 };
            coef.len = 1;
        }
        self.intern_last(index)
    }

    /// The folded value of a uniform-only coefficient.
    fn const_value(&self, index: u32) -> Option<f32> {
        let coef = self.get(index);
        coef.is_constant().then_some(coef.bias)
    }

    #[inline(never)]
    fn add(&mut self, a: u32, b: u32) -> Option<u32> {
        let index = self.push_zero();
        let ok = {
            let (existing, tail) = self.coefs.split_at_mut(index);
            let a = existing.get(a as usize).unwrap_or(&ZERO_COEF);
            let b = existing.get(b as usize).unwrap_or(&ZERO_COEF);
            tail.first_mut().is_some_and(|out| out.add_into(a, b))
        };
        if !ok {
            self.coefs.pop();
            return None;
        }
        Some(self.intern_last(index))
    }

    #[inline(never)]
    fn neg(&mut self, a: u32) -> u32 {
        let index = self.push_zero();
        {
            let (existing, tail) = self.coefs.split_at_mut(index);
            let a = existing.get(a as usize).unwrap_or(&ZERO_COEF);
            if let Some(out) = tail.first_mut() {
                out.neg_into(a);
            }
        }
        self.intern_last(index)
    }

    #[inline(never)]
    fn mul(&mut self, a: u32, b: u32) -> Option<u32> {
        let index = self.push_zero();
        let ok = {
            let (existing, tail) = self.coefs.split_at_mut(index);
            let a = existing.get(a as usize).unwrap_or(&ZERO_COEF);
            let b = existing.get(b as usize).unwrap_or(&ZERO_COEF);
            tail.first_mut().is_some_and(|out| out.mul_into(a, b))
        };
        if !ok {
            self.coefs.pop();
            return None;
        }
        Some(self.intern_last(index))
    }
}

/// One monomial of an output value: `k * attr[a]`, or `k * attr[a] * attr[b]` when `b` is set.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Term {
    a: u16,
    b: u16,
    /// Interned coefficient, so one form costs one index however often it appears.
    k: u32,
}

/// `bias + sum(terms)`: an attribute-affine value whose coefficients are `Coef` pool indices.
#[derive(Clone, Debug, Default)]
struct Poly {
    bias: u32,
    terms: Vec<Term>,
}

/// A value that reads no attribute, so every op on it folds at prepare time.
fn constant_poly(coefs: &mut CoefPool, bias: f32) -> Poly {
    Poly { bias: coefs.constant(bias), terms: Vec::new() }
}

/// One value in the evaluator's arena. Values are immutable once pushed, so a register
/// assignment is a cheap index copy and shared subexpressions cost nothing to duplicate.
#[derive(Clone, Debug)]
enum Value {
    /// Affine or bilinear polynomial over attribute slots.
    Poly(Poly),
    /// One component of `normalize(vec3)`; `src` holds the three source values.
    Norm { src: [u32; 3], comp: u8 },
}

/// The arena a stage evaluated to, plus the `(output slot, value)` stores its body performed,
/// and the reusable buffers one plan rebuild borrows so a per-draw uniform change allocates none.
#[derive(Debug, Default)]
pub struct VsFastScratch {
    arena: Vec<Value>,
    /// Register file: an arena index per register, or `None` before its first write.
    regs: Vec<Option<u32>>,
    stores: Vec<(u16, u32)>,
    steps: Vec<Step>,
    /// Interned coefficients of the run, so a `Term` stays two slots plus an index.
    coefs: CoefPool,
}

impl VsFastScratch {
    /// Returns a dropped plan's step buffer so the next rebuild reuses its capacity.
    pub fn recycle(&mut self, plan: Option<VsFastPlan>) {
        if let Some(plan) = plan {
            self.steps = plan.steps;
        }
    }
}

/// A vertex stage recognized as an affine match, before its uniforms are folded in.
#[derive(Clone, Debug)]
pub struct VsFastKernel {
    ops: Box<[Op]>,
    setup_ops: Box<[Op]>,
    const_pool: Box<[u32]>,
    const_inits: Box<[(u16, f32)]>,
    uniform_inits: Box<[(u16, u16)]>,
    num_regs: usize,
}

impl VsFastKernel {
    /// Recognizes a whole vertex stage, or `None` when the VM must run it.
    pub fn detect(vs: &CompiledShader) -> Option<Self> {
        // An empty body writes no output, and a compacted stage has no wide ops to walk.
        if vs.ops.is_empty() || vs.ops.len() > MAX_OPS || vs.setup_ops.len() > MAX_OPS {
            return None;
        }
        // `gl_VertexID`/`gl_InstanceID` are lane inputs a folded plan cannot reproduce.
        if vs.reflection.builtin_mask != 0 {
            return None;
        }
        let kernel = Self {
            ops: vs.ops.as_slice().into(),
            setup_ops: vs.setup_ops.as_slice().into(),
            const_pool: vs.const_pool.as_slice().into(),
            const_inits: vs.const_inits.as_slice().into(),
            uniform_inits: vs.uniform_inits.as_slice().into(),
            num_regs: vs.num_regs,
        };
        // Validate with every uniform read as zero. Term structure never depends on a value,
        // because a term is kept even when its coefficient is zero, so this is the same walk
        // `prepare` repeats against the real values.
        if kernel.evaluate(&[], 0).is_some() {
            return Some(kernel);
        }
        // An instanced stage only folds once its `divisor > 0` attributes read as instance
        // constants, and the VAO is unknown at link time, so accept it when any single
        // declared attribute being per-instance folds the stage.
        for attrib in &vs.reflection.attributes {
            let start = usize::from(attrib.slot_start);
            let span = attrib.ty.scalar_count().max(4);
            let mask = (0..span)
                .filter(|offset| start + offset < MAX_ATTRIB_SLOTS)
                .fold(0u64, |mask, offset| mask | 1u64 << (start + offset));
            if kernel.evaluate(&[], mask).is_some() {
                return Some(kernel);
            }
        }
        None
    }

    /// Folds this stage's uniforms into a plan, or `None` when the VM must run it.
    pub fn prepare(&self, uniforms: &[f32]) -> Option<VsFastPlan> {
        self.prepare_with_scratch(&mut VsFastScratch::default(), uniforms, 0)
    }

    /// Same as `prepare`, reusing `scratch`'s buffers across draws. `inst_attr_mask` marks the
    /// attribute slots whose `divisor > 0` value is constant across one instance, so those
    /// reads become coefficients `bind_instance` evaluates once per instance.
    pub fn prepare_with_scratch(
        &self,
        scratch: &mut VsFastScratch,
        uniforms: &[f32],
        inst_attr_mask: u64,
    ) -> Option<VsFastPlan> {
        // A non-finite coefficient makes the order terms accumulate in observable, and the
        // plan does not promise the VM's order, so those draws stay on the VM.
        if uniforms.iter().any(|value| !value.is_finite()) {
            return None;
        }
        let VsFastScratch { arena, regs, stores, steps, coefs } = scratch;
        self.evaluate_into(uniforms, inst_attr_mask, arena, regs, stores, coefs)?;
        VsFastPlan::build_into(arena, stores, steps, coefs)
    }

    /// Bytes this kernel holds beyond `size_of::<Self>()`, for the program memory budget.
    pub fn heap_bytes(&self) -> usize {
        self.ops.len() * size_of::<Op>()
            + self.setup_ops.len() * size_of::<Op>()
            + self.const_pool.len() * size_of::<u32>()
            + self.const_inits.len() * size_of::<(u16, f32)>()
            + self.uniform_inits.len() * size_of::<(u16, u16)>()
            + size_of::<Self>()
    }

    /// Op count of the wide stream this kernel replaced, for tests and cost reporting.
    pub fn op_count(&self) -> usize {
        self.setup_ops.len() + self.ops.len()
    }

    /// Runs the whole stage symbolically: `setup_ops`, then the body, collecting its stores.
    fn evaluate(&self, uniforms: &[f32], inst_attr_mask: u64) -> Option<()> {
        let mut scratch = VsFastScratch::default();
        self.evaluate_into(
            uniforms,
            inst_attr_mask,
            &mut scratch.arena,
            &mut scratch.regs,
            &mut scratch.stores,
            &mut scratch.coefs,
        )
    }

    /// Runs the whole stage symbolically into caller-owned buffers, clearing them first.
    fn evaluate_into(
        &self,
        uniforms: &[f32],
        inst_attr_mask: u64,
        arena: &mut Vec<Value>,
        regs: &mut Vec<Option<u32>>,
        stores: &mut Vec<(u16, u32)>,
        coefs: &mut CoefPool,
    ) -> Option<()> {
        arena.clear();
        regs.clear();
        regs.resize(self.num_regs, None);
        stores.clear();
        coefs.clear();
        let mut eval = Eval { arena, regs, const_pool: &self.const_pool, inst_attr_mask };
        // `init_draw` writes the constants first and the uniforms second, so a register
        // named by both ends up holding the uniform.
        for &(reg, value) in self.const_inits.iter() {
            let idx = eval.push(Value::Poly(constant_poly(coefs, value)));
            eval.set(reg, idx);
        }
        for &(reg, slot) in self.uniform_inits.iter() {
            let bias = uniforms.get(slot as usize).copied().unwrap_or(0.0);
            let idx = eval.push(Value::Poly(constant_poly(coefs, bias)));
            eval.set(reg, idx);
        }
        eval.run(&self.setup_ops, stores, coefs)?;
        eval.run(&self.ops, stores, coefs)?;
        Some(())
    }
}

/// A vertex stage with its uniforms folded into a straight-line 16-wide plan.
#[derive(Clone, Debug)]
pub struct VsFastPlan {
    steps: Vec<Step>,
    /// Splatted coefficient per step, indexed by the step's coefficient field.
    coefs: Vec<Lane16>,
    /// `(coefs index, forms index)` for every coefficient `bind_lanes` must rewrite.
    patches: Vec<(u32, u32)>,
    /// Slots the plan writes; every other slot stays zero, as `ShaderVm::exec_vertex` leaves it.
    written: u128,
    /// Flat rows with at most four terms, in store order; empty for bilinear or normalize plans.
    affine_rows: Vec<AffineRow>,
    /// Pure-affine rows with more than four terms, evaluated by an outlined helper.
    affine_long_rows: Vec<AffineRow>,
    /// `normalize(vec3)` groups whose three source rows were stored into `slots`.
    norm_groups: Vec<NormGroup>,
    /// All terms of each long row, indexed by `AffineRow::terms_start`.
    affine_terms: Vec<AffineTerm>,
    /// True when every step compiled into rows and norm groups, so `exec_16` skips the switch.
    pure_affine: bool,
    /// Flat coefficient bind operations, in `patches` order, for uniform and wide binding.
    bind_coefs: Vec<BindCoef>,
    /// Terms past the inline four of each `bind_coefs` entry, indexed by `extra_start`.
    bind_terms: Vec<CoefTerm>,
    /// Unique instance attribute slots referenced by `patches`, with their bound lane bits.
    inst_slots: Vec<InstSlot>,
    /// True while `coefs` hold the last wide binding for `inst_slots`' lane-8 bits.
    wide_lane_valid: bool,
    /// Lane in `coefs` holding each uniform coefficient: 0, 8, or `u8::MAX` for wide.
    uniform_lane: u8,
    /// True while `coefs` hold the coefficients bound for `inst_slots`' lane-0 bits.
    cache_valid: bool,
}

/// One per-instance attribute slot plus the bits last observed in its lane 0 and lane 8.
#[derive(Clone, Copy, Debug)]
struct InstSlot {
    slot: u16,
    last_bits: u32,
    wide_lane8: u32,
}

/// One `slot * coefs[coef]` term of a flat affine row; both indices fit `u16`.
#[derive(Clone, Copy, Debug)]
struct AffineTerm {
    slot: u16,
    coef: u16,
}

/// One pure-affine output row: `coefs[bias] + sum(terms)` evaluated in term order.
/// Short rows keep their terms inline; long rows live in `VsFastPlan::affine_terms`.
#[derive(Clone, Copy, Debug)]
struct AffineRow {
    out_slot: u16,
    bias: u16,
    terms_start: u16,
    len: u8,
    terms: [AffineTerm; AFFINE_INLINE_TERMS],
}

/// Output slots holding the three components of one `normalize(vec3)` result.
#[derive(Clone, Copy, Debug)]
struct NormGroup {
    slots: [u16; 3],
}

/// One per-instance coefficient to bind: `dst` in `coefs`, its bias and up to four terms.
#[derive(Clone, Copy, Debug)]
struct BindCoef {
    dst: u32,
    bias: f32,
    extra_start: u16,
    len: u8,
    terms: [CoefTerm; AFFINE_INLINE_TERMS],
}

/// One 16-wide step of a prepared plan. Coefficients are pre-splatted, so a step is one
/// FMA with no register-file load and no dispatch.
#[derive(Clone, Copy, Debug)]
enum Step {
    /// `reg[dst] = coefs[coef]`.
    Start { dst: u8, coef: u32 },
    /// `reg[dst] = input[slot].mul_add(coefs[k], coefs[bias])`, fusing a Start with its Lin.
    StartLin { dst: u8, slot: u16, k: u32, bias: u32 },
    /// `reg[dst] = reg[dst].mul_add(input[slot], coefs[coef])`.
    Lin { dst: u8, slot: u16, coef: u32 },
    /// `reg[dst] = reg[dst].mul_add(input[a].mul(input[b]), coefs[coef])`.
    Bil { dst: u8, a: u16, b: u16, coef: u32 },
    /// `reg[dst..dst + 3] = normalize(reg[src..src + 3])`, safe when `dst == src`.
    Norm { dst: u8, src: u8 },
    /// `outputs[slot] = reg[src]`.
    Store { slot: u16, src: u8 },
}

/// The step and coefficient buffers one plan build fills, plus the pool its indices name.
struct Builder<'a> {
    pool: &'a CoefPool,
    coefs: Vec<Lane16>,
    forms: Vec<&'a Coef>,
    patches: Vec<(u32, u32)>,
}

impl Builder<'_> {
    /// Appends one coefficient and returns its `coefs` index.
    fn push(&mut self, index: u32) -> u32 {
        let pool = self.pool;
        let coef = pool.get(index);
        let slot = self.coefs.len() as u32;
        // A per-instance form starts at its value with every instance scalar zero, so an
        // unbound plan still executes the right shape.
        self.coefs.push(Lane16::splat_f32(coef.bias));
        if !coef.is_constant() {
            self.forms.push(coef);
            self.patches.push((slot, (self.forms.len() - 1) as u32));
        }
        slot
    }
}

/// One quad of a 16-lane register, with no runtime array-index panic site.
#[inline(always)]
fn lane16_quad(lane: &Lane16, quad: usize) -> Lane4 {
    match quad {
        0 => lane.0[0],
        1 => lane.0[1],
        2 => lane.0[2],
        _ => lane.0[3],
    }
}

/// Writes one quad of a 16-lane register, with no runtime array-index panic site.
#[inline(always)]
fn set_lane16_quad(lane: &mut Lane16, quad: usize, value: Lane4) {
    match quad {
        0 => lane.0[0] = value,
        1 => lane.0[1] = value,
        2 => lane.0[2] = value,
        _ => lane.0[3] = value,
    }
}

/// First lane of a quad as `f32`, avoiding a full quad extract on wasm.
#[inline(always)]
fn lane4_lane0_f32(lane: Lane4) -> f32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        core::arch::wasm32::f32x4_extract_lane::<0>(lane.0)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        f32::from_bits(lane.0[0])
    }
}

/// First lane of a quad as raw bits, avoiding a full quad extract on wasm.
#[inline(always)]
fn lane4_lane0_bits(lane: Lane4) -> u32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        core::arch::wasm32::i32x4_extract_lane::<0>(lane.0) as u32
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        lane.0[0]
    }
}

/// True when every lane of `value` has bit pattern `bits`; NaN is never uniform.
#[cfg_attr(all(target_arch = "wasm32", target_feature = "simd128"), inline(always))]
#[cfg_attr(not(all(target_arch = "wasm32", target_feature = "simd128")), inline(never))]
fn uniform_bits(value: &Lane16, bits: u32) -> bool {
    if (bits & 0x7fff_ffff) > 0x7f80_0000 {
        return false;
    }
    let diff = value.xor(Lane16::splat_f32(f32::from_bits(bits)));
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        !diff.0[0].or(diff.0[1]).or(diff.0[2]).or(diff.0[3]).any_true()
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        let mut any = 0u32;
        for quad in diff.0.iter() {
            any |= quad.0[0] | quad.0[1] | quad.0[2] | quad.0[3];
        }
        any == 0
    }
}

#[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
#[inline(always)]
fn scalar_term(term: &CoefTerm, inputs: &[Lane16; MAX_ATTRIB_SLOTS], acc: f32) -> f32 {
    let lane = lane4_lane0_f32(inputs[usize::from(term.slot) & (MAX_ATTRIB_SLOTS - 1)].0[0]);
    lane.mul_add(term.k, acc)
}

#[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
#[inline(always)]
fn lane4_term(term: &CoefTerm, inputs: &[Lane16; MAX_ATTRIB_SLOTS], acc: Lane4) -> Lane4 {
    let lane = lane4_lane0_f32(inputs[usize::from(term.slot) & (MAX_ATTRIB_SLOTS - 1)].0[0]);
    Lane4::splat_f32(lane).mul_add(Lane4::splat_f32(term.k), acc)
}

#[inline(always)]
fn wide_term(term: &CoefTerm, inputs: &[Lane16; MAX_ATTRIB_SLOTS], acc: Lane16) -> Lane16 {
    let scalar = inputs[usize::from(term.slot) & (MAX_ATTRIB_SLOTS - 1)];
    scalar.mul_add(Lane16::splat_f32(term.k), acc)
}

/// Applies one affine term reading its uniform coefficient from lane 0 or lane 8.
#[inline(always)]
fn affine_term_uniform(
    coefs: &[Lane16],
    inputs: &[Lane16; MAX_ATTRIB_SLOTS],
    term: &AffineTerm,
    acc: Lane16,
    last_input: usize,
    last_coef: usize,
    quad: usize,
) -> Lane16 {
    let input = inputs[usize::from(term.slot) & last_input];
    let coef = &coefs[usize::from(term.coef).min(last_coef)];
    let lane = if quad == 2 { coef.0[2] } else { coef.0[0] };
    input.mul_add(Lane16::splat_f32(lane4_lane0_f32(lane)), acc)
}

/// Applies one affine term using its full 16-lane coefficient.
#[inline(always)]
fn affine_term_wide(
    coefs: &[Lane16],
    inputs: &[Lane16; MAX_ATTRIB_SLOTS],
    term: &AffineTerm,
    acc: Lane16,
    last_input: usize,
    last_coef: usize,
) -> Lane16 {
    let input = inputs[usize::from(term.slot) & last_input];
    let coef = coefs[usize::from(term.coef).min(last_coef)];
    input.mul_add(coef, acc)
}

/// Evaluates one coefficient from lane 0 of a uniform batch. On wasm one `Lane4` quad
/// matches `Lane16::mul_add` rounding; on host scalar `f32::mul_add` is the same value.
#[inline(always)]
fn eval_uniform_coef(
    coef: &BindCoef,
    extra: &[CoefTerm],
    inputs: &[Lane16; MAX_ATTRIB_SLOTS],
) -> f32 {
    let len = usize::from(coef.len);
    let t = &coef.terms;
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        // Builder only patches non-constant forms, so len is at least one.
        let mut value = lane4_term(&t[0], inputs, Lane4::splat_f32(coef.bias));
        if len > 1 {
            value = lane4_term(&t[1], inputs, value);
            if len > 2 {
                value = lane4_term(&t[2], inputs, value);
                if len > 3 {
                    value = lane4_term(&t[3], inputs, value);
                }
            }
            if len > AFFINE_INLINE_TERMS {
                let start = usize::from(coef.extra_start);
                let count = len - AFFINE_INLINE_TERMS;
                if let Some(terms) = extra.get(start..start.saturating_add(count)) {
                    for term in terms {
                        value = lane4_term(term, inputs, value);
                    }
                }
            }
        }
        lane4_lane0_f32(value)
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        // Builder only patches non-constant forms, so len is at least one.
        let mut value = scalar_term(&t[0], inputs, coef.bias);
        if len > 1 {
            value = scalar_term(&t[1], inputs, value);
            if len > 2 {
                value = scalar_term(&t[2], inputs, value);
                if len > 3 {
                    value = scalar_term(&t[3], inputs, value);
                }
            }
            if len > AFFINE_INLINE_TERMS {
                let start = usize::from(coef.extra_start);
                let count = len - AFFINE_INLINE_TERMS;
                if let Some(terms) = extra.get(start..start.saturating_add(count)) {
                    for term in terms {
                        value = scalar_term(term, inputs, value);
                    }
                }
            }
        }
        value
    }
}

/// Compiles a flat step sequence into affine rows and norm groups, or `None` when a step
/// needs bilinear, non-zero register or partial-normalize semantics the flat path skips.
fn compile_affine(
    steps: &[Step],
    coef_count: usize,
) -> Option<(Vec<AffineRow>, Vec<AffineRow>, Vec<NormGroup>, Vec<AffineTerm>)> {
    if coef_count > usize::from(u16::MAX) {
        return None;
    }
    let mut rows = Vec::new();
    let mut long_rows = Vec::new();
    let mut norm_groups = Vec::new();
    let mut extra: Vec<AffineTerm> = Vec::new();
    let mut index = 0usize;
    while index < steps.len() {
        let mut terms0 = [AffineTerm { slot: 0, coef: 0 }; MAX_TERMS];
        let (bias0, len0) = parse_affine_poly(steps, &mut index, 0, &mut terms0)?;
        if let Some(Step::Store { slot, src: 0 }) = steps.get(index).copied() {
            index += 1;
            push_affine_row(&mut rows, &mut long_rows, &mut extra, slot, bias0, &terms0, len0)?;
            continue;
        }
        // A norm group emits source rows into regs 0..3, then `Norm`, then component stores.
        let mut terms1 = [AffineTerm { slot: 0, coef: 0 }; MAX_TERMS];
        let (bias1, len1) = parse_affine_poly(steps, &mut index, 1, &mut terms1)?;
        let mut terms2 = [AffineTerm { slot: 0, coef: 0 }; MAX_TERMS];
        let (bias2, len2) = parse_affine_poly(steps, &mut index, 2, &mut terms2)?;
        match steps.get(index).copied()? {
            Step::Norm { dst: 0, src: 0 } => index += 1,
            _ => return None,
        }
        let mut slots = [None; 3];
        while let Some(Step::Store { slot, src }) = steps.get(index).copied() {
            let component = slots.get_mut(usize::from(src))?;
            if component.replace(slot).is_some() {
                return None;
            }
            index += 1;
        }
        let [Some(slot0), Some(slot1), Some(slot2)] = slots else { return None };
        push_affine_row(&mut rows, &mut long_rows, &mut extra, slot0, bias0, &terms0, len0)?;
        push_affine_row(&mut rows, &mut long_rows, &mut extra, slot1, bias1, &terms1, len1)?;
        push_affine_row(&mut rows, &mut long_rows, &mut extra, slot2, bias2, &terms2, len2)?;
        norm_groups.push(NormGroup { slots: [slot0, slot1, slot2] });
    }
    Some((rows, long_rows, norm_groups, extra))
}

/// Parses one register's `Start`/`StartLin`/`Lin` run into `terms`, returning its bias and
/// term count; the register must equal `dst`.
fn parse_affine_poly(
    steps: &[Step],
    index: &mut usize,
    dst: u8,
    terms: &mut [AffineTerm; MAX_TERMS],
) -> Option<(u32, usize)> {
    let mut len = 0usize;
    let bias = match steps.get(*index).copied()? {
        Step::Start { dst: d, coef } if d == dst => {
            *index += 1;
            coef
        }
        Step::StartLin { dst: d, slot, k, bias } if d == dst => {
            *index += 1;
            *terms.get_mut(len)? = AffineTerm { slot, coef: u16::try_from(k).ok()? };
            len += 1;
            bias
        }
        _ => return None,
    };
    while let Some(Step::Lin { dst: d, slot, coef }) = steps.get(*index).copied() {
        if d != dst {
            break;
        }
        *terms.get_mut(len)? = AffineTerm { slot, coef: u16::try_from(coef).ok()? };
        len += 1;
        *index += 1;
    }
    Some((bias, len))
}

/// Appends one compiled row, splitting rows past the inline term capacity into `long_rows`.
fn push_affine_row(
    rows: &mut Vec<AffineRow>,
    long_rows: &mut Vec<AffineRow>,
    extra: &mut Vec<AffineTerm>,
    out_slot: u16,
    bias: u32,
    terms: &[AffineTerm],
    len: usize,
) -> Option<()> {
    let mut inline_terms = [AffineTerm { slot: 0, coef: 0 }; AFFINE_INLINE_TERMS];
    let terms_start = if len > AFFINE_INLINE_TERMS {
        let start = u16::try_from(extra.len()).ok()?;
        extra.extend_from_slice(terms.get(..len)?);
        start
    } else {
        let inline_len = len.min(AFFINE_INLINE_TERMS);
        inline_terms[..inline_len].copy_from_slice(terms.get(..inline_len)?);
        0
    };
    let row = AffineRow {
        out_slot,
        bias: u16::try_from(bias).ok()?,
        terms_start,
        len: u8::try_from(len).ok()?,
        terms: inline_terms,
    };
    if len <= AFFINE_INLINE_TERMS {
        rows.push(row);
    } else {
        long_rows.push(row);
    }
    Some(())
}

impl VsFastPlan {
    /// Lays out one affine emission per stored output slot, reusing `steps`.
    fn build_into(
        arena: &[Value],
        stores: &[(u16, u32)],
        steps: &mut Vec<Step>,
        pool: &CoefPool,
    ) -> Option<Self> {
        steps.clear();
        let mut builder = Builder { pool, coefs: Vec::new(), forms: Vec::new(), patches: Vec::new() };
        let mut written = 0u128;
        // The three components of one `normalize` are stored back to back, so the second and
        // third reuse the registers the first filled instead of recomputing the source dot.
        let mut last_norm: Option<[u32; 3]> = None;
        for (index, &(slot, value)) in stores.iter().enumerate() {
            // A later store to the same slot overwrites this one, so emitting it is wasted.
            if stores
                .get(index + 1..)
                .is_some_and(|later_stores| later_stores.iter().any(|&(later, _)| later == slot))
            {
                continue;
            }
            // `written` is a `u128` bitmask, so a slot that would not fit bails the plan.
            if usize::from(slot) >= 128 {
                return None;
            }
            let component = match arena.get(value as usize)? {
                Value::Poly(_) => {
                    Self::emit(arena, value, 0, steps, &mut builder)?;
                    last_norm = None;
                    0
                }
                Value::Norm { src, comp } => {
                    if last_norm != Some(*src) {
                        Self::emit(arena, value, 0, steps, &mut builder)?;
                        last_norm = Some(*src);
                    }
                    *comp
                }
            };
            steps.push(Step::Store { slot, src: component });
            written |= 1u128 << slot;
        }
        let Builder { coefs, forms, patches, .. } = builder;
        let (affine_rows, affine_long_rows, norm_groups, affine_terms, pure_affine) =
            match compile_affine(steps, coefs.len()) {
                Some((rows, long_rows, groups, terms)) => (rows, long_rows, groups, terms, true),
                None => (Vec::new(), Vec::new(), Vec::new(), Vec::new(), false),
            };
        let mut inst_slots: Vec<InstSlot> = Vec::new();
        for &(_, form_index) in patches.iter() {
            let Some(form) = forms.get(form_index as usize) else { continue };
            for term in form.terms() {
                if !inst_slots.iter().any(|entry| entry.slot == term.slot) {
                    inst_slots.push(InstSlot {
                        slot: term.slot,
                        last_bits: 0,
                        wide_lane8: 0,
                    });
                }
            }
        }
        let mut bind_coefs: Vec<BindCoef> = Vec::new();
        let mut bind_terms: Vec<CoefTerm> = Vec::new();
        for &(slot, form_index) in patches.iter() {
            let Some(form) = forms.get(form_index as usize) else { continue };
            let form_terms = form.terms();
            let mut inline_terms = [CoefTerm { slot: 0, k: 0.0 }; AFFINE_INLINE_TERMS];
            let inline_len = form_terms.len().min(AFFINE_INLINE_TERMS);
            inline_terms[..inline_len].copy_from_slice(&form_terms[..inline_len]);
            let extra_start = if form_terms.len() > AFFINE_INLINE_TERMS {
                let start = u16::try_from(bind_terms.len()).ok()?;
                bind_terms.extend_from_slice(&form_terms[AFFINE_INLINE_TERMS..]);
                start
            } else {
                0
            };
            bind_coefs.push(BindCoef {
                dst: slot,
                bias: form.bias,
                extra_start,
                len: form_terms.len() as u8,
                terms: inline_terms,
            });
        }
        Some(Self {
            steps: core::mem::take(steps),
            coefs,
            patches,
            written,
            affine_rows,
            affine_long_rows,
            norm_groups,
            affine_terms,
            pure_affine,
            bind_coefs,
            bind_terms,
            inst_slots,
            wide_lane_valid: false,
            uniform_lane: 0,
            cache_valid: false,
        })
    }

    /// Emits `arena[idx]` into plan registers starting at `reg`.
    fn emit(
        arena: &[Value],
        idx: u32,
        reg: u8,
        steps: &mut Vec<Step>,
        builder: &mut Builder<'_>,
    ) -> Option<()> {
        match arena.get(idx as usize)? {
            Value::Poly(poly) => {
                let bias = builder.push(poly.bias);
                let mut terms = poly.terms.iter();
                match terms.next() {
                    Some(term) if term.b == NO_SLOT => {
                        let k = builder.push(term.k);
                        steps.push(Step::StartLin { dst: reg, slot: term.a, k, bias });
                    }
                    Some(term) => {
                        let coef = builder.push(term.k);
                        steps.push(Step::Start { dst: reg, coef: bias });
                        steps.push(Step::Bil { dst: reg, a: term.a, b: term.b, coef });
                    }
                    None => steps.push(Step::Start { dst: reg, coef: bias }),
                }
                for term in terms {
                    let coef = builder.push(term.k);
                    if term.b == NO_SLOT {
                        steps.push(Step::Lin { dst: reg, slot: term.a, coef });
                    } else {
                        steps.push(Step::Bil { dst: reg, a: term.a, b: term.b, coef });
                    }
                }
                Some(())
            }
            Value::Norm { src, .. } => {
                for (lane, source) in src.iter().enumerate() {
                    Self::emit(arena, *source, reg + lane as u8, steps, builder)?;
                }
                steps.push(Step::Norm { dst: reg, src: reg });
                Some(())
            }
        }
    }

    /// Evaluates every per-instance coefficient for one batch. `inputs` already holds each
    /// lane's `divisor > 0` values, so a batch may span several instances and still fold.
    #[inline(never)]
    pub fn bind_lanes(&mut self, inputs: &[Lane16; MAX_ATTRIB_SLOTS]) {
        if self.patches.is_empty() {
            return;
        }
        let input_mask = MAX_ATTRIB_SLOTS - 1;
        let mut uniform = true;
        let mut cache_hit = self.cache_valid;
        let mut lane8_match = self.wide_lane_valid;
        for entry in self.inst_slots.iter_mut() {
            let value = &inputs[usize::from(entry.slot) & input_mask];
            let bits = lane4_lane0_bits(value.0[0]);
            if !uniform_bits(value, bits) {
                uniform = false;
                break;
            }
            if entry.last_bits != bits {
                entry.last_bits = bits;
                cache_hit = false;
            }
            if entry.wide_lane8 != bits {
                lane8_match = false;
            }
        }
        if uniform {
            if cache_hit {
                return;
            }
            if lane8_match {
                if self.pure_affine && self.affine_long_rows.is_empty() {
                    self.uniform_lane = 8;
                } else {
                    self.broadcast_lanes_from_lane8();
                }
            } else {
                self.bind_lanes_uniform(inputs);
            }
            self.cache_valid = true;
            return;
        }
        self.cache_valid = false;
        self.bind_lanes_wide(inputs);
    }

    /// Evaluates a uniform batch's coefficients once, splatting each into all 16 lanes.
    #[inline(never)]
    fn bind_lanes_uniform(&mut self, inputs: &[Lane16; MAX_ATTRIB_SLOTS]) {
        let Self { coefs, bind_coefs, bind_terms, uniform_lane, wide_lane_valid, .. } = self;
        *uniform_lane = 0;
        *wide_lane_valid = false;
        for coef in bind_coefs.iter() {
            let value = eval_uniform_coef(coef, bind_terms, inputs);
            if let Some(dst) = coefs.get_mut(coef.dst as usize) {
                *dst = Lane16::splat_f32(value);
            }
        }
    }

    /// Rewrites every patched coefficient as a splat of lane 8 of the last wide bind.
    #[inline(never)]
    fn broadcast_lanes_from_lane8(&mut self) {
        let Self { coefs, bind_coefs, uniform_lane, wide_lane_valid, .. } = self;
        *uniform_lane = 0;
        *wide_lane_valid = false;
        for coef in bind_coefs.iter() {
            let value = match coefs.get(coef.dst as usize) {
                Some(src) => lane4_lane0_f32(src.0[2]),
                None => continue,
            };
            if let Some(dst) = coefs.get_mut(coef.dst as usize) {
                *dst = Lane16::splat_f32(value);
            }
        }
    }

    /// Evaluates every coefficient 16-wide, for a batch spanning more than one instance.
    #[inline(never)]
    fn bind_lanes_wide(&mut self, inputs: &[Lane16; MAX_ATTRIB_SLOTS]) {
        let input_mask = MAX_ATTRIB_SLOTS - 1;
        for entry in self.inst_slots.iter_mut() {
            let value = &inputs[usize::from(entry.slot) & input_mask];
            entry.wide_lane8 = lane4_lane0_bits(value.0[2]);
        }
        self.uniform_lane = u8::MAX;
        self.wide_lane_valid = true;
        let Self { coefs, bind_coefs, bind_terms, .. } = self;
        for coef in bind_coefs.iter() {
            let len = usize::from(coef.len);
            let t = &coef.terms;
            // Builder only patches non-constant forms, so len is at least one.
            let mut value = wide_term(&t[0], inputs, Lane16::splat_f32(coef.bias));
            if len > 1 {
                value = wide_term(&t[1], inputs, value);
                if len > 2 {
                    value = wide_term(&t[2], inputs, value);
                    if len > 3 {
                        value = wide_term(&t[3], inputs, value);
                    }
                }
                if len > AFFINE_INLINE_TERMS {
                    let start = usize::from(coef.extra_start);
                    let count = len - AFFINE_INLINE_TERMS;
                    if let Some(terms) = bind_terms.get(start..start.saturating_add(count)) {
                        for term in terms {
                            value = wide_term(term, inputs, value);
                        }
                    }
                }
            }
            if let Some(dst) = coefs.get_mut(coef.dst as usize) {
                *dst = value;
            }
        }
    }

    /// True when a coefficient reads a `divisor > 0` attribute, so every batch must bind first.
    pub fn uses_instance_attributes(&self) -> bool {
        !self.patches.is_empty()
    }

    /// Number of 16-wide steps, for tests and cost reporting.
    pub fn step_count(&self) -> usize {
        self.steps.len()
    }

    /// Coefficients `bind_lanes` recomputes per batch, for tests and cost reporting.
    pub fn bound_coefficient_count(&self) -> usize {
        self.patches.len()
    }

    /// Evaluates the plan for one batch of 16 vertices.
    pub fn exec_16(&self, inputs: &[Lane16; MAX_ATTRIB_SLOTS], outputs: &mut [Lane16]) {
        // Only the slots the plan never writes need clearing; the rest are overwritten below.
        let len = outputs.len();
        let mut low = !(self.written as u64);
        if len < 64 {
            low &= (1u64 << len) - 1;
        }
        while low != 0 {
            let slot = low.trailing_zeros() as usize;
            if let Some(out) = outputs.get_mut(slot) {
                *out = Lane16::zero();
            }
            low &= low - 1;
        }
        if len > 64 {
            self.clear_unwritten_tail(outputs, len);
        }
        // Every step that reads a coefficient pushes one, so an empty pool means no steps.
        if self.coefs.is_empty() {
            return;
        }
        if self.pure_affine {
            let last_input = MAX_ATTRIB_SLOTS - 1;
            let last_coef = self.coefs.len() - 1;
            if self.uniform_lane == u8::MAX {
                self.exec_affine_rows_wide(inputs, outputs, last_input, last_coef);
            } else {
                let quad = if self.uniform_lane == 8 { 2 } else { 0 };
                self.exec_affine_rows_uniform(inputs, outputs, last_input, last_coef, quad);
            }
            if !self.affine_long_rows.is_empty() {
                self.exec_affine_long(inputs, outputs);
            }
            if !self.norm_groups.is_empty() {
                self.exec_norm_groups(outputs);
            }
            return;
        }
        self.exec_16_general(inputs, outputs);
    }

    /// Clears unwritten output slots from 64 through `len`; cold for short output files.
    #[inline(never)]
    fn clear_unwritten_tail(&self, outputs: &mut [Lane16], len: usize) {
        let mut high = !((self.written >> 64) as u64);
        if len < 128 {
            high &= (1u64 << (len - 64)) - 1;
        }
        while high != 0 {
            let slot = 64 + high.trailing_zeros() as usize;
            if let Some(out) = outputs.get_mut(slot) {
                *out = Lane16::zero();
            }
            high &= high - 1;
        }
        for slot in 128..len {
            if let Some(out) = outputs.get_mut(slot) {
                *out = Lane16::zero();
            }
        }
    }

    /// Evaluates flat affine rows reading each uniform coefficient from one lane.
    #[inline(always)]
    fn exec_affine_rows_uniform(
        &self,
        inputs: &[Lane16; MAX_ATTRIB_SLOTS],
        outputs: &mut [Lane16],
        last_input: usize,
        last_coef: usize,
        quad: usize,
    ) {
        for row in self.affine_rows.iter() {
            let bias = &self.coefs[usize::from(row.bias).min(last_coef)];
            let mut acc = Lane16::splat_f32(lane4_lane0_f32(if quad == 2 {
                bias.0[2]
            } else {
                bias.0[0]
            }));
            let count = usize::from(row.len);
            if count > 0 {
                acc = affine_term_uniform(
                    &self.coefs,
                    inputs,
                    &row.terms[0],
                    acc,
                    last_input,
                    last_coef,
                    quad,
                );
            }
            if count > 1 {
                acc = affine_term_uniform(
                    &self.coefs,
                    inputs,
                    &row.terms[1],
                    acc,
                    last_input,
                    last_coef,
                    quad,
                );
            }
            if count > 2 {
                acc = affine_term_uniform(
                    &self.coefs,
                    inputs,
                    &row.terms[2],
                    acc,
                    last_input,
                    last_coef,
                    quad,
                );
            }
            if count > 3 {
                acc = affine_term_uniform(
                    &self.coefs,
                    inputs,
                    &row.terms[3],
                    acc,
                    last_input,
                    last_coef,
                    quad,
                );
            }
            if let Some(out) = outputs.get_mut(usize::from(row.out_slot)) {
                *out = acc;
            }
        }
    }

    /// Evaluates flat affine rows with a full 16-lane coefficient per term.
    #[inline(always)]
    fn exec_affine_rows_wide(
        &self,
        inputs: &[Lane16; MAX_ATTRIB_SLOTS],
        outputs: &mut [Lane16],
        last_input: usize,
        last_coef: usize,
    ) {
        for row in self.affine_rows.iter() {
            let mut acc = self.coefs[usize::from(row.bias).min(last_coef)];
            let count = usize::from(row.len);
            if count > 0 {
                acc = affine_term_wide(
                    &self.coefs,
                    inputs,
                    &row.terms[0],
                    acc,
                    last_input,
                    last_coef,
                );
            }
            if count > 1 {
                acc = affine_term_wide(
                    &self.coefs,
                    inputs,
                    &row.terms[1],
                    acc,
                    last_input,
                    last_coef,
                );
            }
            if count > 2 {
                acc = affine_term_wide(
                    &self.coefs,
                    inputs,
                    &row.terms[2],
                    acc,
                    last_input,
                    last_coef,
                );
            }
            if count > 3 {
                acc = affine_term_wide(
                    &self.coefs,
                    inputs,
                    &row.terms[3],
                    acc,
                    last_input,
                    last_coef,
                );
            }
            if let Some(out) = outputs.get_mut(usize::from(row.out_slot)) {
                *out = acc;
            }
        }
    }

    /// Normalizes each stored `normalize(vec3)` group in place, one quad at a time.
    #[inline(never)]
    fn exec_norm_groups(&self, outputs: &mut [Lane16]) {
        for group in self.norm_groups.iter() {
            let [slot0, slot1, slot2] = group.slots;
            for quad in 0..4usize {
                let (Some(x), Some(y), Some(z)) = (
                    outputs.get(usize::from(slot0)).map(|out| out.0[quad]),
                    outputs.get(usize::from(slot1)).map(|out| out.0[quad]),
                    outputs.get(usize::from(slot2)).map(|out| out.0[quad]),
                ) else {
                    continue;
                };
                let length = x.mul(x).add(y.mul(y)).add(z.mul(z));
                let inv = length.max(Lane4::splat_f32(1e-8)).rsqrt();
                if let Some(out) = outputs.get_mut(usize::from(slot0)) {
                    out.0[quad] = x.mul(inv);
                }
                if let Some(out) = outputs.get_mut(usize::from(slot1)) {
                    out.0[quad] = y.mul(inv);
                }
                if let Some(out) = outputs.get_mut(usize::from(slot2)) {
                    out.0[quad] = z.mul(inv);
                }
            }
        }
    }

    /// Evaluates pure-affine rows with more than four terms, one quad at a time.
    #[inline(never)]
    fn exec_affine_long(&self, inputs: &[Lane16; MAX_ATTRIB_SLOTS], outputs: &mut [Lane16]) {
        if self.coefs.is_empty() {
            return;
        }
        for row in self.affine_long_rows.iter() {
            for quad in 0..4usize {
                self.exec_affine_long_quad(row, quad, inputs, outputs);
            }
        }
    }

    /// Evaluates one quad of one long affine row.
    #[inline(never)]
    fn exec_affine_long_quad(
        &self,
        row: &AffineRow,
        quad: usize,
        inputs: &[Lane16; MAX_ATTRIB_SLOTS],
        outputs: &mut [Lane16],
    ) {
        if self.coefs.is_empty() {
            return;
        }
        let last_input = MAX_ATTRIB_SLOTS - 1;
        let last_coef = self.coefs.len() - 1;
        let start = usize::from(row.terms_start);
        let count = usize::from(row.len);
        let terms = self.affine_terms.get(start..start.saturating_add(count)).unwrap_or(&[]);
        let bias = &self.coefs[usize::from(row.bias).min(last_coef)];
        let Some(out) = outputs.get_mut(usize::from(row.out_slot)) else {
            return;
        };
        let mut acc = lane16_quad(bias, quad);
        for term in terms.iter() {
            let input = lane16_quad(&inputs[usize::from(term.slot) & last_input], quad);
            let coef = lane16_quad(&self.coefs[usize::from(term.coef).min(last_coef)], quad);
            acc = input.mul_add(coef, acc);
        }
        set_lane16_quad(out, quad, acc);
    }

    /// Evaluates the plan step by step, for bilinear or normalize stages.
    #[inline(never)]
    fn exec_16_general(&self, inputs: &[Lane16; MAX_ATTRIB_SLOTS], outputs: &mut [Lane16]) {
        let mut regs = [Lane16::zero(); PLAN_REGS];
        let last_input = MAX_ATTRIB_SLOTS - 1;
        let last_coef = self.coefs.len() - 1;
        let last_reg = PLAN_REGS - 1;
        let norm_base = PLAN_REGS - 3;
        for step in self.steps.iter() {
            match *step {
                Step::Start { dst, coef } => {
                    regs[(dst as usize).min(last_reg)] =
                        self.coefs[(coef as usize).min(last_coef)];
                }
                Step::StartLin { dst, slot, k, bias } => {
                    let value = inputs[usize::from(slot).min(last_input)];
                    let k = self.coefs[(k as usize).min(last_coef)];
                    let bias = self.coefs[(bias as usize).min(last_coef)];
                    regs[(dst as usize).min(last_reg)] = value.mul_add(k, bias);
                }
                Step::Lin { dst, slot, coef } => {
                    let value = inputs[usize::from(slot).min(last_input)];
                    let k = self.coefs[(coef as usize).min(last_coef)];
                    let dst = (dst as usize).min(last_reg);
                    regs[dst] = value.mul_add(k, regs[dst]);
                }
                Step::Bil { dst, a, b, coef } => {
                    let (x, y) = (
                        inputs[usize::from(a).min(last_input)],
                        inputs[usize::from(b).min(last_input)],
                    );
                    let k = self.coefs[(coef as usize).min(last_coef)];
                    let dst = (dst as usize).min(last_reg);
                    regs[dst] = x.mul(y).mul_add(k, regs[dst]);
                }
                Step::Norm { dst, src } => {
                    let (d, s) = ((dst as usize).min(norm_base), (src as usize).min(norm_base));
                    // Read all three before writing, so `dst == src` normalizes in place.
                    let (x, y, z) = (regs[s], regs[s + 1], regs[s + 2]);
                    let length = x.mul(x).add(y.mul(y)).add(z.mul(z));
                    let inv = length.max(Lane16::splat_f32(1e-8)).rsqrt();
                    regs[d] = x.mul(inv);
                    regs[d + 1] = y.mul(inv);
                    regs[d + 2] = z.mul(inv);
                }
                Step::Store { slot, src } => {
                    if let Some(out) = outputs.get_mut(slot as usize) {
                        *out = regs[(src as usize).min(last_reg)];
                    }
                }
            }
        }
    }
}

/// Symbolic execution of one stage over an arena of immutable values.
struct Eval<'a> {
    arena: &'a mut Vec<Value>,
    /// Register file: an arena index per register, or `None` before its first write.
    regs: &'a mut Vec<Option<u32>>,
    const_pool: &'a [u32],
    /// Attribute slots whose `divisor > 0` value is constant across one instance.
    inst_attr_mask: u64,
}

impl Eval<'_> {
    fn push(&mut self, value: Value) -> u32 {
        self.arena.push(value);
        (self.arena.len() - 1) as u32
    }

    fn set(&mut self, reg: u16, value: u32) {
        if let Some(slot) = self.regs.get_mut(reg as usize) {
            *slot = Some(value);
        }
    }

    fn get(&self, reg: u16) -> Option<u32> {
        self.regs.get(reg as usize).copied().flatten()
    }

    fn value(&self, reg: u16) -> Option<&Value> {
        self.arena.get(self.get(reg)? as usize)
    }

    fn poly(&self, reg: u16) -> Option<&Poly> {
        match self.value(reg)? {
            Value::Poly(poly) => Some(poly),
            Value::Norm { .. } => None,
        }
    }

    /// The folded coefficient of `reg`, when it reads no per-vertex attribute.
    fn constant(&self, reg: u16) -> Option<u32> {
        self.poly(reg).filter(|poly| poly.terms.is_empty()).map(|poly| poly.bias)
    }

    /// The value of `reg` when it reads neither a per-vertex nor a per-instance attribute.
    fn const_value(&self, reg: u16, coefs: &CoefPool) -> Option<f32> {
        coefs.const_value(self.constant(reg)?)
    }

    fn run(
        &mut self,
        ops: &[Op],
        stores: &mut Vec<(u16, u32)>,
        coefs: &mut CoefPool,
    ) -> Option<()> {
        for &op in ops {
            match op {
                Op::StoreOutput { slot, src } => stores.push((slot, self.get(src)?)),
                Op::VecStoreOutput { src, slot, count } => {
                    for lane in 0..u16::from(count) {
                        stores.push((slot.wrapping_add(lane), self.get(src.wrapping_add(lane))?));
                    }
                }
                _ => self.exec(op, coefs)?,
            }
        }
        Some(())
    }

    #[inline(never)]
    fn exec(&mut self, op: Op, coefs: &mut CoefPool) -> Option<()> {
        match op {
            // The packed interpreter's uniform marker is a no-op on the wide stream.
            Op::UniformSpan { .. } => {}
            Op::Mov { dst, src } => {
                let value = self.get(src)?;
                self.set(dst, value);
            }
            Op::VecMov { count, dst, src } => {
                for lane in 0..u16::from(count) {
                    let value = self.get(src + lane)?;
                    self.set(dst + lane, value);
                }
            }
            Op::LoadInput { dst, slot } => self.load_input(dst, slot, coefs)?,
            Op::VecLoadInput { dst, slot, count } => {
                for lane in 0..u16::from(count) {
                    self.load_input(dst + lane, slot + lane, coefs)?;
                }
            }
            Op::LoadConst { dst, idx } => {
                let bits = *self.const_pool.get(idx as usize)?;
                let value = self.push(Value::Poly(constant_poly(coefs, f32::from_bits(bits))));
                self.set(dst, value);
            }
            Op::Add { dst, a, b } => self.binary(dst, a, b, poly_add, coefs)?,
            Op::Sub { dst, a, b } => self.binary(dst, a, b, poly_sub, coefs)?,
            Op::Mul { dst, a, b } => self.binary(dst, a, b, poly_mul, coefs)?,
            Op::MulAdd { dst, a, b, c } => {
                let value = poly_mul_add(coefs, self.poly(a)?, self.poly(b)?, self.poly(c)?)?;
                let idx = self.push(Value::Poly(value));
                self.set(dst, idx);
            }
            Op::Neg { dst, src } => {
                let value = poly_neg(coefs, self.poly(src)?);
                let idx = self.push(Value::Poly(value));
                self.set(dst, idx);
            }
            Op::Div { dst, a, b } => {
                let value = self.const_value(a, coefs)? / self.const_value(b, coefs)?;
                let idx = self.push(Value::Poly(constant_poly(coefs, value)));
                self.set(dst, idx);
            }
            Op::Dot3 { dst, a, b } => {
                let mut acc = poly_mul(coefs, self.poly(a)?, self.poly(b)?)?;
                for lane in 1..3 {
                    let product = poly_mul(coefs, self.poly(a + lane)?, self.poly(b + lane)?)?;
                    acc = poly_add(coefs, &acc, &product)?;
                }
                let idx = self.push(Value::Poly(acc));
                self.set(dst, idx);
            }
            Op::Norm3 { dst, src } => {
                let mut sources = [0u32; 3];
                for (lane, slot) in sources.iter_mut().enumerate() {
                    // A normalize of a normalize has no affine form; the VM keeps it.
                    self.poly(src + lane as u16)?;
                    *slot = self.get(src + lane as u16)?;
                }
                for comp in 0..3u8 {
                    let idx = self.push(Value::Norm { src: sources, comp });
                    self.set(dst + u16::from(comp), idx);
                }
            }
            Op::VecBin { op, count, dst, a, b } => {
                for lane in 0..u16::from(count) {
                    self.vec_binary(op, dst + lane, a + lane, b + lane, coefs)?;
                }
            }
            Op::VecBinS { op, count, dst, a, s } => {
                for lane in 0..u16::from(count) {
                    self.vec_binary(op, dst + lane, a + lane, s, coefs)?;
                }
            }
            Op::VecUn { op, count, dst, src } => {
                for lane in 0..u16::from(count) {
                    let value = self.unary(op, src + lane, coefs)?;
                    self.set(dst + lane, value);
                }
            }
            Op::VecFmaddS { count, dst, a, s, c } => {
                for lane in 0..u16::from(count) {
                    let value =
                        poly_mul_add(coefs, self.poly(a + lane)?, self.poly(s)?, self.poly(c + lane)?)?;
                    let idx = self.push(Value::Poly(value));
                    self.set(dst + lane, idx);
                }
            }
            Op::VecFmadd { count, dst, a, b, c } => {
                for lane in 0..u16::from(count) {
                    let value = poly_mul_add(
                        coefs,
                        self.poly(a + lane)?,
                        self.poly(b + lane)?,
                        self.poly(c + lane)?,
                    )?;
                    let idx = self.push(Value::Poly(value));
                    self.set(dst + lane, idx);
                }
            }
            Op::VecFmsubS { count, dst, a, s, c } => {
                for lane in 0..u16::from(count) {
                    let product = poly_mul(coefs, self.poly(a + lane)?, self.poly(s)?)?;
                    let value = poly_sub(coefs, &product, self.poly(c + lane)?)?;
                    let idx = self.push(Value::Poly(value));
                    self.set(dst + lane, idx);
                }
            }
            Op::VecClampS { dst, src, lo, hi, count } => {
                let (lo, hi) = (self.const_value(lo, coefs)?, self.const_value(hi, coefs)?);
                for lane in 0..u16::from(count) {
                    let value = self.const_value(src + lane, coefs)?.max(lo).min(hi);
                    let idx = self.push(Value::Poly(constant_poly(coefs, value)));
                    self.set(dst + lane, idx);
                }
            }
            Op::VecMixS { dst, a, b, t, count } => {
                let t = self.const_value(t, coefs)?;
                for lane in 0..u16::from(count) {
                    let (av, bv) =
                        (self.const_value(a + lane, coefs)?, self.const_value(b + lane, coefs)?);
                    let base = Lane16::splat_f32(av);
                    let value = Lane16::splat_f32(bv).sub(base).mul_add(Lane16::splat_f32(t), base);
                    let idx =
                        self.push(Value::Poly(constant_poly(coefs, value.to_array()[0])));
                    self.set(dst + lane, idx);
                }
            }
            _ => return None,
        }
        Some(())
    }

    fn load_input(&mut self, dst: u16, slot: u16, coefs: &mut CoefPool) -> Option<()> {
        // A slot past the attribute file reads zero in the VM; a plan bails instead, because
        // such a stage is a reflection mismatch rather than a shape worth folding.
        if usize::from(slot) >= MAX_ATTRIB_SLOTS {
            return None;
        }
        // A `divisor > 0` attribute is constant across one instance, so it folds into the
        // coefficients `bind_instance` evaluates instead of becoming a polynomial monomial.
        let value = if self.inst_attr_mask & (1u64 << slot) != 0 {
            Poly { bias: coefs.symbol(slot), terms: Vec::new() }
        } else {
            let k = coefs.constant(1.0);
            Poly { bias: 0, terms: vec![Term { a: slot, b: NO_SLOT, k }] }
        };
        let idx = self.push(Value::Poly(value));
        self.set(dst, idx);
        Some(())
    }

    fn binary(
        &mut self,
        dst: u16,
        a: u16,
        b: u16,
        f: fn(&mut CoefPool, &Poly, &Poly) -> Option<Poly>,
        coefs: &mut CoefPool,
    ) -> Option<()> {
        let value = f(coefs, self.poly(a)?, self.poly(b)?)?;
        let idx = self.push(Value::Poly(value));
        self.set(dst, idx);
        Some(())
    }

    /// One lane of `VecBin`/`VecBinS`; the packed ops share `bin_apply`'s operand order.
    fn vec_binary(
        &mut self,
        op: VecBinOp,
        dst: u16,
        a: u16,
        b: u16,
        coefs: &mut CoefPool,
    ) -> Option<()> {
        match op {
            VecBinOp::Add => self.binary(dst, a, b, poly_add, coefs),
            VecBinOp::Sub => self.binary(dst, a, b, poly_sub, coefs),
            VecBinOp::Mul => self.binary(dst, a, b, poly_mul, coefs),
            // `SubR` applies the shared scalar first: `s - x` packs with `a` as `x`.
            VecBinOp::SubR => self.binary(dst, b, a, poly_sub, coefs),
            VecBinOp::Div | VecBinOp::DivR => {
                let (x, y) = if op == VecBinOp::Div {
                    (self.const_value(a, coefs)?, self.const_value(b, coefs)?)
                } else {
                    (self.const_value(b, coefs)?, self.const_value(a, coefs)?)
                };
                let idx = self.push(Value::Poly(constant_poly(coefs, x / y)));
                self.set(dst, idx);
                Some(())
            }
            VecBinOp::Min | VecBinOp::Max => {
                let (x, y) = (self.const_value(a, coefs)?, self.const_value(b, coefs)?);
                let (x, y) = (Lane16::splat_f32(x), Lane16::splat_f32(y));
                let value = if op == VecBinOp::Min { x.min(y) } else { x.max(y) };
                let idx = self.push(Value::Poly(constant_poly(coefs, value.to_array()[0])));
                self.set(dst, idx);
                Some(())
            }
            VecBinOp::Step | VecBinOp::StepR => {
                let a = Lane16::splat_f32(self.const_value(a, coefs)?);
                let b = Lane16::splat_f32(self.const_value(b, coefs)?);
                // `Step` is `x >= edge` with the operands named `(edge, x)`; `StepR` reverses.
                let value = if op == VecBinOp::Step { b.ge(a) } else { a.ge(b) };
                let idx = self.push(Value::Poly(constant_poly(coefs, value.to_array()[0])));
                self.set(dst, idx);
                Some(())
            }
        }
    }

    /// One lane of `VecUn`. Only `Neg` preserves an attribute dependency; the rest fold.
    fn unary(&mut self, op: VecUnOp, src: u16, coefs: &mut CoefPool) -> Option<u32> {
        if op == VecUnOp::Neg {
            let value = poly_neg(coefs, self.poly(src)?);
            return Some(self.push(Value::Poly(value)));
        }
        let x = Lane16::splat_f32(self.const_value(src, coefs)?);
        let value = match op {
            VecUnOp::Abs => x.abs(),
            VecUnOp::Sqrt => x.sqrt(),
            VecUnOp::Floor => x.floor(),
            VecUnOp::Fract => x.fract(),
            VecUnOp::Exp => x.exp(),
            VecUnOp::Exp2 => x.exp2(),
            VecUnOp::Sin => x.sin(),
            VecUnOp::Cos => x.cos(),
            VecUnOp::Neg => unreachable!("negated above"),
        };
        Some(self.push(Value::Poly(constant_poly(coefs, value.to_array()[0]))))
    }
}

/// Adds two terms into `terms`, merging a monomial both sides carry.
fn merge(coefs: &mut CoefPool, terms: &mut Vec<Term>, term: Term) -> Option<()> {
    if let Some(existing) = terms.iter_mut().find(|t| t.a == term.a && t.b == term.b) {
        existing.k = coefs.add(existing.k, term.k)?;
        return Some(());
    }
    if term.b != NO_SLOT {
        // Count with an early exit so the loop stays scalar instead of vectorizing a filter.
        let mut bilinear = 0usize;
        for existing in terms.iter() {
            if existing.b != NO_SLOT {
                bilinear += 1;
                if bilinear >= MAX_BILINEAR_TERMS {
                    return None;
                }
            }
        }
    }
    if terms.len() >= MAX_TERMS {
        return None;
    }
    terms.push(term);
    Some(())
}

fn poly_add(coefs: &mut CoefPool, a: &Poly, b: &Poly) -> Option<Poly> {
    let bias = coefs.add(a.bias, b.bias)?;
    let mut out = Poly { bias, terms: a.terms.clone() };
    for term in &b.terms {
        merge(coefs, &mut out.terms, *term)?;
    }
    Some(out)
}

fn poly_sub(coefs: &mut CoefPool, a: &Poly, b: &Poly) -> Option<Poly> {
    let negated = poly_neg(coefs, b);
    poly_add(coefs, a, &negated)
}

fn poly_neg(coefs: &mut CoefPool, a: &Poly) -> Poly {
    Poly {
        bias: coefs.neg(a.bias),
        terms: a.terms.iter().map(|t| Term { k: coefs.neg(t.k), ..*t }).collect(),
    }
}

fn poly_mul(coefs: &mut CoefPool, a: &Poly, b: &Poly) -> Option<Poly> {
    let mut out = Poly { bias: coefs.mul(a.bias, b.bias)?, terms: Vec::new() };
    for term in &a.terms {
        let k = coefs.mul(term.k, b.bias)?;
        merge(coefs, &mut out.terms, Term { k, ..*term })?;
    }
    for term in &b.terms {
        let k = coefs.mul(term.k, a.bias)?;
        merge(coefs, &mut out.terms, Term { k, ..*term })?;
    }
    for left in &a.terms {
        for right in &b.terms {
            // Only a linear-times-linear product stays within degree two.
            if left.b != NO_SLOT || right.b != NO_SLOT {
                return None;
            }
            let (lo, hi) =
                if left.a <= right.a { (left.a, right.a) } else { (right.a, left.a) };
            let k = coefs.mul(left.k, right.k)?;
            merge(coefs, &mut out.terms, Term { a: lo, b: hi, k })?;
        }
    }
    Some(out)
}

fn poly_mul_add(coefs: &mut CoefPool, a: &Poly, b: &Poly, c: &Poly) -> Option<Poly> {
    // A uniform-only product keeps the VM's single rounding; a per-instance bias is not a
    // uniform value, so it takes the general path below.
    if a.terms.is_empty() && b.terms.is_empty() && c.terms.is_empty() {
        let folded = (coefs.const_value(a.bias), coefs.const_value(b.bias), coefs.const_value(c.bias));
        if let (Some(av), Some(bv), Some(cv)) = folded {
            return Some(constant_poly(coefs, av.mul_add(bv, cv)));
        }
    }
    let product = poly_mul(coefs, a, b)?;
    poly_add(coefs, &product, c)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::math::Lane16;
    use crate::shader::compile_and_link;
    use crate::shader::ir::{vert_out, GlApi, NullSampler, MAX_VARYING_SLOTS};
    use crate::shader::vm::{ShaderVm, VertexBuiltins};

    const FS: &str = r#"
        precision mediump float;
        varying vec2 v_uv;
        void main() { gl_FragColor = vec4(v_uv, 0.0, 1.0); }
    "#;

    const FS_CHAIN: &str = r#"
        precision mediump float;
        varying vec3 v_normal;
        varying vec2 v_uv;
        void main() { gl_FragColor = vec4(normalize(v_normal), v_uv.x); }
    "#;

    const FS_SCALED: &str = r#"
        precision mediump float;
        varying vec2 v_scaled;
        void main() { gl_FragColor = vec4(v_scaled, 0.0, 1.0); }
    "#;

    const FS_PLAIN: &str = r#"
        precision mediump float;
        uniform vec4 u_tint;
        void main() { gl_FragColor = u_tint; }
    "#;

    fn program_with(
        vs: &str,
        fs: &str,
        attribs: &[(&str, u32)],
    ) -> crate::shader::CompiledProgram {
        let bound: Vec<(String, u32)> =
            attribs.iter().map(|(name, loc)| ((*name).to_string(), *loc)).collect();
        compile_and_link(vs, fs, GlApi::WebGl1, &bound).expect("compile_and_link")
    }

    fn program(vs: &str, attribs: &[(&str, u32)]) -> crate::shader::CompiledProgram {
        program_with(vs, FS, attribs)
    }

    /// Runs both stages on the same attribute lanes and compares every output slot.
    fn compare(prog: &crate::shader::CompiledProgram, uniforms: &[f32], inputs: &[Lane16; 64]) {
        compare_with_mask(prog, uniforms, 0, inputs);
    }

    /// Same as `compare`, binding `instance_mask`'s slots as one instance's constants.
    fn compare_with_mask(
        prog: &crate::shader::CompiledProgram,
        uniforms: &[f32],
        instance_mask: u64,
        inputs: &[Lane16; 64],
    ) {
        let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
        let mut vm = ShaderVm::new();
        vm.init_draw(&prog.vs, uniforms, &NullSampler);
        let mut expected = vec![Lane16::zero(); slots];
        let builtins =
            VertexBuiltins { vertex_id: Lane16::zero(), instance_id: Lane16::zero() };
        vm.exec_vertex(&prog.vs, uniforms, &NullSampler, &builtins, inputs, &mut expected);

        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let mut plan = kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), uniforms, instance_mask)
            .expect("plan");
        // A per-instance coefficient binds from the lanes the instance attributes hold.
        plan.bind_lanes(inputs);
        // A stale value in a slot the plan never writes must not survive a batch.
        let mut actual = vec![Lane16::splat_f32(7.0); slots];
        plan.exec_16(inputs, &mut actual);

        for (slot, (want, got)) in expected.iter().zip(&actual).enumerate() {
            let (want, got) = (want.to_array(), got.to_array());
            for lane in 0..16 {
                let delta = (want[lane] - got[lane]).abs();
                assert!(
                    delta <= 1e-5 * want[lane].abs().max(1.0),
                    "slot {slot} lane {lane}: {} vs {}",
                    want[lane],
                    got[lane]
                );
            }
        }
    }

    /// Attribute lanes for one batch: distinct positions, normals and uvs per lane.
    fn inputs() -> [Lane16; 64] {
        let mut inputs = [Lane16::zero(); 64];
        for (slot, input) in inputs.iter_mut().enumerate().take(12) {
            let values: [f32; 16] = core::array::from_fn(|lane| {
                (lane as f32) * 0.11 + (slot as f32) * 0.37 - 1.5
            });
            *input = Lane16::from_array(values);
        }
        inputs
    }

    /// `inputs()` with every slot in `instance_mask` held constant across the batch, as a
    /// `divisor > 0` attribute is for one instance.
    fn instanced_inputs(instance_mask: u64) -> [Lane16; 64] {
        let mut lanes = inputs();
        for (slot, input) in lanes.iter_mut().enumerate() {
            if instance_mask & (1u64 << slot) != 0 {
                *input = Lane16::splat_f32(slot as f32 * 0.37 - 1.5);
            }
        }
        lanes
    }

    fn uniform_array(prog: &crate::shader::CompiledProgram, values: &[(&str, &[f32])]) -> Vec<f32> {
        let mut uniforms = vec![0.0f32; prog.vs_uniform_f32s as usize];
        for (name, matrix) in values {
            let found = prog.uniforms.iter().find(|u| u.name == *name).expect("uniform");
            let offset = found.vs_offset.expect("vs offset") as usize;
            uniforms[offset..offset + matrix.len()].copy_from_slice(matrix);
        }
        uniforms
    }

    fn identity() -> [f32; 16] {
        let mut m = [0.0f32; 16];
        for (index, slot) in m.iter_mut().enumerate() {
            *slot = f32::from(index % 5 == 0);
        }
        m
    }

    fn rotation() -> [f32; 16] {
        let (sin, cos) = 0.6f32.sin_cos();
        let mut m = identity();
        m[5] = cos;
        m[6] = sin;
        m[9] = -sin;
        m[10] = cos;
        m[12] = 1.25;
        m[13] = -0.5;
        m[14] = 2.75;
        m
    }

    const CHAIN_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute vec3 a_normal;
        attribute vec2 a_uv;
        uniform mat4 u_proj;
        uniform mat4 u_view;
        uniform mat4 u_model;
        uniform mat3 u_normal_mat;
        varying vec3 v_normal;
        varying vec2 v_uv;
        void main() {
            v_normal = normalize(u_normal_mat * a_normal);
            v_uv = a_uv;
            gl_Position = u_proj * (u_view * (u_model * vec4(a_pos, 1.0)));
        }
    "#;

    #[test]
    fn affine_matrix_chain_collapses_to_one_dot_product_per_component() {
        let prog = program_with(
            CHAIN_VS,
            FS_CHAIN,
            &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)],
        );
        let kernel = VsFastKernel::detect(&prog.vs).expect("affine chain matches");
        let uniforms = uniform_array(
            &prog,
            &[
                ("u_proj", &rotation()),
                ("u_view", &rotation()),
                ("u_model", &rotation()),
                ("u_normal_mat", &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            ],
        );
        let plan = kernel.prepare(&uniforms).expect("plan");
        // Four `gl_Position` components, three `v_normal`, two `v_uv`: each is one FMA per
        // attribute plus a start and a store, far below the wide stream's op count.
        assert!(plan.step_count() <= 44, "steps: {}", plan.step_count());
        assert!(kernel.op_count() >= plan.step_count() / 2);
        compare(&prog, &uniforms, &inputs());
    }

    #[test]
    fn affine_chain_tracks_every_uniform_value() {
        let prog = program_with(CHAIN_VS, FS_CHAIN, &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let mut seen = Vec::new();
        for scale in [0.0f32, 1.0, -2.5, 1e-6] {
            let mut model = rotation();
            for slot in model.iter_mut() {
                *slot *= scale;
            }
            let uniforms = uniform_array(
                &prog,
                &[
                    ("u_proj", &rotation()),
                    ("u_view", &identity()),
                    ("u_model", &model),
                    ("u_normal_mat", &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
                ],
            );
            compare(&prog, &uniforms, &inputs());
            seen.push(kernel.prepare(&uniforms).expect("plan").step_count());
        }
        // The shape depends on the op stream, never on a uniform value.
        assert!(seen.windows(2).all(|pair| pair[0] == pair[1]), "steps: {seen:?}");
    }

    const INSTANCED_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute vec2 a_offset;
        attribute vec2 a_uv;
        uniform mat4 u_vp;
        varying vec2 v_uv;
        void main() {
            v_uv = a_uv;
            gl_Position = u_vp * vec4(a_pos.xy + a_offset, a_pos.z, 1.0);
        }
    "#;

    #[test]
    fn per_instance_offset_attribute_is_affine() {
        let prog = program(INSTANCED_VS, &[("a_pos", 0), ("a_offset", 1), ("a_uv", 2)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("instanced offset matches");
        let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
        let plan = kernel.prepare(&uniforms).expect("plan");
        // Two position components per output component: `a_pos` and `a_offset`, no product.
        assert!(plan.step_count() <= 36, "steps: {}", plan.step_count());
        compare(&prog, &uniforms, &inputs());
    }

    const BILINEAR_VS: &str = r#"
        precision highp float;
        attribute vec4 a_pos;
        attribute mat4 a_instance;
        uniform mat4 u_vp;
        varying vec2 v_uv;
        void main() {
            v_uv = a_pos.xy;
            gl_Position = u_vp * a_instance * a_pos;
        }
    "#;

    /// The scalar slots `attribute mat4 a_instance` occupies at location 1.
    const INSTANCE_MATRIX_MASK: u64 = 0xffff << 4;

    #[test]
    fn instance_matrix_attribute_folds_into_per_instance_coefficients() {
        // `u_vp * a_instance * a_pos` multiplies two attribute slots, but `a_instance` is
        // `divisor > 0`, so it is one value per instance: folding it into coefficients bound
        // once per instance leaves no bilinear step at all.
        let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("instance matrix matches");
        let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
        let mut scratch = VsFastScratch::default();
        let plan = kernel
            .prepare_with_scratch(&mut scratch, &uniforms, INSTANCE_MATRIX_MASK)
            .expect("plan");
        assert!(plan.uses_instance_attributes(), "the instance matrix must bind per instance");
        // Four `gl_Position` components over four `a_pos` terms plus a start and a store.
        assert!(plan.step_count() <= 48, "steps: {}", plan.step_count());
        compare_with_mask(&prog, &uniforms, INSTANCE_MATRIX_MASK, &instanced_inputs(INSTANCE_MATRIX_MASK));
    }

    #[test]
    fn unmarked_matrix_attribute_stays_per_vertex() {
        // Negative control: the same stage drawn without `divisor > 0` reads a different
        // matrix per vertex, so nothing may be bound per instance and the VM keeps the draw.
        let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
        let mut scratch = VsFastScratch::default();
        assert!(
            kernel.prepare_with_scratch(&mut scratch, &uniforms, 0).is_none(),
            "a per-vertex matrix must expand past the plan's term cap"
        );
    }

    const INSTANCED_MVP_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute vec3 a_normal;
        attribute mat4 a_instance;
        uniform mat4 u_proj;
        uniform mat4 u_view;
        varying vec3 v_normal;
        void main() {
            gl_Position = u_proj * u_view * a_instance * vec4(a_pos, 1.0);
            v_normal = (a_instance * vec4(a_normal, 0.0)).xyz;
        }
    "#;

    const FS_NORMAL: &str = r#"
        precision mediump float;
        varying vec3 v_normal;
        void main() { gl_FragColor = vec4(normalize(v_normal), 1.0); }
    "#;

    #[test]
    fn instanced_model_view_projection_folds_once_per_instance() {
        let prog = program_with(
            INSTANCED_MVP_VS,
            FS_NORMAL,
            &[("a_pos", 0), ("a_normal", 1), ("a_instance", 2)],
        );
        let kernel = VsFastKernel::detect(&prog.vs).expect("instanced stage matches");
        let uniforms = uniform_array(&prog, &[("u_proj", &rotation()), ("u_view", &rotation())]);
        // `a_instance` sits at location 2, so its sixteen scalars start at slot 8.
        const MASK: u64 = 0xffff << 8;
        let mut scratch = VsFastScratch::default();
        let plan = kernel
            .prepare_with_scratch(&mut scratch, &uniforms, MASK)
            .expect("plan");
        assert!(plan.uses_instance_attributes());
        // Four `gl_Position` components over three position terms and three `v_normal`
        // components over three normal terms: a start, three FMAs and a store each.
        assert!(plan.step_count() <= 36, "steps: {}", plan.step_count());
        compare_with_mask(&prog, &uniforms, MASK, &instanced_inputs(MASK));
    }

    #[test]
    fn instance_coefficients_rebind_per_instance() {
        // The same plan serves every instance, so binding must replace the folded matrix.
        let prog = program_with(
            INSTANCED_MVP_VS,
            FS_NORMAL,
            &[("a_pos", 0), ("a_normal", 1), ("a_instance", 2)],
        );
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let uniforms = uniform_array(&prog, &[("u_proj", &rotation()), ("u_view", &rotation())]);
        const MASK: u64 = 0xffff << 8;
        let mut scratch = VsFastScratch::default();
        let mut plan = kernel
            .prepare_with_scratch(&mut scratch, &uniforms, MASK)
            .expect("plan");
        let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
        let mut outputs = vec![Lane16::zero(); slots];
        let lanes = instanced_inputs(MASK);
        let mut seen = Vec::new();
        for scale in [0.5f32, 1.0, 3.0] {
            let mut bound = lanes;
            for (slot, input) in bound.iter_mut().enumerate() {
                if MASK & (1u64 << slot) != 0 {
                    *input = input.mul(Lane16::splat_f32(scale));
                }
            }
            plan.bind_lanes(&bound);
            plan.exec_16(&bound, &mut outputs);
            seen.push(outputs[3].to_array()[0]);
        }
        assert!(seen.windows(2).all(|pair| pair[0] != pair[1]), "unbound: {seen:?}");
    }

    #[test]
    fn narrow_bilinear_product_matches_the_vm() {
        const VS: &str = r#"
            precision highp float;
            attribute vec3 a_pos;
            attribute vec2 a_scale;
            varying vec2 v_scaled;
            void main() {
                v_scaled = a_pos.xy * a_scale;
                gl_Position = vec4(a_pos, 1.0);
            }
        "#;
        let prog = program_with(VS, FS_SCALED, &[("a_pos", 0), ("a_scale", 1)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("narrow product matches");
        let uniforms = uniform_array(&prog, &[]);
        assert!(kernel.prepare(&uniforms).is_some());
        compare(&prog, &uniforms, &inputs());
    }

    #[test]
    fn non_finite_uniforms_fall_back_to_the_vm() {
        let prog = program(CHAIN_VS, &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let mut uniforms = uniform_array(&prog, &[("u_proj", &identity())]);
        uniforms[0] = f32::NAN;
        assert!(kernel.prepare(&uniforms).is_none());
        uniforms[0] = f32::INFINITY;
        assert!(kernel.prepare(&uniforms).is_none());
    }

    #[test]
    fn non_affine_and_control_flow_stages_are_rejected() {
        const BEND_VS: &str = r#"
            precision highp float;
            attribute vec3 a_pos;
            void main() { gl_Position = vec4(a_pos.x, sin(a_pos.y), a_pos.z, 1.0); }
        "#;
        const BRANCH_VS: &str = r#"
            precision highp float;
            attribute vec3 a_pos;
            uniform float u_bend;
            void main() {
                vec3 p = a_pos;
                if (u_bend > 0.5) { p.y += 1.0; }
                gl_Position = vec4(p, 1.0);
            }
        "#;
        const FETCH_VS: &str = r#"
            precision highp float;
            attribute vec2 a_uv;
            uniform sampler2D u_tex;
            void main() { gl_Position = texture2D(u_tex, a_uv); }
        "#;
        const INSTANCE_ID_VS: &str = r#"#version 300 es
            precision highp float;
            in vec3 a_pos;
            void main() { gl_Position = vec4(a_pos * float(gl_InstanceID), 1.0); }
        "#;
        for (source, attribs) in [
            (BEND_VS, vec![("a_pos", 0)]),
            (BRANCH_VS, vec![("a_pos", 0)]),
            (FETCH_VS, vec![("a_uv", 0)]),
        ] {
            let prog = program_with(source, FS_PLAIN, &attribs);
            assert!(VsFastKernel::detect(&prog.vs).is_none(), "accepted: {source}");
        }
        let api = compile_and_link(
            INSTANCE_ID_VS,
            r#"#version 300 es
                precision mediump float;
                out vec4 c;
                void main() { c = vec4(1.0); }
            "#,
            GlApi::WebGl2,
            &[("a_pos".to_string(), 0)],
        )
        .expect("compile");
        assert!(VsFastKernel::detect(&api.vs).is_none(), "gl_InstanceID must fall back");
    }

    #[test]
    fn attribute_free_stage_is_a_constant_position() {
        const VS: &str = r#"
            precision highp float;
            uniform mat4 u_mvp;
            uniform vec4 u_pos;
            varying vec2 v_uv;
            void main() {
                v_uv = vec2(0.25, 0.5);
                gl_Position = u_mvp * u_pos;
            }
        "#;
        let prog = program(VS, &[]);
        assert!(VsFastKernel::detect(&prog.vs).is_some(), "uniform-only stage matches");
        let uniforms =
            uniform_array(&prog, &[("u_mvp", &rotation()), ("u_pos", &[1.0, 2.0, 3.0, 1.0])]);
        compare(&prog, &uniforms, &inputs());
        assert!(prog.total_varying_slots as usize <= MAX_VARYING_SLOTS);
    }

    #[test]
    fn unwritten_slots_are_cleared_between_batches() {
        const VS: &str = r#"
            precision highp float;
            attribute vec3 a_pos;
            varying vec2 v_uv;
            void main() { v_uv = a_pos.xy; gl_Position = vec4(a_pos, 1.0); }
        "#;
        let prog = program(VS, &[("a_pos", 0)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let plan = kernel.prepare(&uniform_array(&prog, &[])).expect("plan");
        let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
        let mut outputs = vec![Lane16::splat_f32(3.0); slots + 4];
        plan.exec_16(&inputs(), &mut outputs);
        // `gl_PointSize` is never written, so it must read back as the VM leaves it: zero.
        assert_eq!(outputs[vert_out::POINT_SIZE as usize].to_array(), [0.0; 16]);
        assert_eq!(outputs[slots + 3].to_array(), [0.0; 16]);
        assert_ne!(outputs[0].to_array(), [0.0; 16]);
        let mut long = vec![Lane16::splat_f32(3.0); 70];
        plan.exec_16(&inputs(), &mut long);
        assert_eq!(long[vert_out::POINT_SIZE as usize].to_array(), [0.0; 16]);
        assert_eq!(long[69].to_array(), [0.0; 16]);
        assert_ne!(long[0].to_array(), [0.0; 16]);
    }

    const AFFINE_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute vec3 a_normal;
        attribute vec2 a_uv;
        uniform mat4 u_proj;
        uniform mat4 u_model;
        varying vec3 v_normal;
        varying vec2 v_uv;
        void main() {
            v_normal = (u_model * vec4(a_normal, 0.0)).xyz;
            v_uv = a_uv;
            gl_Position = u_proj * (u_model * vec4(a_pos, 1.0));
        }
    "#;

    #[test]
    fn pure_affine_rows_match_step_evaluation_bits() {
        let prog = program_with(AFFINE_VS, FS, &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let uniforms = uniform_array(&prog, &[("u_proj", &rotation()), ("u_model", &rotation())]);
        let plan = kernel.prepare(&uniforms).expect("plan");
        assert!(plan.pure_affine, "an affine stage must take the flat row evaluator");
        assert!(!plan.affine_rows.is_empty(), "flat affine rows missing");
        let inputs = inputs();
        let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
        let mut flat = vec![Lane16::splat_f32(5.0); slots];
        let mut stepped = vec![Lane16::splat_f32(5.0); slots];
        plan.exec_16(&inputs, &mut flat);
        for (slot, out) in stepped.iter_mut().enumerate() {
            if slot >= 128 || plan.written & (1u128 << slot) == 0 {
                *out = Lane16::zero();
            }
        }
        plan.exec_16_general(&inputs, &mut stepped);
        for (slot, (a, b)) in flat.iter().zip(&stepped).enumerate() {
            assert_eq!(
                a.to_array().map(f32::to_bits),
                b.to_array().map(f32::to_bits),
                "slot {slot} differs from the step sequence"
            );
        }
        compare(&prog, &uniforms, &inputs);
    }

    #[test]
    fn norm_groups_match_step_evaluation_bits() {
        let prog = program_with(CHAIN_VS, FS_CHAIN, &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let uniforms = uniform_array(
            &prog,
            &[
                ("u_proj", &rotation()),
                ("u_view", &rotation()),
                ("u_model", &rotation()),
                ("u_normal_mat", &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            ],
        );
        let plan = kernel.prepare(&uniforms).expect("plan");
        assert!(plan.pure_affine, "a normalize stage must take the flat evaluator");
        assert!(!plan.norm_groups.is_empty(), "norm groups missing");
        let inputs = inputs();
        let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
        let mut flat = vec![Lane16::splat_f32(5.0); slots];
        let mut stepped = vec![Lane16::splat_f32(5.0); slots];
        plan.exec_16(&inputs, &mut flat);
        for (slot, out) in stepped.iter_mut().enumerate() {
            if slot >= 128 || plan.written & (1u128 << slot) == 0 {
                *out = Lane16::zero();
            }
        }
        plan.exec_16_general(&inputs, &mut stepped);
        for (slot, (a, b)) in flat.iter().zip(&stepped).enumerate() {
            assert_eq!(
                a.to_array().map(f32::to_bits),
                b.to_array().map(f32::to_bits),
                "slot {slot} differs from the step sequence"
            );
        }
        compare(&prog, &uniforms, &inputs);
    }

    const WIDE_AFFINE_VS: &str = r#"
        precision highp float;
        attribute vec2 a0;
        attribute vec2 a1;
        attribute vec2 a2;
        uniform mat4 u_vp;
        varying vec2 v_uv;
        void main() {
            float x = a0.x + a1.x + a2.x + a0.y + a1.y + a2.y;
            v_uv = a0;
            gl_Position = u_vp * vec4(x, a0.x, a0.y, 1.0);
        }
    "#;

    #[test]
    fn affine_rows_over_four_terms_match_the_step_sequence() {
        let prog = program_with(WIDE_AFFINE_VS, FS, &[("a0", 0), ("a1", 1), ("a2", 2)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
        let plan = kernel.prepare(&uniforms).expect("plan");
        assert!(plan.pure_affine, "the wide affine stage must take the flat path");
        assert!(
            plan.affine_long_rows.iter().any(|row| usize::from(row.len) > AFFINE_INLINE_TERMS),
            "expected a row with more than {AFFINE_INLINE_TERMS} terms"
        );
        assert!(!plan.affine_terms.is_empty(), "overflow terms were not stored");
        let inputs = inputs();
        let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
        let mut flat = vec![Lane16::zero(); slots];
        let mut stepped = vec![Lane16::zero(); slots];
        plan.exec_16(&inputs, &mut flat);
        plan.exec_16_general(&inputs, &mut stepped);
        for (slot, (a, b)) in flat.iter().zip(&stepped).enumerate() {
            assert_eq!(
                a.to_array().map(f32::to_bits),
                b.to_array().map(f32::to_bits),
                "slot {slot} differs from the step sequence"
            );
        }
        compare(&prog, &uniforms, &inputs);
    }

    #[test]
    fn uniform_batch_cache_invalidates_on_non_uniform_and_change() {
        let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
        let mut plan = kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, INSTANCE_MATRIX_MASK)
            .expect("plan");
        assert!(plan.pure_affine, "the folded instance matrix plan is pure affine");
        assert!(!plan.inst_slots.is_empty(), "instance slots were not collected");
        assert!(!plan.cache_valid, "a fresh plan has no cached uniform batch");
        let uniform_batch = instanced_inputs(INSTANCE_MATRIX_MASK);
        plan.bind_lanes(&uniform_batch);
        assert!(plan.cache_valid, "a uniform batch must cache its coefficients");
        let cached = plan.coefs.clone();
        plan.bind_lanes(&uniform_batch);
        assert!(plan.cache_valid, "a repeated uniform batch stays cached");
        for (index, (a, b)) in plan.coefs.iter().zip(&cached).enumerate() {
            assert_eq!(
                a.to_array().map(f32::to_bits),
                b.to_array().map(f32::to_bits),
                "cached coefficient {index} changed"
            );
        }
        let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
        let mut flat = vec![Lane16::zero(); slots];
        let mut stepped = vec![Lane16::zero(); slots];
        plan.exec_16(&uniform_batch, &mut flat);
        plan.exec_16_general(&uniform_batch, &mut stepped);
        for (slot, (a, b)) in flat.iter().zip(&stepped).enumerate() {
            assert_eq!(
                a.to_array().map(f32::to_bits),
                b.to_array().map(f32::to_bits),
                "instanced slot {slot} differs from the step sequence"
            );
        }
        // A non-uniform batch must drop the cache and bind every lane separately.
        let mixed = inputs();
        plan.bind_lanes(&mixed);
        assert!(!plan.cache_valid, "a non-uniform batch must invalidate the cache");
        let mut got = vec![Lane16::zero(); slots];
        plan.exec_16(&mixed, &mut got);
        let mut fresh = kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, INSTANCE_MATRIX_MASK)
            .expect("plan");
        fresh.bind_lanes(&mixed);
        let mut want = vec![Lane16::zero(); slots];
        fresh.exec_16(&mixed, &mut want);
        for (slot, (a, b)) in got.iter().zip(&want).enumerate() {
            assert_eq!(
                a.to_array().map(f32::to_bits),
                b.to_array().map(f32::to_bits),
                "slot {slot} differs after a mixed batch"
            );
        }
        // A changed uniform batch recomputes and caches its new coefficients.
        let mut changed = uniform_batch;
        for (slot, input) in changed.iter_mut().enumerate() {
            if INSTANCE_MATRIX_MASK & (1u64 << slot) != 0 {
                *input = input.mul(Lane16::splat_f32(2.0));
            }
        }
        plan.bind_lanes(&changed);
        assert!(plan.cache_valid, "a changed uniform batch must cache again");
        assert!(
            plan.coefs.iter().zip(&cached).any(|(a, b)| {
                a.to_array().map(f32::to_bits) != b.to_array().map(f32::to_bits)
            }),
            "changed instance values did not rebind the coefficients"
        );
    }

    #[test]
    fn uniform_nan_batch_does_not_use_the_scalar_cache() {
        let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
        let mut plan = kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, INSTANCE_MATRIX_MASK)
            .expect("plan");
        assert!(!plan.inst_slots.is_empty(), "instance slots were not collected");
        let slots = plan.inst_slots.clone();
        let mut batch = instanced_inputs(INSTANCE_MATRIX_MASK);
        for slot in slots {
            batch[usize::from(slot.slot)] = Lane16::splat_f32(f32::NAN);
        }
        plan.bind_lanes(&batch);
        assert!(!plan.cache_valid, "a uniform NaN batch must not enter the scalar cache");
        let finite = instanced_inputs(INSTANCE_MATRIX_MASK);
        plan.bind_lanes(&finite);
        assert!(plan.cache_valid, "a finite uniform batch must cache again");
    }

    /// Splits two instanced batches across the low and high eight lanes.
    fn split_batch(a: &[Lane16; 64], b: &[Lane16; 64], b_low: bool) -> [Lane16; 64] {
        let mut out = [Lane16::zero(); 64];
        for (slot, value) in out.iter_mut().enumerate() {
            let (low, high) = if b_low { (b, a) } else { (a, b) };
            *value = Lane16([
                low[slot].0[0],
                low[slot].0[1],
                high[slot].0[2],
                high[slot].0[3],
            ]);
        }
        out
    }

    fn scaled_instanced_inputs(instance_mask: u64, scale: f32, bias: f32) -> [Lane16; 64] {
        let mut lanes = instanced_inputs(instance_mask);
        for (slot, input) in lanes.iter_mut().enumerate() {
            if instance_mask & (1u64 << slot) != 0 {
                *input = input.mul(Lane16::splat_f32(scale)).add(Lane16::splat_f32(bias));
            }
        }
        lanes
    }

    fn assert_outputs_equal(a: &[Lane16], b: &[Lane16]) {
        for (slot, (left, right)) in a.iter().zip(b).enumerate() {
            assert_eq!(
                left.to_array().map(f32::to_bits),
                right.to_array().map(f32::to_bits),
                "slot {slot} differs"
            );
        }
    }

    #[test]
    fn uniform_lane_reuse_matches_a_fresh_bind() {
        let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
        let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
        let a = instanced_inputs(INSTANCE_MATRIX_MASK);
        let b = scaled_instanced_inputs(INSTANCE_MATRIX_MASK, 2.0, 0.25);
        let mut fresh = kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, INSTANCE_MATRIX_MASK)
            .expect("plan");
        fresh.bind_lanes(&b);
        assert_eq!(fresh.uniform_lane, 0, "a fresh uniform bind must splat lane 0");
        let mut want = vec![Lane16::zero(); slots];
        fresh.exec_16(&b, &mut want);
        compare_with_mask(&prog, &uniforms, INSTANCE_MATRIX_MASK, &b);

        let mut plan = kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, INSTANCE_MATRIX_MASK)
            .expect("plan");
        for (b_low, expected_lane) in [(false, 8u8), (true, 0u8)] {
            let mixed = split_batch(&a, &b, b_low);
            plan.bind_lanes(&mixed);
            assert_eq!(plan.uniform_lane, u8::MAX, "a mixed batch must bind wide");
            plan.bind_lanes(&b);
            assert_eq!(plan.uniform_lane, expected_lane, "reused wide lane mismatch");
            let mut got = vec![Lane16::zero(); slots];
            plan.exec_16(&b, &mut got);
            assert_outputs_equal(&got, &want);
            plan.bind_lanes(&b);
            assert_eq!(plan.uniform_lane, expected_lane, "a cache hit must keep the lane");
        }
    }

    #[test]
    fn bind_lanes_uniform_matches_the_wide_lane_bits() {
        let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
        let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
        let batch = scaled_instanced_inputs(INSTANCE_MATRIX_MASK, -1.5, 0.75);
        let mut plan = kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, INSTANCE_MATRIX_MASK)
            .expect("plan");
        plan.bind_lanes_uniform(&batch);
        assert_eq!(plan.uniform_lane, 0);
        let mut got = vec![Lane16::zero(); slots];
        plan.exec_16(&batch, &mut got);
        let mut wide = plan.clone();
        wide.bind_lanes(&batch);
        let mut want = vec![Lane16::zero(); slots];
        wide.exec_16(&batch, &mut want);
        assert_outputs_equal(&got, &want);
        for coef in plan.bind_coefs.iter() {
            let bound = plan.coefs[coef.dst as usize].to_array();
            assert!(bound.iter().all(|value| value.to_bits() == bound[0].to_bits()));
        }
    }

    const LONG_INSTANCED_VS: &str = r#"
        precision highp float;
        attribute vec2 a0;
        attribute vec2 a1;
        attribute vec2 a2;
        attribute mat4 a_instance;
        uniform mat4 u_vp;
        varying vec2 v_uv;
        void main() {
            float x = a0.x + a1.x + a2.x + a0.y + a1.y + a2.y;
            v_uv = a0;
            gl_Position = u_vp * a_instance * vec4(x, a0.x, a0.y, 1.0);
        }
    "#;

    #[test]
    fn long_affine_rows_with_instances_broadcast_lane_bits() {
        let prog = program_with(
            LONG_INSTANCED_VS,
            FS,
            &[("a0", 0), ("a1", 1), ("a2", 2), ("a_instance", 3)],
        );
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
        const MASK: u64 = 0xffff << 12;
        let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
        let a = instanced_inputs(MASK);
        let b = scaled_instanced_inputs(MASK, 0.5, -0.125);
        let mut plan = kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, MASK)
            .expect("plan");
        assert!(!plan.affine_long_rows.is_empty(), "expected long affine rows");
        plan.bind_lanes(&split_batch(&a, &b, false));
        plan.bind_lanes(&b);
        assert_eq!(plan.uniform_lane, 0, "long rows must broadcast to full splats");
        let mut got = vec![Lane16::zero(); slots];
        plan.exec_16(&b, &mut got);
        let mut fresh = kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, MASK)
            .expect("plan");
        fresh.bind_lanes(&b);
        let mut want = vec![Lane16::zero(); slots];
        fresh.exec_16(&b, &mut want);
        assert_outputs_equal(&got, &want);
        compare_with_mask(&prog, &uniforms, MASK, &b);
    }

    /// Throughput of the plan against the VM on one batch, for the release benchmark.
    #[test]
    #[ignore = "timing harness: run with --release --ignored --nocapture"]
    fn batch_throughput() {
        use std::time::Instant;

        let prog = program_with(CHAIN_VS, FS_CHAIN, &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let uniforms = uniform_array(
            &prog,
            &[
                ("u_proj", &rotation()),
                ("u_view", &rotation()),
                ("u_model", &rotation()),
                ("u_normal_mat", &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0]),
            ],
        );
        let plan = kernel.prepare(&uniforms).expect("plan");
        let inputs = inputs();
        let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
        let mut outputs = vec![Lane16::zero(); slots];
        let mut vm = ShaderVm::new();
        vm.init_draw(&prog.vs, &uniforms, &NullSampler);
        let builtins = VertexBuiltins { vertex_id: Lane16::zero(), instance_id: Lane16::zero() };
        const BATCHES: usize = 20_000;
        for _ in 0..1_000 {
            plan.exec_16(&inputs, &mut outputs);
        }
        let start = Instant::now();
        for _ in 0..BATCHES {
            plan.exec_16(&inputs, &mut outputs);
        }
        let plan_ns = start.elapsed().as_nanos() as f64 / BATCHES as f64;
        let start = Instant::now();
        for _ in 0..BATCHES {
            vm.exec_vertex(&prog.vs, &uniforms, &NullSampler, &builtins, &inputs, &mut outputs);
        }
        let vm_ns = start.elapsed().as_nanos() as f64 / BATCHES as f64;
        println!(
            "vs kernel: {plan_ns:.0} ns/batch ({} steps) vs vm {vm_ns:.0} ns/batch ({} ops) \
             = {:.2}x, {:.2} vs {:.2} ns/vertex",
            plan.step_count(),
            kernel.op_count(),
            vm_ns / plan_ns,
            plan_ns / 16.0,
            vm_ns / 16.0
        );
    }

    /// Throughput of the instanced plan against the VM on one batch, for the release benchmark.
    /// The batch holds one instance's `three_inst` vertices, so `bind_lanes` runs once per batch.
    #[test]
    #[ignore = "timing harness: run with --release --ignored --nocapture"]
    fn instanced_batch_throughput() {
        use std::time::Instant;

        const MASK: u64 = 0xffff << 8;
        let prog = program_with(
            INSTANCED_MVP_VS,
            FS_NORMAL,
            &[("a_pos", 0), ("a_normal", 1), ("a_instance", 2)],
        );
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let uniforms = uniform_array(&prog, &[("u_proj", &rotation()), ("u_view", &rotation())]);
        let mut plan = kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, MASK)
            .expect("plan");
        let inputs = instanced_inputs(MASK);
        let slots = vert_out::VARYING_BASE as usize + prog.total_varying_slots as usize;
        let mut outputs = vec![Lane16::zero(); slots];
        let mut vm = ShaderVm::new();
        vm.init_draw(&prog.vs, &uniforms, &NullSampler);
        let builtins = VertexBuiltins { vertex_id: Lane16::zero(), instance_id: Lane16::zero() };
        const BATCHES: usize = 2_000;
        let mut plan_ns = f64::INFINITY;
        let mut vm_ns = f64::INFINITY;
        for _ in 0..24 {
            let start = Instant::now();
            for _ in 0..BATCHES {
                plan.bind_lanes(&inputs);
                plan.exec_16(&inputs, &mut outputs);
            }
            plan_ns = plan_ns.min(start.elapsed().as_nanos() as f64 / BATCHES as f64);
            let start = Instant::now();
            for _ in 0..BATCHES {
                vm.exec_vertex(&prog.vs, &uniforms, &NullSampler, &builtins, &inputs, &mut outputs);
            }
            vm_ns = vm_ns.min(start.elapsed().as_nanos() as f64 / BATCHES as f64);
        }
        println!(
            "instanced vs kernel: {plan_ns:.0} ns/batch ({} steps, {} bound coefficients) vs vm \
             {vm_ns:.0} ns/batch ({} ops) = {:.2}x, {:.2} vs {:.2} ns/vertex",
            plan.step_count(),
            plan.bound_coefficient_count(),
            kernel.op_count(),
            vm_ns / plan_ns,
            plan_ns / 16.0,
            vm_ns / 16.0
        );
    }
}
