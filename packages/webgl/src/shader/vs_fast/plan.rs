// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use core::mem::size_of;

use crate::math::{Lane16, Lane4};
use crate::shader::ir::{vert_out, CompiledShader, GlType, Op, MAX_ATTRIB_SLOTS};

use super::eval::{
    constant_poly, uniform_constant_poly, Eval, FeatureDef, FeatureKind, Poly, Term, Value,
};
use super::{
    AFFINE_INLINE_TERMS, MAX_COEF_TERMS, MAX_EXPR_NODES, MAX_FEATURES, MAX_OPS, MAX_TERMS, NO_SLOT,
};

/// One `k * instance_attr_scalar` term of a folded coefficient.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CoefTerm {
    pub(super) slot: u16,
    pub(super) k: f32,
}

/// Recipe of a coefficient that is not affine in instance scalars. Operands are pool indices,
/// always earlier than the node reading them, so a bind tape evaluates in pool order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CoefExpr {
    Affine,
    Add { a: u32, b: u32 },
    Mul { a: u32, b: u32 },
    MulAdd { a: u32, b: u32, c: u32 },
    Div { a: u32, b: u32 },
    Sqrt { a: u32 },
    Neg { a: u32 },
}

/// `bias + sum(terms)`: the value one step's splatted constant takes once an instance is bound.
/// A `divisor > 0` attribute contributes one term here instead of a polynomial monomial, so a
/// coefficient with no terms is uniform-only and never depends on the instance. `expr` holds a
/// nonlinear recipe over earlier coefficients, such as a normal matrix dot-product reciprocal.
#[derive(Clone, Copy, Debug)]
struct Coef {
    bias: f32,
    terms: [CoefTerm; MAX_COEF_TERMS],
    len: u8,
    expr: CoefExpr,
    /// True when a bound uniform participates, so a zero value is not a structural zero.
    varies: bool,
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
        if self.expr != other.expr {
            return false;
        }
        if self.expr != CoefExpr::Affine {
            return true;
        }
        self.varies == other.varies
            && f32_bits_eq(self.bias, other.bias)
            && self.len == other.len
            && self.terms() == other.terms()
    }
}

impl Coef {
    /// The uniform-only zero coefficient, always interned at pool index 0.
    const ZERO: Self = Self {
        bias: 0.0,
        terms: [CoefTerm { slot: 0, k: 0.0 }; MAX_COEF_TERMS],
        len: 0,
        expr: CoefExpr::Affine,
        varies: false,
    };

    /// True for a zero that no uniform can change, so dropping its term keeps the plan shape.
    fn is_structural_zero(&self) -> bool {
        self.expr == CoefExpr::Affine && !self.varies && self.len == 0 && self.bias == 0.0
    }

    fn terms(&self) -> &[CoefTerm] {
        let len = usize::from(self.len).min(MAX_COEF_TERMS);
        &self.terms[..len]
    }

    fn is_affine(&self) -> bool {
        matches!(self.expr, CoefExpr::Affine)
    }

    fn is_constant(&self) -> bool {
        self.is_affine() && self.len == 0
    }

