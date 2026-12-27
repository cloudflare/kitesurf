// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::math::Lane16;
use crate::shader::ir::{IntUnOp, Op, VecBinOp, VecUnOp, MAX_ATTRIB_SLOTS};

use super::plan::{normalize3_uniform, CoefPool};
use super::{FEATURE_BIT, MAX_BILINEAR_TERMS, MAX_FEATURES, MAX_TERMS, NO_SLOT};

/// One monomial of an output value: `k * attr[a]`, or `k * attr[a] * attr[b]` when `b` is set.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct Term {
    pub(super) a: u16,
    pub(super) b: u16,
    /// Interned coefficient, so one form costs one index however often it appears.
    pub(super) k: u32,
}

/// `bias + sum(terms)`: an attribute-affine value whose coefficients are `Coef` pool indices
/// and whose terms live in the evaluator's reusable term arena.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Poly {
    pub(super) bias: u32,
    pub(super) terms_start: u32,
    pub(super) terms_len: u8,
}

impl Poly {
    fn empty(bias: u32) -> Self {
        Self {
            bias,
            terms_start: 0,
            terms_len: 0,
        }
    }

    fn is_terms_empty(&self) -> bool {
        self.terms_len == 0
    }

    pub(super) fn terms<'a>(&self, arena: &'a [Term]) -> &'a [Term] {
        let start = self.terms_start as usize;
        let len = usize::from(self.terms_len);
        arena.get(start..start.saturating_add(len)).unwrap_or(&[])
    }
}

/// A value that reads no attribute, so every op on it folds at prepare time.
pub(super) fn constant_poly(coefs: &mut CoefPool, bias: f32) -> Poly {
    Poly::empty(coefs.constant(bias))
}

/// A uniform-init value, marked as value-dependent so its zero stays distinct from a literal.
pub(super) fn uniform_constant_poly(coefs: &mut CoefPool, bias: f32) -> Poly {
    Poly::empty(coefs.uniform_constant(bias))
}

/// One value in the evaluator's arena. Values are immutable once pushed, so a register
/// assignment is a cheap index copy and shared subexpressions cost nothing to duplicate.
#[derive(Clone, Debug)]
pub(super) enum Value {
    /// Affine or bilinear polynomial over attribute slots and earlier features.
    Poly(Poly),
    /// One component of `normalize(vec3)`; `src` holds the three source values.
    Norm { src: [u32; 3], comp: u8 },
    /// Raw 32-bit feature output, indexed into the plan's feature array.
    RawFeature(u16),
}

/// Nonlinear per-vertex operation a plan evaluates once per batch over an affine feature input.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum FeatureKind {
    Sin,
    Cos,
    Trunc,
    Clamp { lo: f32, hi: f32 },
    FloatToInt,
}

/// Symbolic recipe of one nonlinear feature: its affine input and the op applied to it.
#[derive(Clone, Copy, Debug)]
pub(super) struct FeatureDef {
    pub(super) kind: FeatureKind,
    pub(super) poly: Poly,
}

/// Symbolic execution of one stage over an arena of immutable values.
pub(super) struct Eval<'a> {
    pub(super) arena: &'a mut Vec<Value>,
    pub(super) terms: &'a mut Vec<Term>,
    /// Register file: an arena index per register, or `None` before its first write.
    pub(super) regs: &'a mut Vec<Option<u32>>,
    pub(super) const_pool: &'a [u32],
    /// Attribute slots whose `divisor > 0` value is constant across one instance.
    pub(super) inst_attr_mask: u64,
    /// Nonlinear feature recipes created in evaluation order, each reading earlier features.
    pub(super) features: &'a mut Vec<FeatureDef>,
}

