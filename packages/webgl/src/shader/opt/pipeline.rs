// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Optimizer pipeline, cleanup scheduling, branch-uniform discovery, and uniform specialization.

use super::*;

pub(super) const CLEAN_CSE: u8 = 1;
pub(super) const CLEAN_PROP: u8 = 2;
pub(super) const CLEAN_DCE: u8 = 4;
pub(super) const CLEAN_SINGLE: u8 = 8;

/// Op stream each cleanup pass last settled on, with a bit per pass known to be a no-op there, so
/// repeated cleanup triplets over unchanged ops are skipped.
#[derive(Default)]
pub(super) struct CleanState {
    pub(super) ops: Vec<Op>,
    pub(super) mask: u8,
}

impl CleanState {
    /// True when every pass in `bits` is known to leave `ops` unchanged.
    #[inline(never)]
    pub(super) fn skips(&self, bits: u8, ops: &[Op]) -> bool {
        (self.mask & bits) == bits && self.ops.as_slice() == ops
    }

    /// Records whether the passes in `bits` settled on `ops`, clearing stale bits on a new stream.
    #[inline(never)]
    pub(super) fn record(&mut self, bits: u8, ops: &[Op], unchanged: bool) {
        if !unchanged {
            self.mask = 0;
            return;
        }
        if self.ops.as_slice() != ops {
            self.ops.clear();
            self.ops.extend_from_slice(ops);
            self.mask = 0;
        }
        self.mask |= bits;
    }

    /// Records that dead-op elimination left `ops` with no dead ops, preserving other bits only
    /// for an identical stream.
    #[inline(never)]
    pub(super) fn record_dce_settled(&mut self, ops: &[Op]) {
        if self.ops.as_slice() != ops {
            self.ops.clear();
            self.ops.extend_from_slice(ops);
            self.mask = CLEAN_DCE;
        } else {
            self.mask |= CLEAN_DCE;
        }
    }
}

/// Runs copy propagation unless the stream is already known settled.
#[inline(never)]
pub(super) fn cleanup_propagate(
    shader: &mut CompiledShader,
    scratch: &mut Scratch,
    clean: &mut CleanState,
) -> bool {
    if clean.skips(CLEAN_PROP, &shader.ops) {
        return false;
    }
    let changed = propagate_copies(&mut shader.ops, scratch);
    if !changed {
        clean.record(CLEAN_PROP, &shader.ops, true);
    }
    changed
}

/// Runs CSE, copy propagation and dead-op elimination once, recording which passes settled.
#[inline(never)]
pub(super) fn cleanup_cse_prop_dce(
    shader: &mut CompiledShader,
    scratch: &mut Scratch,
    clean: &mut CleanState,
) {
    let n = shader.num_regs;
    let cse = eliminate_common_subexprs(&mut shader.ops, n, scratch);
    let prop = cleanup_propagate(shader, scratch, clean);
    let mut dce_changed = false;
    if !clean.skips(CLEAN_DCE, &shader.ops) {
        let before = shader.ops.len();
        shader.ops = eliminate_dead_ops(std::mem::take(&mut shader.ops), n, &mut scratch.refs);
        dce_changed = shader.ops.len() != before;
        clean.record_dce_settled(&shader.ops);
    }
    if !cse && !prop && !dce_changed {
        clean.record(CLEAN_CSE | CLEAN_PROP | CLEAN_DCE, &shader.ops, true);
    }
}

/// Runs copy propagation and dead-op elimination once, recording which passes settled.
#[inline(never)]
pub(super) fn cleanup_prop_dce(
    shader: &mut CompiledShader,
    scratch: &mut Scratch,
    clean: &mut CleanState,
) {
    let prop = cleanup_propagate(shader, scratch, clean);
    let mut dce_changed = false;
    if !clean.skips(CLEAN_DCE, &shader.ops) {
        let before = shader.ops.len();
        shader.ops = eliminate_dead_ops(
            std::mem::take(&mut shader.ops),
            shader.num_regs,
            &mut scratch.refs,
        );
        dce_changed = shader.ops.len() != before;
        clean.record_dce_settled(&shader.ops);
    }
    if !prop && !dce_changed {
        clean.record(CLEAN_PROP | CLEAN_DCE, &shader.ops, true);
    }
}

