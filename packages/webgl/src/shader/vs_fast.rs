// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Vertex-shader fast kernel: affine-in-attributes IR evaluated 16-wide. `detect` accepts
//! straight-line stages whose outputs are low-degree polynomials over attribute slots with
//! uniform coefficients; `prepare` folds uniforms once per draw into sparse 16-wide FMA steps.
//! A `divisor > 0` attribute folds into a bound coefficient, including dot/divide expressions.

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

/// One `k * instance_attr_scalar` term of a folded coefficient.
#[derive(Clone, Copy, Debug, PartialEq)]
struct CoefTerm {
    slot: u16,
    k: f32,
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
        f32_bits_eq(self.bias, other.bias)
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
    };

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
    if bits == 0x8000_0000 { 0 } else { bits }
}

/// Hashes a coefficient's active fields; nonlinear nodes hash their operands.
fn coef_hash(coef: &Coef) -> u64 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64;
    match coef.expr {
        CoefExpr::Affine => {
            hash = hash_word(hash, 0);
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
struct CoefPool {
    coefs: Vec<Coef>,
    table: Vec<u32>,
    expr_nodes: usize,
}

impl Default for CoefPool {
    fn default() -> Self {
        let mut pool = Self { coefs: Vec::new(), table: vec![EMPTY_SLOT; 256], expr_nodes: 0 };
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
        let Some(coef) = self.coefs.get(index as usize) else { return };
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
        loop {
            let Some(&entry) = self.table.get(slot) else { break };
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
    fn constant(&mut self, bias: f32) -> u32 {
        let mut coef = Coef::ZERO;
        coef.bias = bias;
        self.intern_candidate(coef)
    }

    /// One per-instance attribute scalar, read as a coefficient.
    #[inline(never)]
    fn symbol(&mut self, slot: u16) -> u32 {
        let mut coef = Coef::ZERO;
        coef.terms[0] = CoefTerm { slot, k: 1.0 };
        coef.len = 1;
        self.intern_candidate(coef)
    }

    /// The folded value of a uniform-only coefficient.
    fn const_value(&self, index: u32) -> Option<f32> {
        let coef = self.get(index);
        coef.is_constant().then_some(coef.bias)
    }

    #[inline(never)]
    fn add(&mut self, a: u32, b: u32) -> Option<u32> {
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
    fn neg(&mut self, a: u32) -> Option<u32> {
        let ca = *self.get(a);
        if ca.is_affine() {
            let mut out = Coef::ZERO;
            out.neg_into(&ca);
            return Some(self.intern_candidate(out));
        }
        self.expr(CoefExpr::Neg { a })
    }

    #[inline(never)]
    fn mul(&mut self, a: u32, b: u32) -> Option<u32> {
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
    fn div(&mut self, a: u32, b: u32) -> Option<u32> {
        let (ca, cb) = (*self.get(a), *self.get(b));
        if ca.is_constant() && cb.is_constant() {
            return Some(self.constant(ca.bias / cb.bias));
        }
        if cb.is_constant() && cb.bias == 1.0 {
            return Some(a);
        }
        self.expr(CoefExpr::Div { a, b })
    }

    #[inline(never)]
    fn mul_add(&mut self, a: u32, b: u32, c: u32) -> Option<u32> {
        let (ca, cb, cc) = (*self.get(a), *self.get(b), *self.get(c));
        if ca.is_constant() && cb.is_constant() && cc.is_constant() {
            return Some(self.constant(scalar_mul_add(ca.bias, cb.bias, cc.bias)));
        }
        self.expr(CoefExpr::MulAdd { a, b, c })
    }

    #[inline(never)]
    fn sqrt(&mut self, a: u32) -> Option<u32> {
        let ca = *self.get(a);
        if ca.is_constant() {
            return Some(self.constant(scalar_sqrt(ca.bias)));
        }
        self.expr(CoefExpr::Sqrt { a })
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

/// `bias + sum(terms)`: an attribute-affine value whose coefficients are `Coef` pool indices
/// and whose terms live in the evaluator's reusable term arena.
#[derive(Clone, Copy, Debug, Default)]
struct Poly {
    bias: u32,
    terms_start: u32,
    terms_len: u8,
}

impl Poly {
    fn empty(bias: u32) -> Self {
        Self { bias, terms_start: 0, terms_len: 0 }
    }

    fn is_terms_empty(&self) -> bool {
        self.terms_len == 0
    }

    fn terms<'a>(&self, arena: &'a [Term]) -> &'a [Term] {
        let start = self.terms_start as usize;
        let len = usize::from(self.terms_len);
        arena.get(start..start.saturating_add(len)).unwrap_or(&[])
    }
}

/// A value that reads no attribute, so every op on it folds at prepare time.
fn constant_poly(coefs: &mut CoefPool, bias: f32) -> Poly {
    Poly::empty(coefs.constant(bias))
}

/// One value in the evaluator's arena. Values are immutable once pushed, so a register
/// assignment is a cheap index copy and shared subexpressions cost nothing to duplicate.
#[derive(Clone, Debug)]
enum Value {
    /// Affine or bilinear polynomial over attribute slots and earlier features.
    Poly(Poly),
    /// One component of `normalize(vec3)`; `src` holds the three source values.
    Norm { src: [u32; 3], comp: u8 },
}

/// Nonlinear per-vertex operation a plan evaluates once per batch over an affine feature input.
#[derive(Clone, Copy, Debug, PartialEq)]
enum FeatureKind {
    Sin,
    Cos,
    Trunc,
    Clamp { lo: f32, hi: f32 },
}

/// Symbolic recipe of one nonlinear feature: its affine input and the op applied to it.
#[derive(Clone, Copy, Debug)]
struct FeatureDef {
    kind: FeatureKind,
    poly: Poly,
}

/// One compiled feature row in a plan, evaluated before the affine output rows that read it.
#[derive(Clone, Copy, Debug)]
struct Feature {
    kind: FeatureKind,
    row: AffineRow,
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
    fn evaluate(&self, uniforms: &[f32], inst_attr_mask: u64) -> Option<()> {
        let mut scratch = VsFastScratch::default();
        self.evaluate_into(uniforms, inst_attr_mask, &mut scratch)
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
    /// `(coefs index, pool coefficient index)` for every coefficient `bind_lanes` rewrites.
    patches: Vec<(u32, u32)>,
    /// Slots the plan writes; every other slot stays zero, as `ShaderVm::exec_vertex` leaves it.
    written: u128,
    /// Flat rows with at most four terms, in store order; empty for bilinear or normalize plans.
    affine_rows: Vec<AffineRow>,
    /// Pure-affine rows with more than four terms, evaluated by an outlined helper.
    affine_long_rows: Vec<AffineRow>,
    /// `normalize(vec3)` groups whose three source rows were stored into `slots`.
    norm_groups: Vec<NormGroup>,
    /// Nonlinear features evaluated before the affine rows that read their slots.
    features: Vec<Feature>,
    /// All terms of each long row, indexed by `AffineRow::terms_start`.
    affine_terms: Vec<AffineTerm>,
    /// True when every step compiled into rows and norm groups, so `exec_16` skips the switch.
    pure_affine: bool,
    /// Root patches from the bind tape into `coefs`, in `patches` order.
    bind_coefs: Vec<BindCoef>,
    /// Bind tape steps in operand order, evaluated once per batch before the roots are copied.
    bind_ops: Vec<BindOp>,
    /// Terms past the inline four of each affine bind op, indexed by `extra_start`.
    bind_terms: Vec<CoefTerm>,
    /// Reusable wide evaluation values of `bind_ops`, indexed by bind op.
    bind_values: Vec<Lane16>,
    /// Reusable scalar evaluation values of `bind_ops` for a uniform instance batch.
    bind_scalars: Vec<f32>,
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

/// One patched coefficient: `coefs[dst]` takes the value of bind tape slot `op`.
#[derive(Clone, Copy, Debug)]
struct BindCoef {
    dst: u32,
    op: u16,
}

/// One step of the per-instance coefficient tape. Operands are earlier tape slots.
#[derive(Clone, Copy, Debug)]
enum BindOp {
    /// A uniform-only folded constant.
    Const { value: f32 },
    /// `bias + sum(terms)` over the batch's instance attribute lanes.
    Affine {
        bias: f32,
        extra_start: u16,
        len: u8,
        terms: [CoefTerm; AFFINE_INLINE_TERMS],
    },
    Add { a: u16, b: u16 },
    Mul { a: u16, b: u16 },
    MulAdd { a: u16, b: u16, c: u16 },
    Div { a: u16, b: u16 },
    Sqrt { a: u16 },
    Neg { a: u16 },
}

/// Bind map state: coefficient not reachable from any root patch.
const UNNEEDED_SLOT: u16 = u16::MAX;
/// Bind map state: coefficient reachable from a root patch but not yet assigned a tape slot.
const MARKED_SLOT: u16 = u16::MAX - 1;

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

/// Scalar `a * b + c` matching `Lane4::mul_add` on every target.
#[inline(always)]
fn scalar_mul_add(a: f32, b: f32, c: f32) -> f32 {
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
fn normalize3_uniform(x: f32, y: f32, z: f32) -> (f32, f32, f32) {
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
fn scalar_sqrt(value: f32) -> f32 {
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
fn affine_term_wide(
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
fn eval_affine_uniform(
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
fn eval_affine_wide(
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
fn bind_scalar(values: &[f32], index: u16) -> f32 {
    values.get(usize::from(index)).copied().unwrap_or(0.0)
}

/// Reads one wide bind tape value, falling back to zero for an out-of-range slot.
#[inline(always)]
fn bind_lane16(values: &[Lane16], index: u16) -> Lane16 {
    values.get(usize::from(index)).copied().unwrap_or_else(Lane16::zero)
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
        let [Some(slot0), Some(slot1), Some(slot2)] = slots else { return None };
        push_affine_row(rows, long_rows, extra, slot0, bias0, &terms0, len0)?;
        push_affine_row(rows, long_rows, extra, slot1, bias1, &terms1, len1)?;
        push_affine_row(rows, long_rows, extra, slot2, bias2, &terms2, len2)?;
        norm_groups.push(NormGroup { slots: [slot0, slot1, slot2] });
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
            };
            steps.push(Step::Store { slot, src: component });
            written |= 1u128 << slot;
        }
        drop(builder);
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
                        inst_slots.push(InstSlot { slot: term.slot, last_bits: 0, wide_lane8: 0 });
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
                CoefExpr::Sqrt { a } => {
                    BindOp::Sqrt { a: Self::mapped_operand(bind_map, a)? }
                }
                CoefExpr::Neg { a } => BindOp::Neg { a: Self::mapped_operand(bind_map, a)? },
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
    fn mark_operand(
        bind_map: &mut [u16],
        bind_work: &mut Vec<u32>,
        index: u32,
    ) -> Option<()> {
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
                        steps.push(Step::StartLin { dst: reg, slot: term.a, k, bias });
                    }
                    Some(term) => {
                        let coef = builder.push(term.k);
                        steps.push(Step::Start { dst: reg, coef: bias });
                        steps.push(Step::Bil { dst: reg, a: term.a, b: term.b, coef });
                    }
                    None => steps.push(Step::Start { dst: reg, coef: bias }),
                }
                for term in poly_terms {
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
                    Self::emit(arena, terms, *source, reg + lane as u8, steps, builder)?;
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
                if self.pure_affine && self.affine_long_rows.is_empty() && self.features.is_empty()
                {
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
        let Self {
            coefs,
            bind_coefs,
            bind_ops,
            bind_terms,
            bind_scalars,
            uniform_lane,
            wide_lane_valid,
            ..
        } = self;
        *uniform_lane = 0;
        *wide_lane_valid = false;
        for (index, op) in bind_ops.iter().enumerate() {
            let values = bind_scalars.as_slice();
            let value = match *op {
                BindOp::Const { value } => value,
                BindOp::Affine { bias, extra_start, len, terms } => eval_affine_uniform(
                    bias,
                    &terms,
                    extra_start,
                    usize::from(len),
                    bind_terms,
                    inputs,
                ),
                BindOp::Add { a, b } => bind_scalar(values, a) + bind_scalar(values, b),
                BindOp::Mul { a, b } => bind_scalar(values, a) * bind_scalar(values, b),
                BindOp::MulAdd { a, b, c } => scalar_mul_add(
                    bind_scalar(values, a),
                    bind_scalar(values, b),
                    bind_scalar(values, c),
                ),
                BindOp::Div { a, b } => bind_scalar(values, a) / bind_scalar(values, b),
                BindOp::Sqrt { a } => scalar_sqrt(bind_scalar(values, a)),
                BindOp::Neg { a } => -bind_scalar(values, a),
            };
            if let Some(slot) = bind_scalars.get_mut(index) {
                *slot = value;
            }
        }
        let values = bind_scalars.as_slice();
        for coef in bind_coefs.iter() {
            let value = bind_scalar(values, coef.op);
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
        let Self { coefs, bind_coefs, bind_ops, bind_terms, bind_values, .. } = self;
        for (index, op) in bind_ops.iter().enumerate() {
            let values = bind_values.as_slice();
            let value = match *op {
                BindOp::Const { value } => Lane16::splat_f32(value),
                BindOp::Affine { bias, extra_start, len, terms } => eval_affine_wide(
                    bias,
                    &terms,
                    extra_start,
                    usize::from(len),
                    bind_terms,
                    inputs,
                ),
                BindOp::Add { a, b } => {
                    bind_lane16(values, a).add(bind_lane16(values, b))
                }
                BindOp::Mul { a, b } => {
                    bind_lane16(values, a).mul(bind_lane16(values, b))
                }
                BindOp::MulAdd { a, b, c } => bind_lane16(values, a).mul_add(
                    bind_lane16(values, b),
                    bind_lane16(values, c),
                ),
                BindOp::Div { a, b } => {
                    bind_lane16(values, a).div(bind_lane16(values, b))
                }
                BindOp::Sqrt { a } => bind_lane16(values, a).sqrt(),
                BindOp::Neg { a } => bind_lane16(values, a).neg(),
            };
            if let Some(slot) = bind_values.get_mut(index) {
                *slot = value;
            }
        }
        let values = bind_values.as_slice();
        for coef in bind_coefs.iter() {
            let value = bind_lane16(values, coef.op);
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

    /// Number of nonlinear feature rows evaluated before the affine rows, for cost reporting.
    pub fn feature_count(&self) -> usize {
        self.features.len()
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
            let last_coef = self.coefs.len() - 1;
            if !self.features.is_empty() {
                type ExecRows = fn(&VsFastPlan, &[Lane16; MAX_ATTRIB_SLOTS], &mut [Lane16], usize);
                const EXEC_ROWS: [ExecRows; 2] =
                    [VsFastPlan::exec_affine_rows_plain, VsFastPlan::exec_feature_rows];
                EXEC_ROWS[usize::from(!self.features.is_empty())](
                    self, inputs, outputs, last_coef,
                );
            } else {
                self.exec_affine_rows_plain(inputs, outputs, last_coef);
            }
            if !self.norm_groups.is_empty() {
                self.exec_norm_groups(outputs);
            }
            return;
        }
        self.exec_16_general(inputs, outputs);
    }

    /// Evaluates plain affine rows without nonlinear feature slots.
    #[inline(always)]
    fn exec_affine_rows_plain(
        &self,
        inputs: &[Lane16; MAX_ATTRIB_SLOTS],
        outputs: &mut [Lane16],
        last_coef: usize,
    ) {
        if self.uniform_lane == u8::MAX {
            self.exec_affine_rows_wide(inputs, outputs, last_coef);
        } else {
            let quad = if self.uniform_lane == 8 { 2 } else { 0 };
            self.exec_affine_rows_uniform(inputs, outputs, last_coef, quad);
        }
        if !self.affine_long_rows.is_empty() {
            self.exec_affine_long(inputs, outputs);
        }
    }

    /// Reads one row term from the attribute inputs or an earlier computed feature.
    #[inline(always)]
    fn row_term_value(
        slot: u16,
        inputs: &[Lane16; MAX_ATTRIB_SLOTS],
        features: &[Lane16; MAX_FEATURES],
    ) -> Lane16 {
        if slot & FEATURE_BIT != 0 {
            features[usize::from(slot & !FEATURE_BIT) & (MAX_FEATURES - 1)]
        } else {
            inputs[usize::from(slot) & (MAX_ATTRIB_SLOTS - 1)]
        }
    }

    /// Evaluates one affine row reading attributes and computed feature slots.
    #[inline(always)]
    fn eval_feature_row(
        &self,
        row: &AffineRow,
        inputs: &[Lane16; MAX_ATTRIB_SLOTS],
        features: &[Lane16; MAX_FEATURES],
        last_coef: usize,
    ) -> Lane16 {
        let mut acc = self.coefs[usize::from(row.bias).min(last_coef)];
        let count = usize::from(row.len);
        if count <= AFFINE_INLINE_TERMS {
            if count > 0 {
                let term = row.terms[0];
                let input = Self::row_term_value(term.slot, inputs, features);
                let coef = self.coefs[usize::from(term.coef).min(last_coef)];
                acc = input.mul_add(coef, acc);
            }
            if count > 1 {
                let term = row.terms[1];
                let input = Self::row_term_value(term.slot, inputs, features);
                let coef = self.coefs[usize::from(term.coef).min(last_coef)];
                acc = input.mul_add(coef, acc);
            }
            if count > 2 {
                let term = row.terms[2];
                let input = Self::row_term_value(term.slot, inputs, features);
                let coef = self.coefs[usize::from(term.coef).min(last_coef)];
                acc = input.mul_add(coef, acc);
            }
            if count > 3 {
                let term = row.terms[3];
                let input = Self::row_term_value(term.slot, inputs, features);
                let coef = self.coefs[usize::from(term.coef).min(last_coef)];
                acc = input.mul_add(coef, acc);
            }
            return acc;
        }
        let start = usize::from(row.terms_start);
        if let Some(terms) = self.affine_terms.get(start..start.saturating_add(count)) {
            for term in terms {
                let input = Self::row_term_value(term.slot, inputs, features);
                let coef = self.coefs[usize::from(term.coef).min(last_coef)];
                acc = input.mul_add(coef, acc);
            }
        }
        acc
    }

    /// Applies `sin` to one feature lane batch.
    #[inline(never)]
    fn apply_feature_sin(_kind: FeatureKind, value: Lane16) -> Lane16 {
        value.sin()
    }

    /// Applies `cos` to one feature lane batch.
    #[inline(never)]
    fn apply_feature_cos(_kind: FeatureKind, value: Lane16) -> Lane16 {
        value.cos()
    }

    /// Applies `trunc` to one feature lane batch.
    #[inline(never)]
    fn apply_feature_trunc(_kind: FeatureKind, value: Lane16) -> Lane16 {
        value.trunc()
    }

    /// Applies `clamp` to one feature lane batch.
    #[inline(never)]
    fn apply_feature_clamp(kind: FeatureKind, value: Lane16) -> Lane16 {
        let FeatureKind::Clamp { lo, hi } = kind else {
            return value;
        };
        value.max(Lane16::splat_f32(lo)).min(Lane16::splat_f32(hi))
    }

    /// Evaluates feature rows, then the affine rows and long rows that read them.
    #[inline(never)]
    fn exec_feature_rows(
        &self,
        inputs: &[Lane16; MAX_ATTRIB_SLOTS],
        outputs: &mut [Lane16],
        last_coef: usize,
    ) {
        type ApplyFeature = fn(FeatureKind, Lane16) -> Lane16;
        const APPLY: [ApplyFeature; 4] = [
            VsFastPlan::apply_feature_sin,
            VsFastPlan::apply_feature_cos,
            VsFastPlan::apply_feature_trunc,
            VsFastPlan::apply_feature_clamp,
        ];
        let mut feature_values = [Lane16::zero(); MAX_FEATURES];
        for (index, feature) in self.features.iter().enumerate() {
            if index >= MAX_FEATURES {
                break;
            }
            let value = self.eval_feature_row(&feature.row, inputs, &feature_values, last_coef);
            let tag = match feature.kind {
                FeatureKind::Sin => 0,
                FeatureKind::Cos => 1,
                FeatureKind::Trunc => 2,
                FeatureKind::Clamp { .. } => 3,
            };
            feature_values[index] = APPLY[tag](feature.kind, value);
        }
        for row in self.affine_rows.iter().chain(self.affine_long_rows.iter()) {
            let value = self.eval_feature_row(row, inputs, &feature_values, last_coef);
            if let Some(out) = outputs.get_mut(usize::from(row.out_slot)) {
                *out = value;
            }
        }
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
                    last_coef,
                );
            }
            if count > 1 {
                acc = affine_term_wide(
                    &self.coefs,
                    inputs,
                    &row.terms[1],
                    acc,
                    last_coef,
                );
            }
            if count > 2 {
                acc = affine_term_wide(
                    &self.coefs,
                    inputs,
                    &row.terms[2],
                    acc,
                    last_coef,
                );
            }
            if count > 3 {
                acc = affine_term_wide(
                    &self.coefs,
                    inputs,
                    &row.terms[3],
                    acc,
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
    terms: &'a mut Vec<Term>,
    /// Register file: an arena index per register, or `None` before its first write.
    regs: &'a mut Vec<Option<u32>>,
    const_pool: &'a [u32],
    /// Attribute slots whose `divisor > 0` value is constant across one instance.
    inst_attr_mask: u64,
    /// Nonlinear feature recipes created in evaluation order, each reading earlier features.
    features: &'a mut Vec<FeatureDef>,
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
        self.poly(reg).filter(|poly| poly.is_terms_empty()).map(|poly| poly.bias)
    }

    /// The value of `reg` when it reads neither a per-vertex nor a per-instance attribute.
    fn const_value(&self, reg: u16, coefs: &CoefPool) -> Option<f32> {
        coefs.const_value(self.constant(reg)?)
    }

    /// Pushes one nonlinear feature over an affine polynomial and returns its linear value.
    fn feature(&mut self, kind: FeatureKind, poly: Poly, coefs: &mut CoefPool) -> Option<u32> {
        let index = self.features.len();
        if index >= MAX_FEATURES {
            return None;
        }
        if poly.terms(self.terms).iter().any(|term| term.b != NO_SLOT) {
            return None;
        }
        self.features.push(FeatureDef { kind, poly });
        let slot = FEATURE_BIT | index as u16;
        let bias = coefs.constant(0.0);
        let k = coefs.constant(1.0);
        let terms_start = u32::try_from(self.terms.len()).ok()?;
        self.terms.push(Term {
            a: slot,
            b: NO_SLOT,
            k,
        });
        Some(self.push(Value::Poly(Poly {
            bias,
            terms_start,
            terms_len: 1,
        })))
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
                let (pa, pb, pc) = (*self.poly(a)?, *self.poly(b)?, *self.poly(c)?);
                let value = poly_mul_add(coefs, self.terms, &pa, &pb, &pc)?;
                let idx = self.push(Value::Poly(value));
                self.set(dst, idx);
            }
            Op::Neg { dst, src } => {
                let poly = *self.poly(src)?;
                let value = poly_neg(coefs, self.terms, &poly)?;
                let idx = self.push(Value::Poly(value));
                self.set(dst, idx);
            }
            Op::Sqrt { dst, src } => {
                let poly = *self.poly(src)?;
                if !poly.is_terms_empty() {
                    return None;
                }
                let bias = coefs.sqrt(poly.bias)?;
                let idx = self.push(Value::Poly(Poly::empty(bias)));
                self.set(dst, idx);
            }
            Op::Sin { dst, src } => {
                let idx = self.unary(VecUnOp::Sin, src, coefs)?;
                self.set(dst, idx);
            }
            Op::Cos { dst, src } => {
                let idx = self.unary(VecUnOp::Cos, src, coefs)?;
                self.set(dst, idx);
            }
            Op::Trunc { dst, src } => {
                let poly = *self.poly(src)?;
                if poly.is_terms_empty() {
                    if let Some(value) = coefs.const_value(poly.bias) {
                        let value = Lane16::splat_f32(value).trunc().to_array()[0];
                        let idx = self.push(Value::Poly(constant_poly(coefs, value)));
                        self.set(dst, idx);
                        return Some(());
                    }
                }
                let idx = self.feature(FeatureKind::Trunc, poly, coefs)?;
                self.set(dst, idx);
            }
            Op::Clamp { dst, x, lo, hi } => {
                let (lo, hi) = (self.const_value(lo, coefs)?, self.const_value(hi, coefs)?);
                let poly = *self.poly(x)?;
                if poly.is_terms_empty() {
                    if let Some(value) = coefs.const_value(poly.bias) {
                        let value = Lane16::splat_f32(value)
                            .max(Lane16::splat_f32(lo))
                            .min(Lane16::splat_f32(hi))
                            .to_array()[0];
                        let idx = self.push(Value::Poly(constant_poly(coefs, value)));
                        self.set(dst, idx);
                        return Some(());
                    }
                }
                let idx = self.feature(FeatureKind::Clamp { lo, hi }, poly, coefs)?;
                self.set(dst, idx);
            }
            Op::Div { dst, a, b } => {
                let (pa, pb) = (*self.poly(a)?, *self.poly(b)?);
                let value = poly_div(coefs, self.terms, &pa, &pb)?;
                let idx = self.push(Value::Poly(value));
                self.set(dst, idx);
            }
            Op::Dot3 { dst, a, b } => {
                let (pa, pb) = (*self.poly(a)?, *self.poly(b)?);
                let mut acc = poly_mul(coefs, self.terms, &pa, &pb)?;
                for lane in 1..3 {
                    let (pa, pb) = (*self.poly(a + lane)?, *self.poly(b + lane)?);
                    let product = poly_mul(coefs, self.terms, &pa, &pb)?;
                    acc = poly_add(coefs, self.terms, &acc, &product)?;
                }
                let idx = self.push(Value::Poly(acc));
                self.set(dst, idx);
            }
            Op::Cross3 { dst, a, b } => {
                let (a0, a1, a2) = (*self.poly(a)?, *self.poly(a + 1)?, *self.poly(a + 2)?);
                let (b0, b1, b2) = (*self.poly(b)?, *self.poly(b + 1)?, *self.poly(b + 2)?);
                let cross = |coefs: &mut CoefPool,
                             terms: &mut Vec<Term>,
                             left: &Poly,
                             right: &Poly,
                             sub_left: &Poly,
                             sub_right: &Poly|
                 -> Option<Poly> {
                    let positive = poly_mul(coefs, terms, left, right)?;
                    let negative = poly_mul(coefs, terms, sub_left, sub_right)?;
                    poly_sub(coefs, terms, &positive, &negative)
                };
                let out0 = cross(coefs, self.terms, &a1, &b2, &a2, &b1)?;
                let out1 = cross(coefs, self.terms, &a2, &b0, &a0, &b2)?;
                let out2 = cross(coefs, self.terms, &a0, &b1, &a1, &b0)?;
                for (lane, value) in [out0, out1, out2].into_iter().enumerate() {
                    let idx = self.push(Value::Poly(value));
                    self.set(dst + lane as u16, idx);
                }
            }
            Op::Norm3 { dst, src } => {
                let mut sources = [0u32; 3];
                let mut values = [0.0f32; 3];
                let mut constant = true;
                for (lane, slot) in sources.iter_mut().enumerate() {
                    // A normalize of a normalize has no affine form; the VM keeps it.
                    let poly = *self.poly(src + lane as u16)?;
                    if poly.is_terms_empty() {
                        if let Some(value) = coefs.const_value(poly.bias) {
                            values[lane] = value;
                        } else {
                            constant = false;
                        }
                    } else {
                        constant = false;
                    }
                    *slot = self.get(src + lane as u16)?;
                }
                if constant {
                    let (x, y, z) = normalize3_uniform(values[0], values[1], values[2]);
                    for (lane, value) in [x, y, z].into_iter().enumerate() {
                        let idx = self.push(Value::Poly(constant_poly(coefs, value)));
                        self.set(dst + lane as u16, idx);
                    }
                    return Some(());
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
                    let (pa, ps, pc) =
                        (*self.poly(a + lane)?, *self.poly(s)?, *self.poly(c + lane)?);
                    let value = poly_mul_add(coefs, self.terms, &pa, &ps, &pc)?;
                    let idx = self.push(Value::Poly(value));
                    self.set(dst + lane, idx);
                }
            }
            Op::VecFmadd { count, dst, a, b, c } => {
                for lane in 0..u16::from(count) {
                    let (pa, pb, pc) = (
                        *self.poly(a + lane)?,
                        *self.poly(b + lane)?,
                        *self.poly(c + lane)?,
                    );
                    let value = poly_mul_add(coefs, self.terms, &pa, &pb, &pc)?;
                    let idx = self.push(Value::Poly(value));
                    self.set(dst + lane, idx);
                }
            }
            Op::VecFmsubS { count, dst, a, s, c } => {
                for lane in 0..u16::from(count) {
                    let (pa, ps, pc) =
                        (*self.poly(a + lane)?, *self.poly(s)?, *self.poly(c + lane)?);
                    let product = poly_mul(coefs, self.terms, &pa, &ps)?;
                    let value = poly_sub(coefs, self.terms, &product, &pc)?;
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
            Poly::empty(coefs.symbol(slot))
        } else {
            let k = coefs.constant(1.0);
            let terms_start = u32::try_from(self.terms.len()).ok()?;
            self.terms.push(Term { a: slot, b: NO_SLOT, k });
            Poly { bias: 0, terms_start, terms_len: 1 }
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
        f: fn(&mut CoefPool, &mut Vec<Term>, &Poly, &Poly) -> Option<Poly>,
        coefs: &mut CoefPool,
    ) -> Option<()> {
        let (pa, pb) = (*self.poly(a)?, *self.poly(b)?);
        let value = f(coefs, self.terms, &pa, &pb)?;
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
                let (pa, pb) = if op == VecBinOp::Div {
                    (*self.poly(a)?, *self.poly(b)?)
                } else {
                    (*self.poly(b)?, *self.poly(a)?)
                };
                let value = poly_div(coefs, self.terms, &pa, &pb)?;
                let idx = self.push(Value::Poly(value));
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

    /// One lane of `VecUn`. `Neg` and `Sqrt` preserve per-instance coefficients; the rest fold.
    fn unary(&mut self, op: VecUnOp, src: u16, coefs: &mut CoefPool) -> Option<u32> {
        if op == VecUnOp::Neg {
            let poly = *self.poly(src)?;
            let value = poly_neg(coefs, self.terms, &poly)?;
            return Some(self.push(Value::Poly(value)));
        }
        if op == VecUnOp::Sqrt {
            let poly = *self.poly(src)?;
            if !poly.is_terms_empty() {
                return None;
            }
            let bias = coefs.sqrt(poly.bias)?;
            return Some(self.push(Value::Poly(Poly::empty(bias))));
        }
        if matches!(op, VecUnOp::Sin | VecUnOp::Cos) {
            let poly = *self.poly(src)?;
            if poly.is_terms_empty() {
                if let Some(value) = coefs.const_value(poly.bias) {
                    let x = Lane16::splat_f32(value);
                    let value = if op == VecUnOp::Sin { x.sin() } else { x.cos() };
                    return Some(
                        self.push(Value::Poly(constant_poly(coefs, value.to_array()[0]))),
                    );
                }
            }
            let kind = if op == VecUnOp::Sin {
                FeatureKind::Sin
            } else {
                FeatureKind::Cos
            };
            return self.feature(kind, poly, coefs);
        }
        let x = Lane16::splat_f32(self.const_value(src, coefs)?);
        let value = match op {
            VecUnOp::Abs => x.abs(),
            VecUnOp::Sqrt => unreachable!("sqrt handled above"),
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

/// Appends `terms` to the evaluator's term arena and returns its `(start, len)` handle.
fn push_terms(arena: &mut Vec<Term>, terms: &[Term]) -> Option<(u32, u8)> {
    if terms.is_empty() {
        return Some((0, 0));
    }
    let start = u32::try_from(arena.len()).ok()?;
    let len = u8::try_from(terms.len()).ok()?;
    arena.extend_from_slice(terms);
    Some((start, len))
}

/// Adds one term into `terms[..*len]`, merging a monomial both sides carry.
fn merge(
    coefs: &mut CoefPool,
    terms: &mut [Term; MAX_TERMS],
    len: &mut usize,
    term: Term,
) -> Option<()> {
    if let Some(existing) =
        terms.get_mut(..*len)?.iter_mut().find(|t| t.a == term.a && t.b == term.b)
    {
        existing.k = coefs.add(existing.k, term.k)?;
        return Some(());
    }
    if term.b != NO_SLOT {
        // Count with an early exit so the loop stays scalar instead of vectorizing a filter.
        let mut bilinear = 0usize;
        for existing in terms.get(..*len)?.iter() {
            if existing.b != NO_SLOT {
                bilinear += 1;
                if bilinear >= MAX_BILINEAR_TERMS {
                    return None;
                }
            }
        }
    }
    if *len >= MAX_TERMS {
        return None;
    }
    *terms.get_mut(*len)? = term;
    *len += 1;
    Some(())
}

fn poly_add(coefs: &mut CoefPool, arena: &mut Vec<Term>, a: &Poly, b: &Poly) -> Option<Poly> {
    let bias = coefs.add(a.bias, b.bias)?;
    let mut out = [Term { a: 0, b: 0, k: 0 }; MAX_TERMS];
    let mut len = 0usize;
    for term in a.terms(arena) {
        *out.get_mut(len)? = *term;
        len += 1;
    }
    for term in b.terms(arena) {
        merge(coefs, &mut out, &mut len, *term)?;
    }
    let (terms_start, terms_len) = push_terms(arena, out.get(..len)?)?;
    Some(Poly { bias, terms_start, terms_len })
}

fn poly_sub(coefs: &mut CoefPool, arena: &mut Vec<Term>, a: &Poly, b: &Poly) -> Option<Poly> {
    let negated = poly_neg(coefs, arena, b)?;
    poly_add(coefs, arena, a, &negated)
}

fn poly_neg(coefs: &mut CoefPool, arena: &mut Vec<Term>, a: &Poly) -> Option<Poly> {
    let bias = coefs.neg(a.bias)?;
    let mut out = [Term { a: 0, b: 0, k: 0 }; MAX_TERMS];
    let mut len = 0usize;
    for term in a.terms(arena) {
        let k = coefs.neg(term.k)?;
        *out.get_mut(len)? = Term { k, ..*term };
        len += 1;
    }
    let (terms_start, terms_len) = push_terms(arena, out.get(..len)?)?;
    Some(Poly { bias, terms_start, terms_len })
}

fn poly_mul(coefs: &mut CoefPool, arena: &mut Vec<Term>, a: &Poly, b: &Poly) -> Option<Poly> {
    let bias = coefs.mul(a.bias, b.bias)?;
    let mut out = [Term { a: 0, b: 0, k: 0 }; MAX_TERMS];
    let mut len = 0usize;
    for term in a.terms(arena) {
        let k = coefs.mul(term.k, b.bias)?;
        merge(coefs, &mut out, &mut len, Term { k, ..*term })?;
    }
    for term in b.terms(arena) {
        let k = coefs.mul(term.k, a.bias)?;
        merge(coefs, &mut out, &mut len, Term { k, ..*term })?;
    }
    for left in a.terms(arena) {
        for right in b.terms(arena) {
            // Only a linear-times-linear product of attribute slots stays within degree two.
            if left.b != NO_SLOT
                || right.b != NO_SLOT
                || left.a & FEATURE_BIT != 0
                || right.a & FEATURE_BIT != 0
            {
                return None;
            }
            let (lo, hi) =
                if left.a <= right.a { (left.a, right.a) } else { (right.a, left.a) };
            let k = coefs.mul(left.k, right.k)?;
            merge(coefs, &mut out, &mut len, Term { a: lo, b: hi, k })?;
        }
    }
    let (terms_start, terms_len) = push_terms(arena, out.get(..len)?)?;
    Some(Poly { bias, terms_start, terms_len })
}

/// Divides a polynomial by a coefficient-only divisor, as GLSL `x / d` does per lane.
fn poly_div(coefs: &mut CoefPool, arena: &mut Vec<Term>, a: &Poly, b: &Poly) -> Option<Poly> {
    if !b.is_terms_empty() {
        return None;
    }
    let bias = coefs.div(a.bias, b.bias)?;
    if a.is_terms_empty() {
        return Some(Poly::empty(bias));
    }
    let mut out = [Term { a: 0, b: 0, k: 0 }; MAX_TERMS];
    let mut len = 0usize;
    for term in a.terms(arena) {
        let k = coefs.div(term.k, b.bias)?;
        *out.get_mut(len)? = Term { k, ..*term };
        len += 1;
    }
    let (terms_start, terms_len) = push_terms(arena, out.get(..len)?)?;
    Some(Poly { bias, terms_start, terms_len })
}

fn poly_mul_add(
    coefs: &mut CoefPool,
    arena: &mut Vec<Term>,
    a: &Poly,
    b: &Poly,
    c: &Poly,
) -> Option<Poly> {
    if a.is_terms_empty() && b.is_terms_empty() && c.is_terms_empty() {
        return Some(Poly::empty(coefs.mul_add(a.bias, b.bias, c.bias)?));
    }
    let product = poly_mul(coefs, arena, a, b)?;
    poly_add(coefs, arena, &product, c)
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

    /// Distinct per-lane values across every attribute slot, for shaders past slot 11.
    fn full_inputs() -> [Lane16; 64] {
        let mut inputs = [Lane16::zero(); 64];
        for (slot, input) in inputs.iter_mut().enumerate() {
            let values: [f32; 16] =
                core::array::from_fn(|lane| ((lane * 17 + slot * 31) % 97) as f32 * 0.031 - 1.5);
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
            attribute vec2 a_uv;
            attribute vec2 a_aux;
            void main() {
                gl_Position = vec4(a_pos.x, sin(a_pos.x * a_uv.x * a_aux.x), a_pos.z, 1.0);
            }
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
            (BEND_VS, vec![("a_pos", 0), ("a_uv", 1), ("a_aux", 2)]),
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

    const THREE_INSTANCING_FS: &str = r#"#version 300 es
        precision mediump float;
        in vec3 vViewPosition;
        in vec2 vMapUv;
        in vec4 vColor;
        in vec3 vNormal;
        out vec4 outColor;
        void main() {
            outColor = vec4(vViewPosition + vNormal, vMapUv.x) * vColor;
        }
    "#;

    const THREE_INSTANCING_VS: &str = r#"#version 300 es
        precision highp float;
        layout(location = 0) in vec3 position;
        layout(location = 1) in vec3 normal;
        layout(location = 2) in vec2 uv;
        layout(location = 3) in mat4 instanceMatrix;
        layout(location = 7) in vec3 instanceColor;
        uniform mat4 projectionMatrix;
        uniform mat4 modelViewMatrix;
        uniform mat3 normalMatrix;
        uniform mat3 mapTransform;
        out vec3 vViewPosition;
        out vec2 vMapUv;
        out vec4 vColor;
        out vec3 vNormal;
        void main() {
            vMapUv = (mapTransform * vec3(uv, 1.0)).xy;
            vColor = vec4(1.0);
            vColor.rgb *= instanceColor.rgb;
            vec3 transformedNormal = normal;
            mat3 im = mat3(instanceMatrix);
            transformedNormal /= vec3(dot(im[0], im[0]), dot(im[1], im[1]), dot(im[2], im[2]));
            transformedNormal = im * transformedNormal;
            transformedNormal = normalMatrix * transformedNormal;
            vNormal = normalize(transformedNormal);
            vec4 mvPosition = vec4(position, 1.0);
            mvPosition = instanceMatrix * mvPosition;
            mvPosition = modelViewMatrix * mvPosition;
            gl_Position = projectionMatrix * mvPosition;
            vViewPosition = -mvPosition.xyz;
        }
    "#;

    const THREE_INSTANCE_MASK: u64 = (0xffffu64 << 12) | (0x7u64 << 28);

    fn three_instancing_program() -> crate::shader::CompiledProgram {
        compile_and_link(
            THREE_INSTANCING_VS,
            THREE_INSTANCING_FS,
            GlApi::WebGl2,
            &[
                ("position".to_string(), 0),
                ("normal".to_string(), 1),
                ("uv".to_string(), 2),
                ("instanceMatrix".to_string(), 3),
                ("instanceColor".to_string(), 7),
            ],
        )
        .expect("three instancing compile")
    }

    fn three_instance_lanes(matrix: &[f32; 16], color: [f32; 3]) -> [Lane16; 64] {
        let mut lanes = inputs();
        for (offset, value) in matrix.iter().enumerate() {
            lanes[12 + offset] = Lane16::splat_f32(*value);
        }
        for (offset, value) in color.iter().enumerate() {
            lanes[28 + offset] = Lane16::splat_f32(*value);
        }
        lanes
    }

    fn non_uniform_instance_matrices() -> [[f32; 16]; 3] {
        let (sin, cos) = 0.37f32.sin_cos();
        [
            [
                1.7, 0.2, -0.1, 0.0, -0.3, 0.6, 0.15, 0.0, 0.05, -0.2, 2.3, 0.0, 0.4, -0.7, 1.1,
                1.0,
            ],
            [
                2.0 * cos, 0.0, 2.0 * sin, 0.0, 0.0, 0.5, 0.0, 0.0, -1.5 * sin, 0.0, 1.5 * cos,
                0.0, 0.75, -0.5, 1.25, 1.0,
            ],
            [
                -1.25, 0.35, 0.0, 0.0, 0.1, 0.75, -0.2, 0.0, 0.0, 0.15, 3.0, 0.0, -0.6, 0.3, -2.0,
                1.0,
            ],
        ]
    }

    #[test]
    fn three_instancing_normal_scaling_folds_and_matches_the_vm() {
        let prog = three_instancing_program();
        let kernel = VsFastKernel::detect(&prog.vs).expect("three instancing stage matches");
        let uniforms = uniform_array(
            &prog,
            &[
                ("projectionMatrix", &rotation()),
                ("modelViewMatrix", &rotation()),
                ("normalMatrix", &[2.0, 0.0, 0.0, 0.0, 0.5, 0.0, 0.0, 0.0, 1.5]),
                ("mapTransform", &[1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.5, 0.25, 1.0]),
            ],
        );
        assert!(
            kernel.prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, 0).is_none(),
            "an unmarked instance matrix must stay on the VM"
        );
        let plan = kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, THREE_INSTANCE_MASK)
            .expect("plan");
        assert!(plan.uses_instance_attributes(), "the instance matrix must bind per instance");
        assert!(plan.bound_coefficient_count() > 0, "no bound coefficients");
        let matrices = non_uniform_instance_matrices();
        let colors = [[0.25, 0.75, 0.5], [0.9, 0.1, 0.35], [0.4, 0.4, 0.8]];
        for (matrix, color) in matrices.iter().zip(colors) {
            let lanes = three_instance_lanes(matrix, color);
            compare_with_mask(&prog, &uniforms, THREE_INSTANCE_MASK, &lanes);
        }
        // A batch holding two different instances in its lane halves must bind wide.
        let a = three_instance_lanes(&matrices[0], colors[0]);
        let b = three_instance_lanes(&matrices[1], colors[1]);
        let mixed = split_batch(&a, &b, false);
        compare_with_mask(&prog, &uniforms, THREE_INSTANCE_MASK, &mixed);
    }

    const SQRT_INSTANCED_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute mat4 a_instance;
        uniform mat4 u_vp;
        varying vec3 v_normal;
        void main() {
            float sx = sqrt(dot(a_instance[0].xyz, a_instance[0].xyz));
            v_normal = a_pos / vec3(sx);
            gl_Position = u_vp * a_instance * vec4(a_pos, 1.0);
        }
    "#;

    #[test]
    fn per_instance_sqrt_and_divide_bind_and_match_the_vm() {
        let prog = program_with(SQRT_INSTANCED_VS, FS_NORMAL, &[("a_pos", 0), ("a_instance", 1)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("per-instance sqrt stage matches");
        let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
        assert!(
            kernel
                .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, INSTANCE_MATRIX_MASK)
                .is_some(),
            "per-instance sqrt plan"
        );
        let mut lanes = instanced_inputs(INSTANCE_MATRIX_MASK);
        let matrix: [f32; 16] = [
            1.5, 0.25, -0.5, 0.0, 0.1, 0.75, 0.2, 0.0, -0.3, 0.4, 2.0, 0.0, 0.25, -0.5, 1.0,
            1.0,
        ];
        for (offset, value) in matrix.iter().enumerate() {
            lanes[4 + offset] = Lane16::splat_f32(*value);
        }
        compare_with_mask(&prog, &uniforms, INSTANCE_MATRIX_MASK, &lanes);
    }

    #[test]
    fn animated_uniform_rebuild_reuses_plan_buffers() {
        let prog = program(BILINEAR_VS, &[("a_pos", 0), ("a_instance", 1)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("kernel");
        let mut uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
        let mut scratch = VsFastScratch::default();
        let plan = kernel
            .prepare_with_scratch(&mut scratch, &uniforms, INSTANCE_MATRIX_MASK)
            .expect("plan");
        let steps_ptr = plan.steps.as_ptr();
        let coefs_ptr = plan.coefs.as_ptr();
        let bind_ops_ptr = plan.bind_ops.as_ptr();
        let bind_values_ptr = plan.bind_values.as_ptr();
        scratch.recycle(Some(plan));
        uniforms[0] = uniforms[0] * 1.5 + 0.25;
        let rebuilt = kernel
            .prepare_with_scratch(&mut scratch, &uniforms, INSTANCE_MATRIX_MASK)
            .expect("rebuilt plan");
        assert_eq!(rebuilt.steps.as_ptr(), steps_ptr, "steps buffer was reallocated");
        assert_eq!(rebuilt.coefs.as_ptr(), coefs_ptr, "coefficient buffer was reallocated");
        assert_eq!(rebuilt.bind_ops.as_ptr(), bind_ops_ptr, "bind tape was reallocated");
        assert_eq!(
            rebuilt.bind_values.as_ptr(),
            bind_values_ptr,
            "bind values were reallocated"
        );
        compare_with_mask(
            &prog,
            &uniforms,
            INSTANCE_MATRIX_MASK,
            &instanced_inputs(INSTANCE_MATRIX_MASK),
        );
    }

    const TRIG_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute vec3 a_normal;
        attribute vec2 a_uv;
        uniform mat4 u_mvp;
        uniform vec4 u_params;
        varying vec3 v_normal;
        varying vec2 v_uv;
        void main() {
            vec3 p = a_pos;
            p.x += sin(u_params.x + a_pos.y * 4.0) * u_params.y;
            v_normal = a_normal;
            v_uv = a_uv;
            gl_Position = u_mvp * vec4(p, 1.0);
        }
    "#;

    #[test]
    fn trig_feature_matches_the_vm() {
        let prog = program_with(
            TRIG_VS,
            FS_CHAIN,
            &[("a_pos", 0), ("a_normal", 1), ("a_uv", 2)],
        );
        let kernel = VsFastKernel::detect(&prog.vs).expect("trig stage matches");
        let uniforms = uniform_array(
            &prog,
            &[("u_mvp", &rotation()), ("u_params", &[0.3, 0.7, 1.0, 1.0])],
        );
        let plan = kernel.prepare(&uniforms).expect("plan");
        assert!(
            plan.pure_affine,
            "a trig feature plan must take the row evaluator"
        );
        assert_eq!(plan.feature_count(), 1, "expected one sin feature");
        compare(&prog, &uniforms, &full_inputs());
    }

    const POINTS_VS: &str = r#"#version 300 es
        precision highp float;
        layout(location = 0) in vec2 aGrid;
        uniform mat4 uMvp;
        uniform float uTime;
        out vec3 vColor;
        void main() {
            float x = aGrid.x;
            float y = aGrid.y;
            float wave = sin(x * 4.0 + uTime) * 0.12
                       + cos(y * 3.0 - uTime * 0.7) * 0.10
                       + sin((x + y) * 2.0) * 0.06;
            vec3 pos = vec3(x * 1.05, y * 0.8 + wave, wave * 0.8);
            gl_Position = uMvp * vec4(pos, 1.0);
            float sizeT = 0.5 + 0.5 * sin(x * 5.0 + y * 3.0 + uTime * 1.3);
            gl_PointSize = mix(3.0, 10.0, sizeT);
            vColor = mix(vec3(0.15, 0.45, 0.95), vec3(0.95, 0.55, 0.25), 0.5 + 0.5 * y);
        }
    "#;

    const POINTS_FS: &str = r#"#version 300 es
        precision mediump float;
        in vec3 vColor;
        out vec4 fragColor;
        void main() { fragColor = vec4(vColor, 1.0); }
    "#;

    #[test]
    fn trig_and_mix_features_match_the_vm() {
        let prog = compile_and_link(
            POINTS_VS,
            POINTS_FS,
            GlApi::WebGl2,
            &[("aGrid".to_string(), 0)],
        )
        .expect("points compile");
        let kernel = VsFastKernel::detect(&prog.vs).expect("points stage matches");
        let uniforms = uniform_array(&prog, &[("uMvp", &rotation()), ("uTime", &[0.37])]);
        let plan = kernel.prepare(&uniforms).expect("plan");
        assert_eq!(plan.feature_count(), 4, "expected four trig features");
        compare(&prog, &uniforms, &full_inputs());
    }

    const PARALLAX_VS: &str = r#"#version 300 es
        precision highp float;
        layout(location = 0) in vec3 aPos;
        layout(location = 1) in vec2 aUv;
        uniform mat4 uViewProj;
        uniform mat4 uModel;
        out vec3 vWorld;
        out vec3 vTangent;
        out vec3 vBitangent;
        out vec3 vNormal;
        out vec2 vUv;
        void main() {
            vec4 world = uModel * vec4(aPos, 1.0);
            vWorld = world.xyz;
            vTangent = normalize((uModel * vec4(1.0, 0.0, 0.0, 0.0)).xyz);
            vBitangent = normalize((uModel * vec4(0.0, 1.0, 0.0, 0.0)).xyz);
            vNormal = normalize(cross(vTangent, vBitangent));
            vUv = aUv;
            gl_Position = uViewProj * world;
        }
    "#;

    const PARALLAX_FS: &str = r#"#version 300 es
        precision mediump float;
        in vec3 vWorld;
        in vec3 vTangent;
        in vec3 vBitangent;
        in vec3 vNormal;
        in vec2 vUv;
        out vec4 fragColor;
        void main() {
            fragColor = vec4(vWorld + vTangent + vBitangent + vNormal, vUv.x);
        }
    "#;

    #[test]
    fn uniform_normalize_and_cross_fold_to_constants() {
        let prog = compile_and_link(
            PARALLAX_VS,
            PARALLAX_FS,
            GlApi::WebGl2,
            &[("aPos".to_string(), 0), ("aUv".to_string(), 1)],
        )
        .expect("parallax compile");
        let kernel = VsFastKernel::detect(&prog.vs).expect("parallax stage matches");
        let mut model = rotation();
        model[0] *= 2.0;
        model[1] *= 2.0;
        model[2] *= 2.0;
        let uniforms = uniform_array(&prog, &[("uViewProj", &rotation()), ("uModel", &model)]);
        let plan = kernel.prepare(&uniforms).expect("plan");
        assert!(plan.pure_affine, "the folded normalize stage stays affine");
        assert_eq!(
            plan.feature_count(),
            0,
            "uniform normalize and cross must fold"
        );
        compare(&prog, &uniforms, &full_inputs());
    }

    const CLAMP_TRUNC_VS: &str = r#"#version 300 es
        precision highp float;
        layout(location = 0) in vec3 aPos;
        layout(location = 1) in vec3 aColor;
        layout(location = 2) in float aDepth;
        layout(location = 3) in float aId;
        uniform float uDepthBias;
        flat out int vId;
        out vec3 vColor;
        out float vDepth;
        out vec2 vLocal;
        void main() {
            vColor = aColor;
            vDepth = clamp(aDepth + uDepthBias, 0.0, 1.0);
            vLocal = aPos.xy;
            vId = int(aId + 0.5);
            gl_Position = vec4(aPos.xy, 0.0, 1.0);
        }
    "#;

    const CLAMP_TRUNC_FS: &str = r#"#version 300 es
        precision mediump float;
        flat in int vId;
        in vec3 vColor;
        in float vDepth;
        in vec2 vLocal;
        out vec4 fragColor;
        void main() {
            fragColor = vec4(vColor * vDepth, float(vId) + vLocal.x);
        }
    "#;

    #[test]
    fn clamp_and_trunc_features_match_the_vm() {
        let prog = compile_and_link(
            CLAMP_TRUNC_VS,
            CLAMP_TRUNC_FS,
            GlApi::WebGl2,
            &[
                ("aPos".to_string(), 0),
                ("aColor".to_string(), 1),
                ("aDepth".to_string(), 2),
                ("aId".to_string(), 3),
            ],
        )
        .expect("clamp/trunc compile");
        let kernel = VsFastKernel::detect(&prog.vs).expect("clamp/trunc stage matches");
        let uniforms = uniform_array(&prog, &[("uDepthBias", &[0.25])]);
        let plan = kernel.prepare(&uniforms).expect("plan");
        assert_eq!(plan.feature_count(), 2, "expected clamp and trunc features");
        compare(&prog, &uniforms, &full_inputs());
    }

    const INSTANCED_TRUNC_VS: &str = r#"#version 300 es
        precision highp float;
        precision highp int;
        layout(location = 0) in vec3 aPos;
        layout(location = 1) in mat4 instanceMatrix;
        layout(location = 5) in float aId;
        uniform mat4 uMvp;
        flat out int vId;
        void main() {
            vId = int(aId + 0.5);
            gl_Position = uMvp * instanceMatrix * vec4(aPos, 1.0);
        }
    "#;

    const INSTANCED_TRUNC_FS: &str = r#"#version 300 es
        precision mediump float;
        flat in int vId;
        out vec4 fragColor;
        void main() { fragColor = vec4(float(vId), 0.0, 0.0, 1.0); }
    "#;

    #[test]
    fn instanced_trunc_feature_binds_per_instance() {
        let prog = compile_and_link(
            INSTANCED_TRUNC_VS,
            INSTANCED_TRUNC_FS,
            GlApi::WebGl2,
            &[
                ("aPos".to_string(), 0),
                ("instanceMatrix".to_string(), 1),
                ("aId".to_string(), 5),
            ],
        )
        .expect("instanced trunc compile");
        let kernel = VsFastKernel::detect(&prog.vs).expect("instanced trunc stage matches");
        let uniforms = uniform_array(&prog, &[("uMvp", &rotation())]);
        // `instanceMatrix` covers slots 4..20 and `aId` slot 20.
        const MASK: u64 = 0x1f_fff0;
        let plan = kernel
            .prepare_with_scratch(&mut VsFastScratch::default(), &uniforms, MASK)
            .expect("plan");
        assert_eq!(plan.feature_count(), 1, "expected one trunc feature");
        compare_with_mask(&prog, &uniforms, MASK, &instanced_inputs(MASK));
        compare_with_mask(&prog, &uniforms, MASK, &full_inputs());
    }

    const INSTANCED_TRIG_VS: &str = r#"
        precision highp float;
        attribute vec3 a_pos;
        attribute mat4 a_instance;
        uniform mat4 u_vp;
        varying vec2 v_uv;
        void main() {
            vec3 p = a_pos;
            p.x += sin(a_instance[3].x);
            v_uv = a_pos.xy;
            gl_Position = u_vp * a_instance * vec4(p, 1.0);
        }
    "#;

    #[test]
    fn instanced_trig_feature_binds_per_instance() {
        let prog = program_with(INSTANCED_TRIG_VS, FS, &[("a_pos", 0), ("a_instance", 1)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("instanced trig matches");
        let uniforms = uniform_array(&prog, &[("u_vp", &rotation())]);
        let plan = kernel
            .prepare_with_scratch(
                &mut VsFastScratch::default(),
                &uniforms,
                INSTANCE_MATRIX_MASK,
            )
            .expect("plan");
        assert_eq!(plan.feature_count(), 1, "expected one sin feature");
        compare_with_mask(
            &prog,
            &uniforms,
            INSTANCE_MATRIX_MASK,
            &instanced_inputs(INSTANCE_MATRIX_MASK),
        );
        compare_with_mask(&prog, &uniforms, INSTANCE_MATRIX_MASK, &full_inputs());
    }

    #[test]
    fn feature_limits_and_non_affine_inputs_fall_back() {
        // A feature inner expression must be affine, so `sin` of a bilinear product rejects.
        const BILINEAR_TRIG_VS: &str = r#"
            precision highp float;
            attribute vec3 a_pos;
            attribute vec2 a_uv;
            attribute vec2 a_aux;
            void main() {
                gl_Position = vec4(sin(a_pos.x * a_uv.x * a_aux.x), a_pos.z, 0.0, 1.0);
            }
        "#;
        let prog = program_with(
            BILINEAR_TRIG_VS,
            FS_PLAIN,
            &[("a_pos", 0), ("a_uv", 1), ("a_aux", 2)],
        );
        assert!(
            VsFastKernel::detect(&prog.vs).is_none(),
            "bilinear sin must fall back"
        );

        // A stage with a feature plus a bilinear row cannot use the feature row evaluator.
        const MIXED_VS: &str = r#"
            precision highp float;
            attribute vec3 a_pos;
            void main() {
                gl_Position = vec4(sin(a_pos.x), a_pos.y * a_pos.z, 0.0, 1.0);
            }
        "#;
        let prog = program_with(MIXED_VS, FS_PLAIN, &[("a_pos", 0)]);
        let kernel = VsFastKernel::detect(&prog.vs).expect("symbolic stage matches");
        assert!(
            kernel.prepare(&uniform_array(&prog, &[])).is_none(),
            "feature plus bilinear must fall back at prepare"
        );

        // More distinct features than the plan holds must stay on the VM.
        let mut terms = String::from("0.0");
        for index in 1..=17 {
            terms.push_str(&format!(" + sin(a_pos.x * {index}.0 + a_pos.y * 0.25)"));
        }
        let source = format!(
            "precision highp float;\nattribute vec3 a_pos;\nvoid main() {{\n\
             gl_Position = vec4({terms}, a_pos.z, 0.0, 1.0);\n}}"
        );
        let prog = program_with(&source, FS_PLAIN, &[("a_pos", 0)]);
        assert!(
            VsFastKernel::detect(&prog.vs).is_none(),
            "feature cap must fall back"
        );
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