impl Eval<'_> {
    pub(super) fn push(&mut self, value: Value) -> u32 {
        self.arena.push(value);
        (self.arena.len() - 1) as u32
    }

    pub(super) fn set(&mut self, reg: u16, value: u32) {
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
            Value::Norm { .. } | Value::RawFeature(_) => None,
        }
    }

    /// The folded coefficient of `reg`, when it reads no per-vertex attribute.
    fn constant(&self, reg: u16) -> Option<u32> {
        self.poly(reg)
            .filter(|poly| poly.is_terms_empty())
            .map(|poly| poly.bias)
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

    /// Pushes one raw nonlinear feature over an affine polynomial and returns its raw value.
    fn raw_feature(&mut self, kind: FeatureKind, poly: Poly) -> Option<u32> {
        let index = self.features.len();
        if index >= MAX_FEATURES {
            return None;
        }
        if !poly.terms(self.terms).iter().all(|term| term.b == NO_SLOT) {
            return None;
        }
        self.features.push(FeatureDef { kind, poly });
        Some(self.push(Value::RawFeature(index as u16)))
    }

    pub(super) fn run(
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
            Op::IntUn {
                dst,
                op: IntUnOp::FloatToInt,
                src,
            } => {
                let poly = *self.poly(src)?;
                let index = self.raw_feature(FeatureKind::FloatToInt, poly)?;
                self.set(dst, index);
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
            Op::VecBin {
                op,
                count,
                dst,
                a,
                b,
            } => {
                for lane in 0..u16::from(count) {
                    self.vec_binary(op, dst + lane, a + lane, b + lane, coefs)?;
                }
            }
            Op::VecBinS {
                op,
                count,
                dst,
                a,
                s,
            } => {
                for lane in 0..u16::from(count) {
                    self.vec_binary(op, dst + lane, a + lane, s, coefs)?;
                }
            }
            Op::VecUn {
                op,
                count,
                dst,
                src,
            } => {
                for lane in 0..u16::from(count) {
                    let value = self.unary(op, src + lane, coefs)?;
                    self.set(dst + lane, value);
                }
            }
            Op::VecFmaddS {
                count,
                dst,
                a,
                s,
                c,
            } => {
                for lane in 0..u16::from(count) {
                    let (pa, ps, pc) =
                        (*self.poly(a + lane)?, *self.poly(s)?, *self.poly(c + lane)?);
                    let value = poly_mul_add(coefs, self.terms, &pa, &ps, &pc)?;
                    let idx = self.push(Value::Poly(value));
                    self.set(dst + lane, idx);
                }
            }
            Op::VecFmadd {
                count,
                dst,
                a,
                b,
                c,
            } => {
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
            Op::VecFmsubS {
                count,
                dst,
                a,
                s,
                c,
            } => {
                for lane in 0..u16::from(count) {
                    let (pa, ps, pc) =
                        (*self.poly(a + lane)?, *self.poly(s)?, *self.poly(c + lane)?);
                    let product = poly_mul(coefs, self.terms, &pa, &ps)?;
                    let value = poly_sub(coefs, self.terms, &product, &pc)?;
                    let idx = self.push(Value::Poly(value));
                    self.set(dst + lane, idx);
                }
            }
            Op::VecClampS {
                dst,
                src,
                lo,
                hi,
                count,
            } => {
                let (lo, hi) = (self.const_value(lo, coefs)?, self.const_value(hi, coefs)?);
                for lane in 0..u16::from(count) {
                    let value = self.const_value(src + lane, coefs)?.max(lo).min(hi);
                    let idx = self.push(Value::Poly(constant_poly(coefs, value)));
                    self.set(dst + lane, idx);
                }
            }
            Op::VecMixS {
                dst,
                a,
                b,
                t,
                count,
            } => {
                let t = self.const_value(t, coefs)?;
                for lane in 0..u16::from(count) {
                    let (av, bv) = (
                        self.const_value(a + lane, coefs)?,
                        self.const_value(b + lane, coefs)?,
                    );
                    let base = Lane16::splat_f32(av);
                    let value = Lane16::splat_f32(bv)
                        .sub(base)
                        .mul_add(Lane16::splat_f32(t), base);
                    let idx = self.push(Value::Poly(constant_poly(coefs, value.to_array()[0])));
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
            self.terms.push(Term {
                a: slot,
                b: NO_SLOT,
                k,
            });
            Poly {
                bias: 0,
                terms_start,
                terms_len: 1,
            }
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
                let value = if op == VecBinOp::Min {
                    x.min(y)
                } else {
                    x.max(y)
                };
                let idx = self.push(Value::Poly(constant_poly(coefs, value.to_array()[0])));
                self.set(dst, idx);
                Some(())
            }
            VecBinOp::Step | VecBinOp::StepR => {
                let a = Lane16::splat_f32(self.const_value(a, coefs)?);
                let b = Lane16::splat_f32(self.const_value(b, coefs)?);
                // `Step` is `x >= edge` with the operands named `(edge, x)`; `StepR` reverses.
                let value = if op == VecBinOp::Step {
                    b.ge(a)
                } else {
                    a.ge(b)
                };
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
                    return Some(self.push(Value::Poly(constant_poly(coefs, value.to_array()[0]))));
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
    if let Some(existing) = terms
        .get_mut(..*len)?
        .iter_mut()
        .find(|t| t.a == term.a && t.b == term.b)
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
    Some(Poly {
        bias,
        terms_start,
        terms_len,
    })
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
    Some(Poly {
        bias,
        terms_start,
        terms_len,
    })
}

fn poly_mul(coefs: &mut CoefPool, arena: &mut Vec<Term>, a: &Poly, b: &Poly) -> Option<Poly> {
    let bias = coefs.mul(a.bias, b.bias)?;
    let mut out = [Term { a: 0, b: 0, k: 0 }; MAX_TERMS];
    let mut len = 0usize;
    // When both operands carry attribute terms, a zero bias is an artifact of the polynomial
    // split, not an op the VM multiplies: keeping `0 * attr` turns infinite inputs into NaN.
    let drop_zero_bias = !a.is_terms_empty() && !b.is_terms_empty();
    for term in a.terms(arena) {
        let k = coefs.mul(term.k, b.bias)?;
        if drop_zero_bias && coefs.is_structural_zero(k) {
            continue;
        }
        merge(coefs, &mut out, &mut len, Term { k, ..*term })?;
    }
    for term in b.terms(arena) {
        let k = coefs.mul(term.k, a.bias)?;
        if drop_zero_bias && coefs.is_structural_zero(k) {
            continue;
        }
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
            let (lo, hi) = if left.a <= right.a {
                (left.a, right.a)
            } else {
                (right.a, left.a)
            };
            let k = coefs.mul(left.k, right.k)?;
            merge(coefs, &mut out, &mut len, Term { a: lo, b: hi, k })?;
        }
    }
    let (terms_start, terms_len) = push_terms(arena, out.get(..len)?)?;
    Some(Poly {
        bias,
        terms_start,
        terms_len,
    })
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
    Some(Poly {
        bias,
        terms_start,
        terms_len,
    })
}

fn poly_mul_add(
    coefs: &mut CoefPool,
    arena: &mut Vec<Term>,
    a: &Poly,
    b: &Poly,
    c: &Poly,
) -> Option<Poly> {
    if a.is_terms_empty() && b.is_terms_empty() && c.is_terms_empty() {
        let a_const = coefs.const_value(a.bias).is_some();
        let b_const = coefs.const_value(b.bias).is_some();
        if a_const != b_const {
            // One constant factor keeps the product affine in the other's instance terms,
            // so multiply and add through the affine coefficient path instead of a MulAdd
            // node. The accumulator stays first to preserve the FMA order the VM runs.
            let product = poly_mul(coefs, arena, a, b)?;
            return poly_add(coefs, arena, c, &product);
        }
        return Some(Poly::empty(coefs.mul_add(a.bias, b.bias, c.bias)?));
    }
    let product = poly_mul(coefs, arena, a, b)?;
    poly_add(coefs, arena, &product, c)
}