/// Runs the copy propagation, single-definition copy and dead-op elimination fixpoint.
#[inline(never)]
pub(super) fn cleanup_prop_single_defs(
    shader: &mut CompiledShader,
    scratch: &mut Scratch,
    clean: &mut CleanState,
) {
    let n = shader.num_regs;
    let mut settled = false;
    for _ in 0..4 {
        let mut changed = cleanup_propagate(shader, scratch, clean);
        changed |= propagate_single_defs(shader);
        if !clean.skips(CLEAN_DCE, &shader.ops) {
            let before = shader.ops.len();
            shader.ops = eliminate_dead_ops(std::mem::take(&mut shader.ops), n, &mut scratch.refs);
            changed |= shader.ops.len() != before;
            clean.record_dce_settled(&shader.ops);
        }
        if !changed {
            settled = true;
            break;
        }
    }
    clean.record(CLEAN_PROP | CLEAN_DCE | CLEAN_SINGLE, &shader.ops, settled);
}

/// Runs dead-op elimination unless the stream is already known settled, returning whether ops
/// were removed.
#[inline(never)]
pub(super) fn cleanup_dce(
    shader: &mut CompiledShader,
    scratch: &mut Scratch,
    clean: &mut CleanState,
) -> bool {
    if clean.skips(CLEAN_DCE, &shader.ops) {
        return false;
    }
    let before = shader.ops.len();
    shader.ops = eliminate_dead_ops(
        std::mem::take(&mut shader.ops),
        shader.num_regs,
        &mut scratch.refs,
    );
    let changed = shader.ops.len() != before;
    clean.record_dce_settled(&shader.ops);
    changed
}

