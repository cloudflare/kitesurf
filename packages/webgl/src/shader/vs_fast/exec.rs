// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use crate::math::{Lane16, Lane4};
use crate::shader::ir::MAX_ATTRIB_SLOTS;

use super::eval::FeatureKind;
use super::plan::{
    affine_term_uniform, affine_term_wide, bind_lane16, bind_scalar, eval_affine_uniform,
    eval_affine_wide, lane16_quad, lane4_lane0_bits, lane4_lane0_f32, scalar_mul_add, scalar_sqrt,
    set_lane16_quad, uniform_bits, AffineRow, BindOp, Step, VsFastPlan,
};
use super::{AFFINE_INLINE_TERMS, FEATURE_BIT, MAX_FEATURES, PLAN_REGS};

impl VsFastPlan {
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
    pub(super) fn bind_lanes_uniform(&mut self, inputs: &[Lane16; MAX_ATTRIB_SLOTS]) {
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
                BindOp::Affine {
                    bias,
                    extra_start,
                    len,
                    terms,
                } => eval_affine_uniform(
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
        let Self {
            coefs,
            bind_coefs,
            uniform_lane,
            wide_lane_valid,
            ..
        } = self;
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
        let Self {
            coefs,
            bind_coefs,
            bind_ops,
            bind_terms,
            bind_values,
            ..
        } = self;
        for (index, op) in bind_ops.iter().enumerate() {
            let values = bind_values.as_slice();
            let value = match *op {
                BindOp::Const { value } => Lane16::splat_f32(value),
                BindOp::Affine {
                    bias,
                    extra_start,
                    len,
                    terms,
                } => eval_affine_wide(
                    bias,
                    &terms,
                    extra_start,
                    usize::from(len),
                    bind_terms,
                    inputs,
                ),
                BindOp::Add { a, b } => bind_lane16(values, a).add(bind_lane16(values, b)),
                BindOp::Mul { a, b } => bind_lane16(values, a).mul(bind_lane16(values, b)),
                BindOp::MulAdd { a, b, c } => {
                    bind_lane16(values, a).mul_add(bind_lane16(values, b), bind_lane16(values, c))
                }
                BindOp::Div { a, b } => bind_lane16(values, a).div(bind_lane16(values, b)),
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
                const EXEC_ROWS: [ExecRows; 2] = [
                    VsFastPlan::exec_affine_rows_plain,
                    VsFastPlan::exec_feature_rows,
                ];
                EXEC_ROWS[usize::from(!self.features.is_empty())](self, inputs, outputs, last_coef);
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

    /// Applies the saturating float-to-int conversion to one feature lane batch.
    #[inline(never)]
    fn apply_feature_float_to_int(_kind: FeatureKind, value: Lane16) -> Lane16 {
        value.f32_to_i32()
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
        const APPLY: [ApplyFeature; 5] = [
            VsFastPlan::apply_feature_sin,
            VsFastPlan::apply_feature_cos,
            VsFastPlan::apply_feature_trunc,
            VsFastPlan::apply_feature_clamp,
            VsFastPlan::apply_feature_float_to_int,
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
                FeatureKind::FloatToInt => 4,
            };
            feature_values[index] = APPLY[tag](feature.kind, value);
        }
        for row in self.affine_rows.iter().chain(self.affine_long_rows.iter()) {
            let value = self.eval_feature_row(row, inputs, &feature_values, last_coef);
            if let Some(out) = outputs.get_mut(usize::from(row.out_slot)) {
                *out = value;
            }
        }
        for &(out_slot, feat_idx) in &self.raw_feature_stores {
            if let Some(out) = outputs.get_mut(usize::from(out_slot)) {
                *out = feature_values[usize::from(feat_idx) & (MAX_FEATURES - 1)];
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
                acc = affine_term_uniform(&self.coefs, inputs, &row.terms[0], acc, last_coef, quad);
            }
            if count > 1 {
                acc = affine_term_uniform(&self.coefs, inputs, &row.terms[1], acc, last_coef, quad);
            }
            if count > 2 {
                acc = affine_term_uniform(&self.coefs, inputs, &row.terms[2], acc, last_coef, quad);
            }
            if count > 3 {
                acc = affine_term_uniform(&self.coefs, inputs, &row.terms[3], acc, last_coef, quad);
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
                acc = affine_term_wide(&self.coefs, inputs, &row.terms[0], acc, last_coef);
            }
            if count > 1 {
                acc = affine_term_wide(&self.coefs, inputs, &row.terms[1], acc, last_coef);
            }
            if count > 2 {
                acc = affine_term_wide(&self.coefs, inputs, &row.terms[2], acc, last_coef);
            }
            if count > 3 {
                acc = affine_term_wide(&self.coefs, inputs, &row.terms[3], acc, last_coef);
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
        let terms = self
            .affine_terms
            .get(start..start.saturating_add(count))
            .unwrap_or(&[]);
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
    pub(super) fn exec_16_general(
        &self,
        inputs: &[Lane16; MAX_ATTRIB_SLOTS],
        outputs: &mut [Lane16],
    ) {
        let mut regs = [Lane16::zero(); PLAN_REGS];
        let last_input = MAX_ATTRIB_SLOTS - 1;
        let last_coef = self.coefs.len() - 1;
        let last_reg = PLAN_REGS - 1;
        let norm_base = PLAN_REGS - 3;
        for step in self.steps.iter() {
            match *step {
                Step::Start { dst, coef } => {
                    regs[(dst as usize).min(last_reg)] = self.coefs[(coef as usize).min(last_coef)];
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