    /// Negates `other` into this zeroed coefficient, keeping its active term count.
    fn neg_into(&mut self, other: &Self) {
        self.expr = CoefExpr::Affine;
        self.varies = other.varies;
        self.bias = -other.bias;
        self.len = other.len;
        for (dst, term) in self.terms.iter_mut().zip(other.terms()) {
            *dst = CoefTerm {
                k: -term.k,
                ..*term
            };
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
        self.varies = a.varies || b.varies;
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
        self.varies = a.varies || b.varies;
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

/// Empty slot marker of the pool's open-addressed intern table.
const EMPTY_SLOT: u32 = u32::MAX;

/// FNV-1a over one word, for the pool's open-addressed intern table.
#[inline(always)]
fn hash_word(hash: u64, word: u32) -> u64 {
    (hash ^ u64::from(word)).wrapping_mul(0x0000_0100_0000_01b3)
}

/// Normalized `f32` bits: `-0.0` hashes like `+0.0`, matching `f32_bits_eq`.
#[inline(always)]
fn hash_bits(value: f32) -> u32 {
    let bits = value.to_bits();
    if bits == 0x8000_0000 {
        0
    } else {
        bits
    }
}

/// Hashes a coefficient's active fields; nonlinear nodes hash their operands.
fn coef_hash(coef: &Coef) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    match coef.expr {
        CoefExpr::Affine => {
            hash = hash_word(hash, 0);
            hash = hash_word(hash, u32::from(coef.varies));
            hash = hash_word(hash, hash_bits(coef.bias));
            hash = hash_word(hash, u32::from(coef.len));
            for term in coef.terms() {
                hash = hash_word(hash, u32::from(term.slot));
                hash = hash_word(hash, hash_bits(term.k));
            }
        }
        CoefExpr::Add { a, b } => {
            hash = hash_word(hash, 1);
            hash = hash_word(hash, a);
            hash = hash_word(hash, b);
        }
        CoefExpr::Mul { a, b } => {
            hash = hash_word(hash, 2);
            hash = hash_word(hash, a);
            hash = hash_word(hash, b);
        }
        CoefExpr::MulAdd { a, b, c } => {
            hash = hash_word(hash, 3);
            hash = hash_word(hash, a);
            hash = hash_word(hash, b);
            hash = hash_word(hash, c);
        }
        CoefExpr::Div { a, b } => {
            hash = hash_word(hash, 4);
            hash = hash_word(hash, a);
            hash = hash_word(hash, b);
        }
        CoefExpr::Sqrt { a } => {
            hash = hash_word(hash, 5);
            hash = hash_word(hash, a);
        }
        CoefExpr::Neg { a } => {
            hash = hash_word(hash, 6);
            hash = hash_word(hash, a);
        }
    }
    hash
}

/// Interned coefficients for one symbolic run, so a term and a step carry a small index. The
/// open-addressed table keeps interning linear in the number of coefficients per draw.
#[derive(Debug)]
pub(super) struct CoefPool {
    coefs: Vec<Coef>,
    table: Vec<u32>,
    expr_nodes: usize,
}

impl Default for CoefPool {
    fn default() -> Self {
        let mut pool = Self {
            coefs: Vec::new(),
            table: vec![EMPTY_SLOT; 256],
            expr_nodes: 0,
        };
        pool.clear();
        pool
    }
}

impl CoefPool {
    /// Resets to the zero coefficient at index 0, so `Poly::default()` is the zero value.
    fn clear(&mut self) {
        self.coefs.clear();
        self.coefs.push(Coef::ZERO);
        self.expr_nodes = 0;
        self.table.fill(EMPTY_SLOT);
        self.insert_index(0);
    }

    /// Places `index` at its probe slot in the intern table.
    fn insert_index(&mut self, index: u32) {
        let Some(coef) = self.coefs.get(index as usize) else {
            return;
        };
        let mask = self.table.len() - 1;
        let mut slot = (coef_hash(coef) as usize) & mask;
        while let Some(entry) = self.table.get(slot) {
            if *entry == EMPTY_SLOT {
                if let Some(cell) = self.table.get_mut(slot) {
                    *cell = index;
                }
                return;
            }
            slot = (slot + 1) & mask;
        }
    }

    /// Doubles the intern table and reinserts every interned coefficient.
    #[inline(never)]
    fn grow_table(&mut self) {
        let new_len = (self.table.len() * 2).max(256);
        self.table.clear();
        self.table.resize(new_len, EMPTY_SLOT);
        for index in 0..self.coefs.len() {
            self.insert_index(index as u32);
        }
    }

    /// Interns a coefficient, returning its pool index without allocating a second copy.
    fn intern_candidate(&mut self, coef: Coef) -> u32 {
        if (self.coefs.len() + 1) * 2 > self.table.len() {
            self.grow_table();
        }
        let mask = self.table.len() - 1;
        let mut slot = (coef_hash(&coef) as usize) & mask;
        while let Some(&entry) = self.table.get(slot) {
            if entry == EMPTY_SLOT {
                break;
            }
            if self.coefs.get(entry as usize) == Some(&coef) {
                return entry;
            }
            slot = (slot + 1) & mask;
        }
        let index = self.coefs.len() as u32;
        self.coefs.push(coef);
        if let Some(cell) = self.table.get_mut(slot) {
            *cell = index;
        }
        index
    }

    /// Interns one nonlinear expression node, refusing a tape past `MAX_EXPR_NODES`.
    fn expr(&mut self, expr: CoefExpr) -> Option<u32> {
        if self.expr_nodes >= MAX_EXPR_NODES {
            return None;
        }
        self.expr_nodes += 1;
        let mut coef = Coef::ZERO;
        coef.expr = expr;
        Some(self.intern_candidate(coef))
    }

    fn get(&self, index: u32) -> &Coef {
        self.coefs.get(index as usize).unwrap_or(&ZERO_COEF)
    }

    #[inline(never)]
    pub(super) fn constant(&mut self, bias: f32) -> u32 {
        let mut coef = Coef::ZERO;
        coef.bias = bias;
        self.intern_candidate(coef)
    }

    /// One uniform-init scalar, kept distinct from a literal with the same current value.
    #[inline(never)]
    pub(super) fn uniform_constant(&mut self, bias: f32) -> u32 {
        let mut coef = Coef::ZERO;
        coef.bias = bias;
        coef.varies = true;
        self.intern_candidate(coef)
    }

    /// Interns a folded constant that depends on a uniform when `varies` is set.
    fn folded_constant(&mut self, bias: f32, varies: bool) -> u32 {
        let mut coef = Coef::ZERO;
        coef.bias = bias;
        coef.varies = varies;
        self.intern_candidate(coef)
    }

    /// One per-instance attribute scalar, read as a coefficient.
    #[inline(never)]
    pub(super) fn symbol(&mut self, slot: u16) -> u32 {
        let mut coef = Coef::ZERO;
        coef.terms[0] = CoefTerm { slot, k: 1.0 };
        coef.len = 1;
        self.intern_candidate(coef)
    }

    /// True when `index` is a zero invariant of every uniform value.
    pub(super) fn is_structural_zero(&self, index: u32) -> bool {
        self.get(index).is_structural_zero()
    }

    /// The folded value of a uniform-only coefficient.
    pub(super) fn const_value(&self, index: u32) -> Option<f32> {
        let coef = self.get(index);
        coef.is_constant().then_some(coef.bias)
    }

    #[inline(never)]
    pub(super) fn add(&mut self, a: u32, b: u32) -> Option<u32> {
        let (ca, cb) = (*self.get(a), *self.get(b));
        if ca.is_affine() && cb.is_affine() {
            let mut out = Coef::ZERO;
            if !out.add_into(&ca, &cb) {
                return None;
            }
            return Some(self.intern_candidate(out));
        }
        self.expr(CoefExpr::Add { a, b })
    }

    #[inline(never)]
    pub(super) fn neg(&mut self, a: u32) -> Option<u32> {
        let ca = *self.get(a);
        if ca.is_affine() {
            let mut out = Coef::ZERO;
            out.neg_into(&ca);
            return Some(self.intern_candidate(out));
        }
        self.expr(CoefExpr::Neg { a })
    }

    #[inline(never)]
    pub(super) fn mul(&mut self, a: u32, b: u32) -> Option<u32> {
        let (ca, cb) = (*self.get(a), *self.get(b));
        if ca.is_affine() && cb.is_affine() && (ca.is_constant() || cb.is_constant()) {
            let mut out = Coef::ZERO;
            if !out.mul_into(&ca, &cb) {
                return None;
            }
            return Some(self.intern_candidate(out));
        }
        if ca.is_constant() && ca.bias == 1.0 {
            return Some(b);
        }
        if cb.is_constant() && cb.bias == 1.0 {
            return Some(a);
        }
        self.expr(CoefExpr::Mul { a, b })
    }

    #[inline(never)]
    pub(super) fn div(&mut self, a: u32, b: u32) -> Option<u32> {
        let (ca, cb) = (*self.get(a), *self.get(b));
        if ca.is_constant() && cb.is_constant() {
            return Some(self.folded_constant(ca.bias / cb.bias, ca.varies || cb.varies));
        }
        if cb.is_constant() && cb.bias == 1.0 {
            return Some(a);
        }
        self.expr(CoefExpr::Div { a, b })
    }

    #[inline(never)]
    pub(super) fn mul_add(&mut self, a: u32, b: u32, c: u32) -> Option<u32> {
        let (ca, cb, cc) = (*self.get(a), *self.get(b), *self.get(c));
        if ca.is_constant() && cb.is_constant() && cc.is_constant() {
            let varies = ca.varies || cb.varies || cc.varies;
            return Some(self.folded_constant(scalar_mul_add(ca.bias, cb.bias, cc.bias), varies));
        }
        self.expr(CoefExpr::MulAdd { a, b, c })
    }

    #[inline(never)]
    pub(super) fn sqrt(&mut self, a: u32) -> Option<u32> {
        let ca = *self.get(a);
        if ca.is_constant() {
            return Some(self.folded_constant(scalar_sqrt(ca.bias), ca.varies));
        }
        self.expr(CoefExpr::Sqrt { a })
    }
}

/// One compiled feature row in a plan, evaluated before the affine output rows that read it.
#[derive(Clone, Copy, Debug)]
pub(super) struct Feature {
    pub(super) kind: FeatureKind,
    pub(super) row: AffineRow,
}

/// The arena a stage evaluated to, plus the `(output slot, value)` stores its body performed,
/// and the reusable buffers one plan rebuild borrows so a per-draw uniform change allocates none.
#[derive(Debug, Default)]
pub struct VsFastScratch {
    arena: Vec<Value>,
    /// Monomial storage shared by every `Poly` in `arena`.
    terms: Vec<Term>,
    /// Register file: an arena index per register, or `None` before its first write.
    regs: Vec<Option<u32>>,
    stores: Vec<(u16, u32)>,
    steps: Vec<Step>,
    /// Interned coefficients of the run, so a `Term` stays two slots plus an index.
    coefs: CoefPool,
    plan_coefs: Vec<Lane16>,
    patches: Vec<(u32, u32)>,
    affine_rows: Vec<AffineRow>,
    affine_long_rows: Vec<AffineRow>,
    norm_groups: Vec<NormGroup>,
    affine_terms: Vec<AffineTerm>,
    inst_slots: Vec<InstSlot>,
    bind_coefs: Vec<BindCoef>,
    bind_ops: Vec<BindOp>,
    bind_terms: Vec<CoefTerm>,
    bind_values: Vec<Lane16>,
    bind_scalars: Vec<f32>,
    bind_map: Vec<u16>,
    bind_work: Vec<u32>,
    /// Symbolic nonlinear features collected by the last evaluate pass.
    feature_defs: Vec<FeatureDef>,
    /// Reusable compiled feature rows a plan build fills.
    features: Vec<Feature>,
    /// Raw feature outputs stored directly into output slots, reused across rebuilds.
    raw_feature_stores: Vec<(u16, u16)>,
}

/// Keeps the larger-capacity buffer, so alternating programs never drop a warmed allocation.
fn adopt_buffer<T>(slot: &mut Vec<T>, source: Vec<T>) {
    if source.capacity() > slot.capacity() {
        *slot = source;
    }
}

impl VsFastScratch {
    /// Returns a dropped plan's buffers so the next rebuild reuses their capacity.
    pub fn recycle(&mut self, plan: Option<VsFastPlan>) {
        if let Some(plan) = plan {
            adopt_buffer(&mut self.steps, plan.steps);
            adopt_buffer(&mut self.plan_coefs, plan.coefs);
            adopt_buffer(&mut self.patches, plan.patches);
            adopt_buffer(&mut self.affine_rows, plan.affine_rows);
            adopt_buffer(&mut self.affine_long_rows, plan.affine_long_rows);
            adopt_buffer(&mut self.norm_groups, plan.norm_groups);
            adopt_buffer(&mut self.affine_terms, plan.affine_terms);
            adopt_buffer(&mut self.inst_slots, plan.inst_slots);
            adopt_buffer(&mut self.bind_coefs, plan.bind_coefs);
            adopt_buffer(&mut self.bind_ops, plan.bind_ops);
            adopt_buffer(&mut self.bind_terms, plan.bind_terms);
            adopt_buffer(&mut self.bind_values, plan.bind_values);
            adopt_buffer(&mut self.bind_scalars, plan.bind_scalars);
            adopt_buffer(&mut self.features, plan.features);
            adopt_buffer(&mut self.raw_feature_stores, plan.raw_feature_stores);
        }
    }
}

/// True for scalar, vector and matrix float reflection types; integer, boolean and sampler
/// types are rejected by the fast path.
fn is_float_gl_type(ty: GlType) -> bool {
    matches!(
        ty,
        GlType::Float
            | GlType::Vec2
            | GlType::Vec3
            | GlType::Vec4
            | GlType::Mat2
            | GlType::Mat3
            | GlType::Mat4
            | GlType::Mat2x3
            | GlType::Mat2x4
            | GlType::Mat3x2
            | GlType::Mat3x4
            | GlType::Mat4x2
            | GlType::Mat4x3
    )
}

/// True for integer and boolean reflection types whose values are raw 32-bit words.
fn is_int_or_bool_gl_type(ty: GlType) -> bool {
    matches!(
        ty,
        GlType::Int
            | GlType::IVec2
            | GlType::IVec3
            | GlType::IVec4
            | GlType::UInt
            | GlType::UVec2
            | GlType::UVec3
            | GlType::UVec4
            | GlType::Bool
            | GlType::BVec2
            | GlType::BVec3
            | GlType::BVec4
    )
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
        // Only float inputs survive float `mul_add`: it canonicalizes NaN and subnormal
        // patterns and drops the sign of zero, all of which integer inputs can carry.
        if vs
            .reflection
            .attributes
            .iter()
            .any(|a| !is_float_gl_type(a.ty))
        {
            return None;
        }
        if vs
            .reflection
            .uniforms
            .iter()
            .any(|u| is_int_or_bool_gl_type(u.ty))
        {
            return None;
        }
        let mut int_output_mask = 0u128;
        for varying in &vs.reflection.varyings {
            if !is_int_or_bool_gl_type(varying.ty) {
                continue;
            }
            let start = usize::from(vert_out::VARYING_BASE) + usize::from(varying.slot_start);
            let end = start.checked_add(usize::from(varying.scalar_count))?;
            if end > 128 {
                return None;
            }
            for slot in start..end {
                int_output_mask |= 1u128 << slot;
            }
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
        if kernel.evaluate(&[], 0, int_output_mask).is_some() {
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
            if kernel.evaluate(&[], mask, int_output_mask).is_some() {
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
        self.evaluate_into(uniforms, inst_attr_mask, scratch)?;
        VsFastPlan::build_into(scratch)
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
    fn evaluate(&self, uniforms: &[f32], inst_attr_mask: u64, int_output_mask: u128) -> Option<()> {
        let mut scratch = VsFastScratch::default();
        self.evaluate_into(uniforms, inst_attr_mask, &mut scratch)?;
        Self::validate_int_outputs(
            scratch.arena.as_slice(),
            scratch.stores.as_slice(),
            int_output_mask,
        )
    }

    /// Runs the whole stage symbolically into caller-owned buffers, clearing them first.
    fn evaluate_into(
        &self,
        uniforms: &[f32],
        inst_attr_mask: u64,
        scratch: &mut VsFastScratch,
    ) -> Option<()> {
        let VsFastScratch {
            arena,
            terms,
            regs,
            stores,
            coefs,
            feature_defs,
            ..
        } = scratch;
        arena.clear();
        terms.clear();
        regs.clear();
        regs.resize(self.num_regs, None);
        stores.clear();
        coefs.clear();
        feature_defs.clear();
        let mut eval = Eval {
            arena,
            terms,
            regs,
            const_pool: &self.const_pool,
            inst_attr_mask,
            features: feature_defs,
        };
        // `init_draw` writes the constants first and the uniforms second, so a register
        // named by both ends up holding the uniform.
        for &(reg, value) in self.const_inits.iter() {
            let idx = eval.push(Value::Poly(constant_poly(coefs, value)));
            eval.set(reg, idx);
        }
        for &(reg, slot) in self.uniform_inits.iter() {
            let bias = uniforms.get(slot as usize).copied().unwrap_or(0.0);
            let idx = eval.push(Value::Poly(uniform_constant_poly(coefs, bias)));
            eval.set(reg, idx);
        }
        eval.run(&self.setup_ops, stores, coefs)?;
        eval.run(&self.ops, stores, coefs)
    }

    /// Rejects a store whose float-evaluated value would land in an integer or boolean
    /// varying, where the raw 32-bit pattern could lose sign or NaN bits.
    fn validate_int_outputs(
        arena: &[Value],
        stores: &[(u16, u32)],
        int_output_mask: u128,
    ) -> Option<()> {
        for (index, &(slot, value)) in stores.iter().enumerate() {
            if usize::from(slot) >= 128 || (int_output_mask >> slot) & 1 == 0 {
                continue;
            }
            // A later store to the same slot overwrites this one, matching `build_into`.
            if stores
                .get(index + 1..)
                .is_some_and(|later| later.iter().any(|&(later_slot, _)| later_slot == slot))
            {
                continue;
            }
            if !matches!(arena.get(value as usize)?, Value::RawFeature(_)) {
                return None;
            }
        }
        Some(())
    }
}

/// A vertex stage with its uniforms folded into a straight-line 16-wide plan.
#[derive(Clone, Debug)]
pub struct VsFastPlan {
    pub(super) steps: Vec<Step>,
    /// Splatted coefficient per step, indexed by the step's coefficient field.
    pub(super) coefs: Vec<Lane16>,
    /// `(coefs index, pool coefficient index)` for every coefficient `bind_lanes` rewrites.
    pub(super) patches: Vec<(u32, u32)>,
    /// Slots the plan writes; every other slot stays zero, as `ShaderVm::exec_vertex` leaves it.
    pub(super) written: u128,
    /// Flat rows with at most four terms, in store order; empty for bilinear or normalize plans.
    pub(super) affine_rows: Vec<AffineRow>,
    /// Pure-affine rows with more than four terms, evaluated by an outlined helper.
    pub(super) affine_long_rows: Vec<AffineRow>,
    /// `normalize(vec3)` groups whose three source rows were stored into `slots`.
    pub(super) norm_groups: Vec<NormGroup>,
    /// Nonlinear features evaluated before the affine rows that read their slots.
    pub(super) features: Vec<Feature>,
    /// Raw feature outputs stored directly into output slots after the feature rows.
    pub(super) raw_feature_stores: Vec<(u16, u16)>,
    /// All terms of each long row, indexed by `AffineRow::terms_start`.
    pub(super) affine_terms: Vec<AffineTerm>,
    /// True when every step compiled into rows and norm groups, so `exec_16` skips the switch.
    pub(super) pure_affine: bool,
    /// Root patches from the bind tape into `coefs`, in `patches` order.
    pub(super) bind_coefs: Vec<BindCoef>,
    /// Bind tape steps in operand order, evaluated once per batch before the roots are copied.
    pub(super) bind_ops: Vec<BindOp>,
    /// Terms past the inline four of each affine bind op, indexed by `extra_start`.
    pub(super) bind_terms: Vec<CoefTerm>,
    /// Reusable wide evaluation values of `bind_ops`, indexed by bind op.
    pub(super) bind_values: Vec<Lane16>,
    /// Reusable scalar evaluation values of `bind_ops` for a uniform instance batch.
    pub(super) bind_scalars: Vec<f32>,
    /// Unique instance attribute slots referenced by `patches`, with their bound lane bits.
    pub(super) inst_slots: Vec<InstSlot>,
    /// True while `coefs` hold the last wide binding for `inst_slots`' lane-8 bits.
    pub(super) wide_lane_valid: bool,
    /// Lane in `coefs` holding each uniform coefficient: 0, 8, or `u8::MAX` for wide.
    pub(super) uniform_lane: u8,
    /// True while `coefs` hold the coefficients bound for `inst_slots`' lane-0 bits.
    pub(super) cache_valid: bool,
}

/// One per-instance attribute slot plus the bits last observed in its lane 0 and lane 8.
#[derive(Clone, Copy, Debug)]
pub(super) struct InstSlot {
    pub(super) slot: u16,
    pub(super) last_bits: u32,
    pub(super) wide_lane8: u32,
}

/// One `slot * coefs[coef]` term of a flat affine row; both indices fit `u16`.
#[derive(Clone, Copy, Debug)]
pub(super) struct AffineTerm {
    pub(super) slot: u16,
    pub(super) coef: u16,
}

/// One pure-affine output row: `coefs[bias] + sum(terms)` evaluated in term order.
/// Short rows keep their terms inline; long rows live in `VsFastPlan::affine_terms`.
#[derive(Clone, Copy, Debug)]
pub(super) struct AffineRow {
    pub(super) out_slot: u16,
    pub(super) bias: u16,
    pub(super) terms_start: u16,
    pub(super) len: u8,
    pub(super) terms: [AffineTerm; AFFINE_INLINE_TERMS],
}

/// Output slots holding the three components of one `normalize(vec3)` result.
#[derive(Clone, Copy, Debug)]
pub(super) struct NormGroup {
    pub(super) slots: [u16; 3],
}

/// One patched coefficient: `coefs[dst]` takes the value of bind tape slot `op`.
#[derive(Clone, Copy, Debug)]
pub(super) struct BindCoef {
    pub(super) dst: u32,
    pub(super) op: u16,
}

/// One step of the per-instance coefficient tape. Operands are earlier tape slots.
#[derive(Clone, Copy, Debug)]
pub(super) enum BindOp {
    /// A uniform-only folded constant.
    Const {
        value: f32,
    },
    /// `bias + sum(terms)` over the batch's instance attribute lanes.
    Affine {
        bias: f32,
        extra_start: u16,
        len: u8,
        terms: [CoefTerm; AFFINE_INLINE_TERMS],
    },
    Add {
        a: u16,
        b: u16,
    },
    Mul {
        a: u16,
        b: u16,
    },
    MulAdd {
        a: u16,
        b: u16,
        c: u16,
    },
    Div {
        a: u16,
        b: u16,
    },
    Sqrt {
        a: u16,
    },
    Neg {
        a: u16,
    },
}

/// Bind map state: coefficient not reachable from any root patch.
const UNNEEDED_SLOT: u16 = u16::MAX;
/// Bind map state: coefficient reachable from a root patch but not yet assigned a tape slot.
const MARKED_SLOT: u16 = u16::MAX - 1;

/// One 16-wide step of a prepared plan. Coefficients are pre-splatted, so a step is one
/// FMA with no register-file load and no dispatch.
#[derive(Clone, Copy, Debug)]
pub(super) enum Step {
    /// `reg[dst] = coefs[coef]`.
    Start { dst: u8, coef: u32 },
    /// `reg[dst] = input[slot].mul_add(coefs[k], coefs[bias])`, fusing a Start with its Lin.
    StartLin {
        dst: u8,
        slot: u16,
        k: u32,
        bias: u32,
    },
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
    coefs: &'a mut Vec<Lane16>,
    patches: &'a mut Vec<(u32, u32)>,
}

impl Builder<'_> {
    /// Appends one coefficient and returns its `coefs` index.
    fn push(&mut self, index: u32) -> u32 {
        let pool = self.pool;
        let coef = pool.get(index);
        let slot = self.coefs.len() as u32;
        // A per-instance form starts at its value with every instance scalar zero, so an
        // unbound plan still executes the right shape.
        let initial = if coef.is_affine() { coef.bias } else { 0.0 };
        self.coefs.push(Lane16::splat_f32(initial));
        if !coef.is_constant() {
            self.patches.push((slot, index));
        }
        slot
    }
}

/// One quad of a 16-lane register, with no runtime array-index panic site.
#[inline(always)]
pub(super) fn lane16_quad(lane: &Lane16, quad: usize) -> Lane4 {
    match quad {
        0 => lane.0[0],
        1 => lane.0[1],
        2 => lane.0[2],
        _ => lane.0[3],
    }
}

/// Writes one quad of a 16-lane register, with no runtime array-index panic site.
#[inline(always)]
pub(super) fn set_lane16_quad(lane: &mut Lane16, quad: usize, value: Lane4) {
    match quad {
        0 => lane.0[0] = value,
        1 => lane.0[1] = value,
        2 => lane.0[2] = value,
        _ => lane.0[3] = value,
    }
}

/// First lane of a quad as `f32`, avoiding a full quad extract on wasm.
#[inline(always)]
pub(super) fn lane4_lane0_f32(lane: Lane4) -> f32 {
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
pub(super) fn lane4_lane0_bits(lane: Lane4) -> u32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        core::arch::wasm32::i32x4_extract_lane::<0>(lane.0) as u32
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        lane.0[0]
    }
}

/// Scalar `a * b + c` matching `Lane4::mul_add` on every target.
#[inline(always)]
pub(super) fn scalar_mul_add(a: f32, b: f32, c: f32) -> f32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        lane4_lane0_f32(Lane4::splat_f32(a).mul_add(Lane4::splat_f32(b), Lane4::splat_f32(c)))
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        a.mul_add(b, c)
    }
}

/// Normalizes one uniform vec3 with the same `Lane4` ops the VM's `Norm3` uses.
#[inline(always)]
pub(super) fn normalize3_uniform(x: f32, y: f32, z: f32) -> (f32, f32, f32) {
    let (x, y, z) = (
        Lane4::splat_f32(x),
        Lane4::splat_f32(y),
        Lane4::splat_f32(z),
    );
    let length = x.mul(x).add(y.mul(y)).add(z.mul(z));
    let inv = length.max(Lane4::splat_f32(1e-8)).rsqrt();
    (
        lane4_lane0_f32(x.mul(inv)),
        lane4_lane0_f32(y.mul(inv)),
        lane4_lane0_f32(z.mul(inv)),
    )
}

/// Scalar square root matching `Lane4::sqrt` on every target.
#[inline(always)]
pub(super) fn scalar_sqrt(value: f32) -> f32 {
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        lane4_lane0_f32(Lane4::splat_f32(value).sqrt())
    }
    #[cfg(not(all(target_arch = "wasm32", target_feature = "simd128")))]
    {
        value.sqrt()
    }
}