/// Optimizes `raw` in semantics-preserving passes and proves the result is safe for the VM.
#[inline(never)]
#[optimize(size)]
pub fn optimize_and_verify(raw: RawShader) -> Result<CompiledShader, String> {
    let RawShader {
        stage,
        ops,
        num_regs,
        const_inits,
        uniform_inits,
        one_reg: _,
        reflection,
    } = raw;
    let mut shader = CompiledShader {
        stage,
        setup_ops: Vec::new(),
        ops,
        num_regs: num_regs as usize,
        const_inits,
        uniform_inits,
        const_pool: Vec::new(),
        fast_ops: None,
        reflection,
        id: next_shader_id(),
    };
    let mut scratch = Scratch::default();
    let mut clean = CleanState::default();
    verify(&shader)?;

    // 0. Algebraic constant folding and fast-math identities over immutable draw constants.
    fold_constants(&mut shader, &mut scratch);
    fold_constant_branches(&mut shader, &mut scratch);
    cleanup_propagate(&mut shader, &mut scratch, &mut clean);
    // The `Sqrt` a `pow(x, 0.5)` leaves behind only becomes `Rsqrt` when the peephole sees it.
    if reduce_const_pow(&mut shader) {
        fold_constants(&mut shader, &mut scratch);
    }
    cleanup_propagate(&mut shader, &mut scratch, &mut clean);
    hoist_loop_invariants(&mut shader);

    // 1. Copy propagation and dead-op elimination.
    let n = shader.num_regs;
    if !clean.skips(CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_prop_dce(&mut shader, &mut scratch, &mut clean);
    }

    // 2. Basic-block CSE, then `Mul`+`Add` and `Sin`+`Cos` fusion.
    if !clean.skips(CLEAN_CSE | CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_cse_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    fill_read_counts(&shader.ops, n, &mut scratch.reads);
    fill_write_counts(&shader.ops, n, &mut scratch.write_counts);
    shader.ops = fuse_mul_add(
        std::mem::take(&mut shader.ops),
        &scratch.reads,
        &scratch.write_counts,
    );
    shader.ops = fuse_windows(std::mem::take(&mut shader.ops), 2, WindowFuse::Pair(&[]));
    cleanup_propagate(&mut shader, &mut scratch, &mut clean);
    cleanup_dce(&mut shader, &mut scratch, &mut clean);

    // 3. Draw-level invariant hoisting, then `x / uniform` -> `x * (1 / uniform)`.
    let mut invariant = vec![false; n];
    for &(r, _) in &shader.const_inits {
        if let Some(slot) = invariant.get_mut(r as usize) {
            *slot = true;
        }
    }
    for &(r, _) in &shader.uniform_inits {
        if let Some(slot) = invariant.get_mut(r as usize) {
            *slot = true;
        }
    }
    fill_write_counts(&shader.ops, n, &mut scratch.write_counts);
    let (setup_ops, kept) = hoist_invariant_ops(
        std::mem::take(&mut shader.ops),
        &scratch.write_counts,
        &mut invariant,
    );
    shader.setup_ops = setup_ops;
    shader.ops = kept;
    reduce_uniform_divs(&mut shader);

    // 4. CSE again over the reduced ops, then sink single-use temporaries into their stores.
    let n = shader.num_regs;
    if !clean.skips(CLEAN_CSE | CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_cse_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    shader.ops = sink_into_stores(std::mem::take(&mut shader.ops), n);

    // 5. Tiny-if conversion, the copy chains it exposes, then control-flow fusion.
    let mut inits = vec![false; shader.num_regs];
    let init_regs = shader.const_inits.iter().map(|&(r, _)| r);
    for r in init_regs.chain(shader.uniform_inits.iter().map(|&(r, _)| r)) {
        set_flag(&mut inits, r, true);
    }
    // A branch-free shader has no convertible `if`, so the pass and its index builds are skipped.
    if let Some(converted) = if_convert(
        &shader.ops,
        &mut shader.num_regs,
        &inits,
        false,
        &mut scratch.refs,
    ) {
        shader.ops = *converted;
    }
    let n = shader.num_regs;
    if !clean.skips(CLEAN_PROP | CLEAN_DCE | CLEAN_SINGLE, &shader.ops) {
        cleanup_prop_single_defs(&mut shader, &mut scratch, &mut clean);
    }
    let mut is_zero = invariant;
    is_zero.clear();
    is_zero.resize(n, false);
    for &(r, v) in &shader.const_inits {
        if let Some(slot) = is_zero.get_mut(r as usize) {
            *slot = v.to_bits() == 0;
        }
    }
    let exits = fuse_exits(std::mem::take(&mut shader.ops), &is_zero);
    fill_read_counts(&exits, n, &mut scratch.reads);
    let paired = fuse_windows(exits, 2, WindowFuse::Pair(&scratch.reads));
    let looped = fuse_windows(paired, 3, WindowFuse::LoopLtAnd(&scratch.reads));
    // `step(edge, x)` lowers to `Ge` plus `And` with `1.0`; fusing the pair first lets the
    // vector pass pack whole `step` calls instead of their two scalar halves.
    let stepped = if looped.iter().any(|op| matches!(op, Op::And { .. })) {
        let consts = immutable_consts(&shader);
        fuse_steps(looped, &consts)
    } else {
        looped
    };
    let clustered = cluster_for_vectorization_owned(stepped);
    shader.ops = vectorize_runs_owned(clustered);
    fuse_vec_fmsub(&mut shader);
    // A second pass sees the fused `IfCmp` and the vectorized `VecMaskedMov` bodies.
    inits.clear();
    inits.resize(shader.num_regs, false);
    let init_regs = shader.const_inits.iter().map(|&(r, _)| r);
    for r in init_regs.chain(shader.uniform_inits.iter().map(|&(r, _)| r)) {
        set_flag(&mut inits, r, true);
    }
    if let Some(converted) =
        if_convert_fixpoint(&shader.ops, &mut shader.num_regs, &inits, &mut scratch.refs)
    {
        shader.ops = converted;
    }
    // Inlined functions that end in `if (c) return a; return b;` gate their fall-through on a
    // running flag; both arms are pure ALU over dead temporaries, so they fold into `Select`s.
    // Only an `EndIfExit` gate can start one, and nothing else reads the constant table.
    if shader
        .ops
        .iter()
        .any(|op| matches!(op, Op::EndIfExit { .. }))
    {
        let consts = immutable_consts(&shader);
        if let Some(tails) = if_convert_exit_tails(&shader.ops, &mut shader.num_regs, &consts) {
            shader.ops = tails;
        }
    }
    // The inlined early-return gates become constant `MaskPush`es here; dropping them exposes
    // the straight-line arms to CSE and the vector pass below.
    fold_constant_branches(&mut shader, &mut scratch);
    if !clean.skips(CLEAN_CSE | CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_cse_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    // Canonical constant arms let the selects a loop conversion exposed coalesce into `VecSelect`.
    canonicalize_constant_tuples(&mut shader, &mut scratch);
    pack_select_tuples(&mut shader);
    if shader.ops.iter().any(|op| matches!(op, Op::And { .. })) {
        let consts = immutable_consts(&shader);
        let ops = std::mem::take(&mut shader.ops);
        shader.ops = fuse_steps(ops, &consts);
    }
    let clustered = cluster_for_vectorization_owned(std::mem::take(&mut shader.ops));
    shader.ops = vectorize_runs_owned(clustered);
    fuse_vec_fmsub(&mut shader);
    shader.ops = eliminate_dead_stores(
        std::mem::take(&mut shader.ops),
        shader.num_regs,
        &mut scratch,
    );
    if !clean.skips(CLEAN_PROP | CLEAN_DCE | CLEAN_SINGLE, &shader.ops) {
        cleanup_prop_single_defs(&mut shader, &mut scratch, &mut clean);
    }
    fold_constants(&mut shader, &mut scratch);
    // Copy propagation can turn a gate's condition into a direct constant read; fold it now and
    // let CSE merge the straight-line arms it exposes.
    fold_constant_branches(&mut shader, &mut scratch);
    if !clean.skips(CLEAN_CSE | CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_cse_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    // Integer and `sqrt` exponents lower to `Mul` chains and `Sqrt`/`Rsqrt`, not `Pow`.
    reduce_const_pow(&mut shader);

    // 6. Draw-level setup deduplication, dead constant pruning, allocation, then one final proof.
    optimize_setup_ops(&mut shader, &mut scratch);
    vectorize_setup_ops(&mut shader);
    canonicalize_constant_tuples(&mut shader, &mut scratch);
    eliminate_dead_setup_ops(&mut shader, &mut scratch);
    fold_constants(&mut shader, &mut scratch);
    if !clean.skips(CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    // The final fold turns the inlined early-return gates into constant `MaskPush`es; dropping
    // them here exposes the arms to CSE before allocation.
    fold_constant_branches(&mut shader, &mut scratch);
    if !clean.skips(CLEAN_CSE | CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_cse_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    // Fuse directional-search reductions and pack constant vector initializers before allocation.
    // Packing needs an adjacent `Mov` pair, the only shape it can rewrite.
    if has_adjacent_movs(&shader.ops) {
        reduction::pack_const_movs(&mut shader);
    }
    // A directional-search reduction starts at a `Dot3`; without one there is nothing to fuse.
    if shader.ops.iter().any(|op| matches!(op, Op::Dot3 { .. })) {
        reduction::fuse(&mut shader.ops, shader.num_regs);
    }
    // `fuse` leaves dead copies (e.g. `Mov { dst: bestDot, src: p.y }`) between a seed `VecMov`
    // and its `ArgDot3`; dropping them lets `self_seed_arg_dot3` see the pair adjacent.
    cleanup_dce(&mut shader, &mut scratch, &mut clean);
    if has_arg_dot3_seed(&shader.ops) {
        reduction::self_seed_arg_dot3(&mut shader);
    }
    // A masked clear needs an `if` window; a branch-free shader has none to rewrite.
    if has_if_head(&shader.ops) {
        reduction::fuse_masked_clears(&mut shader);
    }
    cleanup_dce(&mut shader, &mut scratch, &mut clean);
    // `pack_const_movs` and the reduction passes create new constant tuples; canonicalize them
    // again so shorter tuples can share lanes and scalar reads follow the packed layout.
    canonicalize_constant_tuples(&mut shader, &mut scratch);
    // Passes after the last vectorization expose new contiguous runs (and new dot chains), so
    // pack them here while the register file is still pre-allocation.
    let clustered = cluster_for_vectorization_owned(std::mem::take(&mut shader.ops));
    shader.ops = vectorize_runs_owned(clustered);
    fuse_vec_fmsub(&mut shader);
    // Dead writes into reused registers block copy-chain coalescing below; a straight-line
    // backward sweep removes them first.
    shader.ops = eliminate_dead_writes(std::mem::take(&mut shader.ops), shader.num_regs);
    // Copies that survived propagation because their sources were not contiguous become the
    // producers' destinations here, which also hands `fuse_dot3` contiguous operand ranges.
    for _ in 0..4 {
        if !coalesce_copy_chains(&mut shader) {
            break;
        }
    }
    // The last vectorization mints `VecMov`s after the copy chains ran, so propagate them once
    // more: reads of a copied range move to the copy's destination and the copy becomes dead.
    if !clean.skips(CLEAN_PROP | CLEAN_DCE, &shader.ops) {
        cleanup_prop_dce(&mut shader, &mut scratch, &mut clean);
    }
    // Only scalar `Sin`/`Cos` pairs survive to here; a contiguous run already packed into
    // `VecUn`. Fusing the remaining pairs adds no registers and cannot re-expand.
    shader.ops = fuse_sincos(std::mem::take(&mut shader.ops));
    fill_read_counts(&shader.ops, shader.num_regs, &mut scratch.reads);
    shader.ops = fuse_dot3(std::mem::take(&mut shader.ops), &scratch.reads);
    cleanup_dce(&mut shader, &mut scratch, &mut clean);
    prune_dead_inits(&mut shader, &mut scratch);
    allocate_registers(&mut shader);
    // A shader just past the fast-path register cap trades its coldest pinned constants for
    // `LoadConst` splats; everything that already fits is left byte-for-byte alone.
    rematerialize_overflow_constants(&mut shader);
    // Allocation gives a register whose value nothing reads again to the very next write, so the
    // block-local overwrite proof only succeeds once the register file has been compacted.
    shader.ops = eliminate_dead_stores(
        std::mem::take(&mut shader.ops),
        shader.num_regs,
        &mut scratch,
    );
    // Copy propagation can leave a run's sources non-contiguous until allocation maps them
    // together, so one merge pass here catches pairs the earlier passes could not; it does not
    // reorder, so the allocator's register mapping stays valid.
    shader.ops = vectorize_runs_owned(std::mem::take(&mut shader.ops));
    // Final lowering: `mix`/`clamp` pairs become one op, then the static-uniformity pass batches
    // the uniform runs that survive. Both are the last writers, so their op indices stay valid.
    if let Some(fused) = fuse_mix_clamp(&shader.ops, shader.num_regs, &mut scratch) {
        shader.ops = fused;
    }
    fuse_smoothstep(&mut shader, &mut scratch);
    fold_broadcast_vec_bins(&mut shader, &mut scratch);
    cleanup_dce(&mut shader, &mut scratch, &mut clean);
    shader.ops = eliminate_dead_stores(
        std::mem::take(&mut shader.ops),
        shader.num_regs,
        &mut scratch,
    );
    shader.ops = eliminate_dead_writes(std::mem::take(&mut shader.ops), shader.num_regs);
    emit_uniform_spans(&mut shader, &mut scratch);
    verify(&shader)?;
    let loaded = loaded_builtin_mask(&shader.setup_ops) | loaded_builtin_mask(&shader.ops);
    shader.reflection.builtin_mask |= loaded;
    classify_trivial(&mut shader);
    classify_vrs_uv_slots(&mut shader);
    // Stage transfers are packed last: `link` and `classify_trivial` read the scalar forms, and
    // allocation must see the registers before they are folded into one range.
    pack_stage_transfers(&mut shader);
    shader.reflection.needs_quad_neighbours = needs_quad_neighbours(&shader.ops);
    verify(&shader)?;
    Ok(shader)
}

/// Most uniform slots `branch_uniform_slots` reports.
pub(super) const MAX_BRANCH_UNIFORMS: usize = 8;

/// Most definition hops `branch_uniform_slots` follows from a gate back to a uniform load.
pub(super) const MAX_GATE_DEPTH: u8 = 4;

/// The registers whose value decides a gate's condition, `u16::MAX` where there is none.
pub(super) fn gate_sources(op: &Op) -> [u16; 2] {
    const NONE: u16 = u16::MAX;
    match *op {
        Op::Lt { a, b, .. }
        | Op::Le { a, b, .. }
        | Op::Gt { a, b, .. }
        | Op::Ge { a, b, .. }
        | Op::Eq { a, b, .. }
        | Op::Ne { a, b, .. }
        | Op::And { a, b, .. }
        | Op::Or { a, b, .. }
        | Op::Mul { a, b, .. }
        | Op::Div { a, b, .. } => [a, b],
        Op::Step { edge, x, .. } => [edge, x],
        Op::IntBin { a, b, .. } => [a, b],
        Op::IntUn { src, .. } => [src, NONE],
        Op::Not { src, .. } | Op::Mov { src, .. } => [src, NONE],
        Op::Select { cond, .. } | Op::VecSelect { cond, .. } => [cond, NONE],
        _ => [NONE, NONE],
    }
}

/// Follows `reg` back to the uniform slots that produce it through at most `MAX_GATE_DEPTH`
/// definition hops of comparison, boolean, copy and gating-arithmetic ops.
pub(super) fn collect_gate_slots(
    reg: u16,
    slot_of: &RegMap<u32>,
    def: &RegMap<Op>,
    depth: u8,
    tier: u8,
    out: &mut Vec<(u8, u32)>,
) {
    if let Some(slot) = slot_of.get(reg) {
        out.push((tier, slot));
        return;
    }
    if depth >= MAX_GATE_DEPTH {
        return;
    }
    let Some(op) = def.get(reg) else { return };
    for source in gate_sources(&op) {
        if source != u16::MAX {
            collect_gate_slots(source, slot_of, def, depth + 1, tier, out);
        }
    }
}

/// True when `slot` belongs to a scalar, non-sampler uniform. A `Mul` gate on a `vec3`/`vec4`
/// color would key the specialization cache per material and crowd out the `Pow` exponents.
pub(super) fn scalar_uniform_slot(ir: &RawShader, slot: u32) -> bool {
    ir.reflection.uniforms.iter().any(|u| {
        !u.ty.is_sampler()
            && u.ty.scalar_count() == 1
            && u.block_name.is_none()
            && slot >= u32::from(u.offset)
            && slot < u32::from(u.offset) + u.array_len.max(1)
    })
}

/// Uniform scalar slots whose value can steer control flow, gate a subtree or become a `Pow`
/// exponent, most valuable first: gate and comparison operands, then `Pow` exponents (a
/// draw-constant exponent lowers `Pow` to a `Mul`/`Sqrt` chain), then `Mul`/`Div` gates on a
/// scalar uniform. Reports at most `MAX_BRANCH_UNIFORMS` slots, ascending within each tier.
#[inline(never)]
#[optimize(size)]
pub fn branch_uniform_slots(ir: &RawShader) -> Vec<u32> {
    let n = usize::from(ir.num_regs);
    let mut slot_of = RegMap::new(n);
    for &(reg, slot) in &ir.uniform_inits {
        if !slot_of.contains(reg) {
            slot_of.insert(reg, slot as u32);
        }
    }
    if slot_of.is_empty() {
        return Vec::new();
    }
    // Only a register with exactly one definition has a producer worth following.
    let mut writes = RegMap::new(n);
    let mut regs = Vec::new();
    for op in &ir.ops {
        regs.clear();
        op.collect_writes(&mut regs);
        for &r in &regs {
            let count = writes.get(r).unwrap_or(0);
            writes.insert(r, count + 1);
        }
    }
    let mut def = RegMap::new(n);
    for op in &ir.ops {
        regs.clear();
        op.collect_writes(&mut regs);
        for &r in &regs {
            if writes.get(r) == Some(1) {
                def.insert(r, *op);
            }
        }
    }

    let mut gates: Vec<u16> = Vec::new();
    let mut gated: Vec<u16> = Vec::new();
    let mut exponents: Vec<u16> = Vec::new();
    for op in &ir.ops {
        match *op {
            Op::MaskPush { cond, .. }
            | Op::LoopPush { cond, .. }
            | Op::ExitIf { cond, .. }
            | Op::Select { cond, .. }
            | Op::VecSelect { cond, .. } => gates.push(cond),
            Op::IfCmp { a, b, .. }
            | Op::LoopLt { a, b, .. }
            | Op::LoopLtAnd { a, b, .. }
            | Op::ExitIfCmp { a, b, .. } => {
                gates.push(a);
                gates.push(b);
            }
            Op::Mul { a, b, .. } => {
                gated.push(a);
                gated.push(b);
            }
            Op::Pow { b, .. } => exponents.push(b),
            _ => {}
        }
    }

    let mut found: Vec<(u8, u32)> = Vec::with_capacity(MAX_BRANCH_UNIFORMS);
    // Prioritize branch gates, then `Pow` exponents (replacing `Pow` with a `Mul`/`Sqrt` chain),
    // and only collect `Mul` gates when a branch is present so tint uniforms never crowd them out.
    let tiers: &[(u8, &Vec<u16>)] = if gates.is_empty() {
        &[(1u8, &exponents)]
    } else {
        &[(0u8, &gates), (1u8, &exponents), (2u8, &gated)]
    };
    for &(tier, regs) in tiers {
        for &reg in regs {
            collect_gate_slots(reg, &slot_of, &def, 0, tier, &mut found);
            if found.len() >= MAX_BRANCH_UNIFORMS {
                break;
            }
        }
        if found.len() >= MAX_BRANCH_UNIFORMS {
            break;
        }
    }
    // A per-material color is a poor specialization key: it fills the variant cache and loses the
    // `Pow` win for every later material, so tier-2 `Mul` gates only accept scalar uniforms.
    found.retain(|&(tier, slot)| tier != 2 || scalar_uniform_slot(ir, slot));

    let mut out: Vec<u32> = Vec::with_capacity(found.len());
    found.sort_unstable();
    for (_, slot) in found {
        if !out.contains(&slot) {
            out.push(slot);
        }
    }
    out.truncate(MAX_BRANCH_UNIFORMS);
    out
}

/// `ir` with every scalar uniform in `known` replaced by its value, optimized and verified. The
/// substituted register holds exactly the `f32` the VM would have loaded, so the result is
/// bit-exact for those values, and the constant branches, `Select`s and subtrees they gate fold
/// away. `compact_for_program` still owns lowering the wide stream for the VM.
#[inline(never)]
pub fn specialize_uniforms(ir: &RawShader, known: &[(u32, f32)]) -> Result<CompiledShader, String> {
    let mut specialized = ir.clone();
    let mut const_inits = std::mem::take(&mut specialized.const_inits);
    specialized.uniform_inits.retain(|&(reg, slot)| {
        match known.iter().find(|(known, _)| *known == slot as u32) {
            Some(&(_, value)) => {
                const_inits.push((reg, value));
                false
            }
            None => true,
        }
    });
    specialized.const_inits = const_inits;
    optimize_and_verify(specialized)
}

/// Rewrites `Div { a, b }` by a draw-invariant register into `Mul { a, inv }`, computing
/// `1 / b` once in `setup_ops`. A `setup_ops` output the body never overwrites is invariant too.
#[inline(never)]
#[optimize(size)]
pub(super) fn reduce_uniform_divs(shader: &mut CompiledShader) {
    // Only a `Div` by a draw-invariant register is rewritten; without one nothing changes.
    if !shader.ops.iter().any(|op| matches!(op, Op::Div { .. })) {
        return;
    }
    let n = shader.num_regs;
    let mut written = vec![false; n];
    for op in &shader.ops {
        mark_writes(op, &mut written, true);
    }
    let mut eligible = vec![false; n];
    for &(r, _) in &shader.const_inits {
        if !written.get(r as usize).copied().unwrap_or(true) {
            set_flag(&mut eligible, r, true);
        }
    }
    for &(r, _) in &shader.uniform_inits {
        if !written.get(r as usize).copied().unwrap_or(true) {
            set_flag(&mut eligible, r, true);
        }
    }
    let mut writes = Vec::new();
    for op in &shader.setup_ops {
        writes.clear();
        op.collect_writes(&mut writes);
        for &r in &writes {
            if !written.get(r as usize).copied().unwrap_or(true) {
                set_flag(&mut eligible, r, true);
            }
        }
    }
    let mut inv_cache = RegMap::new(n);
    let mut one_reg: Option<u16> = None;
    let mut next = n;
    for op in &mut shader.ops {
        let Op::Div { dst, a, b } = *op else { continue };
        if !eligible.get(b as usize).copied().unwrap_or(false) {
            continue;
        }
        let inv = match inv_cache.get(b) {
            Some(r) => r,
            None => {
                let one = match one_reg {
                    Some(r) => r,
                    None => {
                        let r = next as u16;
                        next += 1;
                        shader.const_inits.push((r, 1.0));
                        one_reg = Some(r);
                        r
                    }
                };
                let r = next as u16;
                next += 1;
                shader.setup_ops.push(Op::Div { dst: r, a: one, b });
                inv_cache.insert(b, r);
                r
            }
        };
        *op = Op::Mul { dst, a, b: inv };
    }
    shader.num_regs = next;
}