/// True when every lane of `value` has bit pattern `bits`; NaN is never uniform.
#[cfg_attr(
    all(target_arch = "wasm32", target_feature = "simd128"),
    inline(always)
)]
#[cfg_attr(
    not(all(target_arch = "wasm32", target_feature = "simd128")),
    inline(never)
)]
pub(super) fn uniform_bits(value: &Lane16, bits: u32) -> bool {
    if (bits & 0x7fff_ffff) > 0x7f80_0000 {
        return false;
    }
    let diff = value.xor(Lane16::splat_f32(f32::from_bits(bits)));
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        !diff.0[0]
            .or(diff.0[1])
            .or(diff.0[2])
            .or(diff.0[3])
            .any_true()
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
pub(super) fn affine_term_uniform(
    coefs: &[Lane16],
    inputs: &[Lane16; MAX_ATTRIB_SLOTS],
    term: &AffineTerm,
    acc: Lane16,
    last_coef: usize,
    quad: usize,
) -> Lane16 {
    let input = inputs[usize::from(term.slot) & (MAX_ATTRIB_SLOTS - 1)];
    let coef = &coefs[usize::from(term.coef).min(last_coef)];
    let lane = if quad == 2 { coef.0[2] } else { coef.0[0] };
    input.mul_add(Lane16::splat_f32(lane4_lane0_f32(lane)), acc)
}

/// Applies one affine term using its full 16-lane coefficient.
#[inline(always)]
pub(super) fn affine_term_wide(
    coefs: &[Lane16],
    inputs: &[Lane16; MAX_ATTRIB_SLOTS],
    term: &AffineTerm,
    acc: Lane16,
    last_coef: usize,
) -> Lane16 {
    let input = inputs[usize::from(term.slot) & (MAX_ATTRIB_SLOTS - 1)];
    let coef = coefs[usize::from(term.coef).min(last_coef)];
    input.mul_add(coef, acc)
}

/// Evaluates one affine bind op from lane 0 of a uniform batch. On wasm one `Lane4` quad
/// matches `Lane16::mul_add` rounding; on host scalar `f32::mul_add` is the same value.
#[inline(always)]
pub(super) fn eval_affine_uniform(
    bias: f32,
    t: &[CoefTerm; AFFINE_INLINE_TERMS],
    extra_start: u16,
    len: usize,
    extra: &[CoefTerm],
    inputs: &[Lane16; MAX_ATTRIB_SLOTS],
) -> f32 {
    if len == 0 {
        return bias;
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    {
        let mut value = lane4_term(&t[0], inputs, Lane4::splat_f32(bias));
        if len > 1 {
            value = lane4_term(&t[1], inputs, value);
            if len > 2 {
                value = lane4_term(&t[2], inputs, value);
                if len > 3 {
                    value = lane4_term(&t[3], inputs, value);
                }
            }
            if len > AFFINE_INLINE_TERMS {
                let start = usize::from(extra_start);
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
        let mut value = scalar_term(&t[0], inputs, bias);
        if len > 1 {
            value = scalar_term(&t[1], inputs, value);
            if len > 2 {
                value = scalar_term(&t[2], inputs, value);
                if len > 3 {
                    value = scalar_term(&t[3], inputs, value);
                }
            }
            if len > AFFINE_INLINE_TERMS {
                let start = usize::from(extra_start);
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

/// Evaluates one affine bind op across all 16 lanes of a batch.
#[inline(always)]
pub(super) fn eval_affine_wide(
    bias: f32,
    t: &[CoefTerm; AFFINE_INLINE_TERMS],
    extra_start: u16,
    len: usize,
    extra: &[CoefTerm],
    inputs: &[Lane16; MAX_ATTRIB_SLOTS],
) -> Lane16 {
    if len == 0 {
        return Lane16::splat_f32(bias);
    }
    let mut value = wide_term(&t[0], inputs, Lane16::splat_f32(bias));
    if len > 1 {
        value = wide_term(&t[1], inputs, value);
        if len > 2 {
            value = wide_term(&t[2], inputs, value);
            if len > 3 {
                value = wide_term(&t[3], inputs, value);
            }
        }
        if len > AFFINE_INLINE_TERMS {
            let start = usize::from(extra_start);
            let count = len - AFFINE_INLINE_TERMS;
            if let Some(terms) = extra.get(start..start.saturating_add(count)) {
                for term in terms {
                    value = wide_term(term, inputs, value);
                }
            }
        }
    }
    value
}

/// Reads one scalar bind tape value, falling back to zero for an out-of-range slot.
#[inline(always)]
pub(super) fn bind_scalar(values: &[f32], index: u16) -> f32 {
    values.get(usize::from(index)).copied().unwrap_or(0.0)
}

/// Reads one wide bind tape value, falling back to zero for an out-of-range slot.
#[inline(always)]
pub(super) fn bind_lane16(values: &[Lane16], index: u16) -> Lane16 {
    values
        .get(usize::from(index))
        .copied()
        .unwrap_or_else(Lane16::zero)
}

/// Compiles a flat step sequence into affine rows and norm groups, clearing the buffers first.
/// Returns false when a step needs bilinear, non-zero register or partial-normalize semantics.
fn compile_affine(
    steps: &[Step],
    coef_count: usize,
    rows: &mut Vec<AffineRow>,
    long_rows: &mut Vec<AffineRow>,
    norm_groups: &mut Vec<NormGroup>,
    extra: &mut Vec<AffineTerm>,
) -> bool {
    rows.clear();
    long_rows.clear();
    norm_groups.clear();
    extra.clear();
    let ok = compile_affine_into(steps, coef_count, rows, long_rows, norm_groups, extra).is_some();
    if !ok {
        rows.clear();
        long_rows.clear();
        norm_groups.clear();
        extra.clear();
    }
    ok
}

/// Parses every step into rows and norm groups; any unsupported step returns `None`.
fn compile_affine_into(
    steps: &[Step],
    coef_count: usize,
    rows: &mut Vec<AffineRow>,
    long_rows: &mut Vec<AffineRow>,
    norm_groups: &mut Vec<NormGroup>,
    extra: &mut Vec<AffineTerm>,
) -> Option<()> {
    if coef_count > usize::from(u16::MAX) {
        return None;
    }
    let mut index = 0usize;
    while index < steps.len() {
        let mut terms0 = [AffineTerm { slot: 0, coef: 0 }; MAX_TERMS];
        let (bias0, len0) = parse_affine_poly(steps, &mut index, 0, &mut terms0)?;
        if let Some(Step::Store { slot, src: 0 }) = steps.get(index).copied() {
            index += 1;
            push_affine_row(rows, long_rows, extra, slot, bias0, &terms0, len0)?;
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
        let [Some(slot0), Some(slot1), Some(slot2)] = slots else {
            return None;
        };
        push_affine_row(rows, long_rows, extra, slot0, bias0, &terms0, len0)?;
        push_affine_row(rows, long_rows, extra, slot1, bias1, &terms1, len1)?;
        push_affine_row(rows, long_rows, extra, slot2, bias2, &terms2, len2)?;
        norm_groups.push(NormGroup {
            slots: [slot0, slot1, slot2],
        });
    }
    Some(())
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
        Step::StartLin {
            dst: d,
            slot,
            k,
            bias,
        } if d == dst => {
            *index += 1;
            *terms.get_mut(len)? = AffineTerm {
                slot,
                coef: u16::try_from(k).ok()?,
            };
            len += 1;
            bias
        }
        _ => return None,
    };
    while let Some(Step::Lin { dst: d, slot, coef }) = steps.get(*index).copied() {
        if d != dst {
            break;
        }
        *terms.get_mut(len)? = AffineTerm {
            slot,
            coef: u16::try_from(coef).ok()?,
        };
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
    /// Converts one symbolic feature polynomial into its compiled affine row.
    fn build_feature_row(
        builder: &mut Builder<'_>,
        poly: &Poly,
        terms: &[Term],
        extra: &mut Vec<AffineTerm>,
        out_slot: u16,
    ) -> Option<AffineRow> {
        let bias = u16::try_from(builder.push(poly.bias)).ok()?;
        let list = poly.terms(terms);
        let len = list.len();
        if len > MAX_TERMS {
            return None;
        }
        let mut inline_terms = [AffineTerm { slot: 0, coef: 0 }; AFFINE_INLINE_TERMS];
        let terms_start = if len > AFFINE_INLINE_TERMS {
            let start = u16::try_from(extra.len()).ok()?;
            for term in list {
                if term.b != NO_SLOT {
                    return None;
                }
                let coef = u16::try_from(builder.push(term.k)).ok()?;
                extra.push(AffineTerm { slot: term.a, coef });
            }
            start
        } else {
            for (index, term) in list.iter().enumerate() {
                if term.b != NO_SLOT {
                    return None;
                }
                let coef = u16::try_from(builder.push(term.k)).ok()?;
                inline_terms[index] = AffineTerm { slot: term.a, coef };
            }
            0
        };
        Some(AffineRow {
            out_slot,
            bias,
            terms_start,
            len: len as u8,
            terms: inline_terms,
        })
    }

    /// Lays out one affine emission per stored output slot, reusing every scratch buffer.
    fn build_into(scratch: &mut VsFastScratch) -> Option<Self> {
        let VsFastScratch {
            arena,
            terms,
            stores,
            steps,
            coefs: pool,
            plan_coefs,
            patches,
            affine_rows,
            affine_long_rows,
            norm_groups,
            features,
            raw_feature_stores,
            affine_terms,
            inst_slots,
            bind_coefs,
            bind_ops,
            bind_terms,
            bind_values,
            bind_scalars,
            bind_map,
            bind_work,
            feature_defs,
            regs: _,
        } = scratch;
        steps.clear();
        plan_coefs.clear();
        patches.clear();
        affine_rows.clear();
        affine_long_rows.clear();
        norm_groups.clear();
        features.clear();
        raw_feature_stores.clear();
        affine_terms.clear();
        inst_slots.clear();
        bind_coefs.clear();
        bind_ops.clear();
        bind_terms.clear();
        bind_map.clear();
        bind_work.clear();
        let mut builder = Builder {
            pool,
            coefs: plan_coefs,
            patches,
        };
        if feature_defs.len() > MAX_FEATURES {
            return None;
        }
        for (index, def) in feature_defs.iter().enumerate() {
            let row = Self::build_feature_row(
                &mut builder,
                &def.poly,
                terms.as_slice(),
                affine_terms,
                index as u16,
            )?;
            features.push(Feature {
                kind: def.kind,
                row,
            });
        }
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
                    Self::emit(arena, terms, value, 0, steps, &mut builder)?;
                    last_norm = None;
                    0
                }
                Value::Norm { src, comp } => {
                    if last_norm != Some(*src) {
                        Self::emit(arena, terms, value, 0, steps, &mut builder)?;
                        last_norm = Some(*src);
                    }
                    *comp
                }
                Value::RawFeature(feat) => {
                    raw_feature_stores.push((slot, *feat));
                    written |= 1u128 << slot;
                    continue;
                }
            };
            steps.push(Step::Store {
                slot,
                src: component,
            });
            written |= 1u128 << slot;
        }
        let pure_affine = compile_affine(
            steps.as_slice(),
            plan_coefs.len(),
            affine_rows,
            affine_long_rows,
            norm_groups,
            affine_terms,
        );
        // A feature plan evaluates affine rows only; bilinear steps would read feature slots as
        // attributes on the general path, so let the VM keep such a stage.
        if !pure_affine && !features.is_empty() {
            return None;
        }
        Self::build_bind(
            pool,
            patches.as_slice(),
            inst_slots,
            bind_coefs,
            bind_ops,
            bind_terms,
            bind_map,
            bind_work,
        )?;
        bind_values.resize(bind_ops.len(), Lane16::zero());
        bind_scalars.resize(bind_ops.len(), 0.0);
        Some(Self {
            steps: core::mem::take(steps),
            coefs: core::mem::take(plan_coefs),
            patches: core::mem::take(patches),
            written,
            affine_rows: core::mem::take(affine_rows),
            affine_long_rows: core::mem::take(affine_long_rows),
            norm_groups: core::mem::take(norm_groups),
            features: core::mem::take(features),
            raw_feature_stores: core::mem::take(raw_feature_stores),
            affine_terms: core::mem::take(affine_terms),
            pure_affine,
            bind_coefs: core::mem::take(bind_coefs),
            bind_ops: core::mem::take(bind_ops),
            bind_terms: core::mem::take(bind_terms),
            bind_values: core::mem::take(bind_values),
            bind_scalars: core::mem::take(bind_scalars),
            inst_slots: core::mem::take(inst_slots),
            wide_lane_valid: false,
            uniform_lane: 0,
            cache_valid: false,
        })
    }

    /// Compiles the reachable coefficient graph into a bind tape and its root patches.
    #[allow(clippy::too_many_arguments)]
    fn build_bind(
        pool: &CoefPool,
        patches: &[(u32, u32)],
        inst_slots: &mut Vec<InstSlot>,
        bind_coefs: &mut Vec<BindCoef>,
        bind_ops: &mut Vec<BindOp>,
        bind_terms: &mut Vec<CoefTerm>,
        bind_map: &mut Vec<u16>,
        bind_work: &mut Vec<u32>,
    ) -> Option<()> {
        let pool_len = pool.coefs.len();
        if pool_len >= usize::from(MARKED_SLOT) {
            return None;
        }
        bind_map.clear();
        bind_map.resize(pool_len, UNNEEDED_SLOT);
        for &(_, pool_index) in patches.iter() {
            Self::mark_needed(pool, pool_index, bind_map, bind_work)?;
        }
        let mut seen_slots = 0u64;
        for index in 0..pool_len {
            if bind_map.get(index).copied() != Some(MARKED_SLOT) {
                continue;
            }
            let coef = pool.get(index as u32);
            if coef.is_affine() {
                for term in coef.terms() {
                    let bit = 1u64 << (usize::from(term.slot) & 63);
                    if seen_slots & bit == 0 {
                        seen_slots |= bit;
                        inst_slots.push(InstSlot {
                            slot: term.slot,
                            last_bits: 0,
                            wide_lane8: 0,
                        });
                    }
                }
            }
            let op_index = u16::try_from(bind_ops.len()).ok()?;
            let bind_op = match coef.expr {
                CoefExpr::Affine => {
                    if coef.len == 0 {
                        BindOp::Const { value: coef.bias }
                    } else {
                        let form_terms = coef.terms();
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
                        BindOp::Affine {
                            bias: coef.bias,
                            extra_start,
                            len: form_terms.len() as u8,
                            terms: inline_terms,
                        }
                    }
                }
                CoefExpr::Add { a, b } => BindOp::Add {
                    a: Self::mapped_operand(bind_map, a)?,
                    b: Self::mapped_operand(bind_map, b)?,
                },
                CoefExpr::Mul { a, b } => BindOp::Mul {
                    a: Self::mapped_operand(bind_map, a)?,
                    b: Self::mapped_operand(bind_map, b)?,
                },
                CoefExpr::MulAdd { a, b, c } => BindOp::MulAdd {
                    a: Self::mapped_operand(bind_map, a)?,
                    b: Self::mapped_operand(bind_map, b)?,
                    c: Self::mapped_operand(bind_map, c)?,
                },
                CoefExpr::Div { a, b } => BindOp::Div {
                    a: Self::mapped_operand(bind_map, a)?,
                    b: Self::mapped_operand(bind_map, b)?,
                },
                CoefExpr::Sqrt { a } => BindOp::Sqrt {
                    a: Self::mapped_operand(bind_map, a)?,
                },
                CoefExpr::Neg { a } => BindOp::Neg {
                    a: Self::mapped_operand(bind_map, a)?,
                },
            };
            bind_ops.push(bind_op);
            if let Some(cell) = bind_map.get_mut(index) {
                *cell = op_index;
            }
        }
        for &(dst, pool_index) in patches.iter() {
            let op = Self::mapped_operand(bind_map, pool_index)?;
            bind_coefs.push(BindCoef { dst, op });
        }
        Some(())
    }

    /// Marks every coefficient reachable from `start` in `bind_map` and `bind_work`.
    fn mark_needed(
        pool: &CoefPool,
        start: u32,
        bind_map: &mut [u16],
        bind_work: &mut Vec<u32>,
    ) -> Option<()> {
        Self::mark_operand(bind_map, bind_work, start)?;
        while let Some(index) = bind_work.pop() {
            let coef = pool.get(index);
            match coef.expr {
                CoefExpr::Affine => {}
                CoefExpr::Add { a, b } | CoefExpr::Mul { a, b } | CoefExpr::Div { a, b } => {
                    Self::mark_operand(bind_map, bind_work, a)?;
                    Self::mark_operand(bind_map, bind_work, b)?;
                }
                CoefExpr::MulAdd { a, b, c } => {
                    Self::mark_operand(bind_map, bind_work, a)?;
                    Self::mark_operand(bind_map, bind_work, b)?;
                    Self::mark_operand(bind_map, bind_work, c)?;
                }
                CoefExpr::Sqrt { a } | CoefExpr::Neg { a } => {
                    Self::mark_operand(bind_map, bind_work, a)?;
                }
            }
        }
        Some(())
    }

    /// Marks one coefficient index needed unless it is already marked or assigned.
    fn mark_operand(bind_map: &mut [u16], bind_work: &mut Vec<u32>, index: u32) -> Option<()> {
        let cell = bind_map.get_mut(index as usize)?;
        if *cell == UNNEEDED_SLOT {
            *cell = MARKED_SLOT;
            bind_work.push(index);
        }
        Some(())
    }

    /// Maps a pool index to its assigned bind tape slot.
    fn mapped_operand(bind_map: &[u16], pool_index: u32) -> Option<u16> {
        let value = bind_map.get(pool_index as usize).copied()?;
        if value < MARKED_SLOT {
            Some(value)
        } else {
            None
        }
    }

    /// Emits `arena[idx]` into plan registers starting at `reg`.
    fn emit(
        arena: &[Value],
        terms: &[Term],
        idx: u32,
        reg: u8,
        steps: &mut Vec<Step>,
        builder: &mut Builder<'_>,
    ) -> Option<()> {
        match arena.get(idx as usize)? {
            Value::Poly(poly) => {
                let bias = builder.push(poly.bias);
                let mut poly_terms = poly.terms(terms).iter();
                match poly_terms.next() {
                    Some(term) if term.b == NO_SLOT => {
                        let k = builder.push(term.k);
                        steps.push(Step::StartLin {
                            dst: reg,
                            slot: term.a,
                            k,
                            bias,
                        });
                    }
                    Some(term) => {
                        let coef = builder.push(term.k);
                        steps.push(Step::Start {
                            dst: reg,
                            coef: bias,
                        });
                        steps.push(Step::Bil {
                            dst: reg,
                            a: term.a,
                            b: term.b,
                            coef,
                        });
                    }
                    None => steps.push(Step::Start {
                        dst: reg,
                        coef: bias,
                    }),
                }
                for term in poly_terms {
                    let coef = builder.push(term.k);
                    if term.b == NO_SLOT {
                        steps.push(Step::Lin {
                            dst: reg,
                            slot: term.a,
                            coef,
                        });
                    } else {
                        steps.push(Step::Bil {
                            dst: reg,
                            a: term.a,
                            b: term.b,
                            coef,
                        });
                    }
                }
                Some(())
            }
            Value::Norm { src, .. } => {
                for (lane, source) in src.iter().enumerate() {
                    Self::emit(arena, terms, *source, reg + lane as u8, steps, builder)?;
                }
                steps.push(Step::Norm { dst: reg, src: reg });
                Some(())
            }
            Value::RawFeature(_) => None,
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

    /// Number of nonlinear feature rows evaluated before the affine rows, for cost reporting.
    pub fn feature_count(&self) -> usize {
        self.features.len()
    }

    /// Coefficients `bind_lanes` recomputes per batch, for tests and cost reporting.
    pub fn bound_coefficient_count(&self) -> usize {
        self.patches.len()
    }
}
