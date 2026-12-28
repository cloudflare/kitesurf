// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Late optimizer passes for directional-search shaders: `fuse` collapses a straight-line
//! argmax/argmin dot chain into one `Op::ArgDot3`, and `pack_const_movs` folds runs of constant
//! `Mov`s into one `VecMov`. Both run just before register allocation.

use std::collections::HashMap;

use super::{collect_jump_targets, constant_reg_values, pack_constant_tuple, remap_targets};
use crate::shader::ir::{CmpOp, CompiledShader, Op};

/// Vector width of the reduction value (`vec3`).
const WIDTH: u16 = 3;

/// Widest `ReduceDot3` chain a `u64` leaf mask can describe.
const MAX_REDUCE: u16 = 64;

/// Swaps a comparison's operands, so `a < b` becomes `b > a`.
fn swap_cmp(cmp: CmpOp) -> CmpOp {
    match cmp {
        CmpOp::Lt => CmpOp::Gt,
        CmpOp::Le => CmpOp::Ge,
        CmpOp::Gt => CmpOp::Lt,
        CmpOp::Ge => CmpOp::Le,
        CmpOp::Eq => CmpOp::Eq,
        CmpOp::Ne => CmpOp::Ne,
    }
}

/// Normalized `(cmp, other, dst)` for a comparison against `dot`, in either operand order.
fn cmp_with_dot(op: Op, dot: u16) -> Option<(CmpOp, u16, u16)> {
    let (cmp, dst, a, b) = super::cmp_parts(op)?;
    if a == dot {
        Some((cmp, b, dst))
    } else if b == dot {
        Some((swap_cmp(cmp), a, dst))
    } else {
        None
    }
}

/// True when `[a, a + an)` and `[b, b + bn)` do not overlap.
fn disjoint(a: u16, an: u32, b: u16, bn: u32) -> bool {
    let (a, b, an, bn) = (u32::from(a), u32::from(b), an, bn);
    a + an <= b || b + bn <= a
}

/// True when scalar register `r` is outside `[base, base + len)`.
fn outside(r: u16, base: u16, len: u32) -> bool {
    let (r, base, len) = (u32::from(r), u32::from(base), len);
    r < base || r >= base + len
}

/// True when `Dot3` reads `dir` and candidate `cand` in either operand order.
fn dot_matches(a: u16, b: u16, dir: u16, cand: u16) -> bool {
    (a == dir && b == cand) || (a == cand && b == dir)
}

/// One parsed reduction step and the op indices that make it up.
struct Step {
    dot: u16,
    cond: u16,
    cand: u16,
    dot_at: usize,
    select_at: Option<usize>,
    vec_at: usize,
}

/// A chain replacement: `len` original ops become `vecmov?` then `fused`.
struct Match {
    len: usize,
    vecmov: Option<Op>,
    fused: Op,
}

/// True when any op in `ops` writes a register in `[base, base + len)`.
fn writes_range(ops: &[Op], base: u16, len: u32) -> bool {
    ops.iter().any(|op| op.writes_in_range(base, len))
}

/// True when any op in `ops` reads register `r`.
fn reads_reg(ops: &[Op], r: u16) -> bool {
    ops.iter().any(|op| op.reads_reg(r))
}

/// Parses a full reduction chain starting at `start` with direction `dir` and first candidate
/// `base`, returning the replacement when every soundness guard holds.
fn match_chain(ops: &[Op], start: usize, dir: u16, base: u16) -> Option<Match> {
    let Op::Dot3 { dst: dot0, a, b } = *ops.get(start)? else {
        return None;
    };
    if !dot_matches(a, b, dir, base) {
        return None;
    }
    let (cmp, score, cond0) = cmp_with_dot(*ops.get(start + 1)?, dot0)?;
    let Op::Select {
        dst: running,
        cond: c0,
        t: t0,
        f: f0,
    } = *ops.get(start + 2)?
    else {
        return None;
    };
    if c0 != cond0 || t0 != dot0 || f0 != score {
        return None;
    }
    let Op::VecSelect {
        count: vc,
        dst,
        cond: cond_s,
        t: vt,
        f: initial,
    } = *ops.get(start + 3)?
    else {
        return None;
    };
    if vc != WIDTH as u8 || cond_s != cond0 || vt != base {
        return None;
    }
    let mut steps = vec![Step {
        dot: dot0,
        cond: cond0,
        cand: base,
        dot_at: start,
        select_at: Some(start + 2),
        vec_at: start + 3,
    }];

    // Steps past the first stop at the first op that no longer continues the same reduction, so
    // a chain whose last step still writes the running score is accepted too.
    let mut idx = start + 4;
    let mut k = 1u16;
    while let Some(&op) = ops.get(idx) {
        let Op::Dot3 { dst: dot, a, b } = op else {
            break;
        };
        let Some(cand) = base.checked_add(WIDTH.checked_mul(k)?) else {
            break;
        };
        if !dot_matches(a, b, dir, cand) {
            break;
        }
        let Some(cmp_op) = ops.get(idx + 1).copied() else {
            break;
        };
        let Some((cmp_k, other, cond)) = cmp_with_dot(cmp_op, dot) else {
            break;
        };
        if cmp_k != cmp || other != running {
            break;
        }
        let mut at = idx + 2;
        let select_at = match ops.get(at).copied() {
            Some(Op::Select {
                dst: r,
                cond: c,
                t,
                f,
            }) if r == running && c == cond && t == dot && f == running => {
                let found = at;
                at += 1;
                Some(found)
            }
            _ => None,
        };
        let Some(Op::VecSelect {
            count: n,
            dst: d,
            cond: c,
            t,
            f,
        }) = ops.get(at).copied()
        else {
            break;
        };
        if n != WIDTH as u8 || d != dst || c != cond || t != cand || f != dst {
            break;
        }
        steps.push(Step {
            dot,
            cond,
            cand,
            dot_at: idx,
            select_at,
            vec_at: at,
        });
        idx = at + 1;
        if select_at.is_none() {
            break;
        }
        k = k.checked_add(1)?;
        if k > u16::from(u8::MAX) {
            return None;
        }
    }

    let count = steps.len();
    if count < 2 || count > usize::from(u8::MAX) {
        return None;
    }
    let span = WIDTH.checked_mul(count as u16)?;
    base.checked_add(span)?;
    let w = u32::from(WIDTH);

    // The accumulator and running score must not alias each other or the direction/candidates.
    if running == score {
        return None;
    }
    if !disjoint(dst, w, dir, w) || !disjoint(dst, w, base, u32::from(span)) {
        return None;
    }
    if !outside(running, dst, w) {
        return None;
    }
    let vecmov = if initial == dst {
        None
    } else {
        if u32::from(initial).abs_diff(u32::from(dst)) < w || !outside(score, dst, w) {
            return None;
        }
        Some(Op::VecMov {
            count: WIDTH as u8,
            dst,
            src: initial,
        })
    };
    // Step temporaries may reuse consumed registers, but never the live accumulators.
    for step in &steps {
        if step.dot == step.cond || step.dot == running || step.cond == running {
            return None;
        }
        if !outside(step.dot, dst, w) || !outside(step.cond, dst, w) {
            return None;
        }
    }
    // Each register the fused op reads must keep its pre-chain value until its last read.
    if writes_range(&ops[start..steps[count - 1].dot_at], dir, w) {
        return None;
    }
    let score_end = steps[0].select_at.unwrap_or(steps[0].vec_at);
    if writes_range(&ops[start..score_end], score, 1) {
        return None;
    }
    for step in &steps {
        if writes_range(&ops[start..step.dot_at], step.cand, w) {
            return None;
        }
    }
    if initial != dst && writes_range(&ops[start..steps[0].vec_at], initial, w) {
        return None;
    }
    // Any register the fused op does not write must be dead after the chain.
    let mut written: Vec<u16> = Vec::new();
    let mut collected: Vec<u16> = Vec::new();
    for op in &ops[start..idx] {
        collected.clear();
        op.collect_writes(&mut collected);
        for &r in &collected {
            if !written.contains(&r) {
                written.push(r);
            }
        }
    }
    for r in written {
        if outside(r, dst, w) && reads_reg(&ops[idx..], r) {
            return None;
        }
    }

    Some(Match {
        len: idx - start,
        vecmov,
        fused: Op::ArgDot3 {
            dst,
            dir,
            base,
            score,
            count: count as u8,
            cmp,
        },
    })
}

/// Fuses every straight-line directional-search reduction in `ops` into `Op::ArgDot3`.
#[inline(never)]
pub fn fuse(ops: &mut Vec<Op>, _num_regs: usize) {
    if ops.len() < 3 {
        return;
    }
    let targets = collect_jump_targets(ops);
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut i = 0;
    while i < ops.len() {
        remap[i] = out.len() as u32;
        if !targets[i] {
            if let Some(found) = match_at(ops, i).or_else(|| {
                match_reduce(ops, i).map(|r| Match {
                    len: r.len,
                    vecmov: None,
                    fused: r.fused,
                })
            }) {
                if !targets[i + 1..i + found.len].iter().any(|&target| target) {
                    for slot in &mut remap[i + 1..i + found.len] {
                        *slot = out.len() as u32;
                    }
                    if let Some(prefix) = found.vecmov {
                        out.push(prefix);
                    }
                    out.push(found.fused);
                    i += found.len;
                    continue;
                }
            }
        }
        out.push(ops[i]);
        i += 1;
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    *ops = out;
}

/// Tries both commutative operand orders of the first `Dot3`.
fn match_at(ops: &[Op], start: usize) -> Option<Match> {
    let Op::Dot3 { a, b, .. } = *ops.get(start)? else {
        return None;
    };
    if let Some(found) = match_chain(ops, start, a, b) {
        return Some(found);
    }
    if a != b {
        return match_chain(ops, start, b, a);
    }
    None
}

/// A run of `2..=4` constant `Mov`s starting at `i`, as `(length, dst, packed bits)`.
fn constant_run(
    ops: &[Op],
    targets: &[bool],
    known: &HashMap<u16, u32>,
    written_in_ops: &[bool],
    i: usize,
) -> Option<(usize, u16, [u32; 4])> {
    let Op::Mov { dst, src } = *ops.get(i)? else {
        return None;
    };
    if written_in_ops.get(src as usize).copied().unwrap_or(true) {
        return None;
    }
    let mut bits = [0u32; 4];
    bits[0] = *known.get(&src)?;
    let mut len = 1usize;
    while len < 4 {
        if targets.get(i + len).copied().unwrap_or(true) {
            break;
        }
        let Some(Op::Mov { dst: d, src: s }) = ops.get(i + len).copied() else {
            break;
        };
        if d != dst.checked_add(len as u16)? {
            break;
        }
        if written_in_ops.get(s as usize).copied().unwrap_or(true) {
            break;
        }
        let Some(&value) = known.get(&s) else { break };
        bits[len] = value;
        len += 1;
    }
    (len >= 2).then_some((len, dst, bits))
}

/// Packs runs of `2..=4` consecutive constant `Mov`s into one canonical `VecMov`.
#[inline(never)]
#[optimize(size)]
pub fn pack_const_movs(shader: &mut CompiledShader) {
    if shader.ops.len() < 2 {
        return;
    }
    let n = shader.num_regs;
    let mut written_in_ops = vec![false; n];
    for op in &shader.ops {
        op.mark_writes_into(&mut written_in_ops, true);
    }
    let known = constant_reg_values(shader, &written_in_ops);
    if known.is_empty() {
        return;
    }
    let targets = collect_jump_targets(&shader.ops);
    let mut fresh = n;
    let mut created: Vec<(u16, f32)> = Vec::new();
    let mut packed: HashMap<(usize, [u32; 4]), u16> = HashMap::new();
    let mut out = Vec::with_capacity(shader.ops.len());
    let mut remap = vec![0u32; shader.ops.len() + 1];
    let mut i = 0;
    while i < shader.ops.len() {
        remap[i] = out.len() as u32;
        if !targets[i] {
            if let Some((len, dst, bits)) =
                constant_run(&shader.ops, &targets, &known, &written_in_ops, i)
            {
                if let Some(src) =
                    pack_constant_tuple(&bits, len, &mut fresh, &mut created, &mut packed)
                {
                    for slot in &mut remap[i + 1..i + len] {
                        *slot = out.len() as u32;
                    }
                    out.push(Op::VecMov {
                        count: len as u8,
                        dst,
                        src,
                    });
                    i += len;
                    continue;
                }
            }
        }
        out.push(shader.ops[i]);
        i += 1;
    }
    if out.len() == shader.ops.len() {
        return;
    }
    remap[shader.ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    shader.ops = out;
    if !created.is_empty() {
        shader.const_inits.extend(created);
        shader.num_regs = shader.num_regs.max(fresh);
    }
}

/// Leaf mask of a register already known to be a reduction value.
fn leaf_mask(defs: &[(u16, u64)], r: u16) -> Option<u64> {
    defs.iter()
        .find(|(reg, _)| *reg == r)
        .map(|(_, mask)| *mask)
}

/// A straight-line `Max`/`Min` reduction of `count` candidate dot products.
struct Reduce {
    len: usize,
    fused: Op,
}

/// Parses `max`/`min` over `dot(dir, base + 3 * i)` for `i in 0..count`, in any tree shape whose
/// leaves appear in candidate order, returning the longest sound replacement.
#[optimize(size)]
fn reduce_chain(ops: &[Op], start: usize, dir: u16, base: u16) -> Option<Reduce> {
    let w = u32::from(WIDTH);
    let mut defs: Vec<(u16, u64)> = Vec::new();
    let mut is_min: Option<bool> = None;
    let mut leaves = 0u16;
    let mut done: Vec<(usize, u16, u64)> = Vec::new();
    let mut idx = start;
    while let Some(&op) = ops.get(idx) {
        match op {
            Op::Dot3 { dst, a, b } => {
                if leaves >= MAX_REDUCE {
                    return None;
                }
                let cand = base.checked_add(WIDTH.checked_mul(leaves)?)?;
                if !dot_matches(a, b, dir, cand) {
                    break;
                }
                if outside(dst, dir, w)
                    && outside(dst, base, u32::from(WIDTH) * u32::from(leaves + 1))
                {
                    defs.push((dst, 1u64 << leaves));
                    leaves += 1;
                } else {
                    return None;
                }
            }
            Op::Max { dst, a, b } | Op::Min { dst, a, b } => {
                let kind = matches!(op, Op::Min { .. });
                match is_min {
                    Some(prev) if prev != kind => break,
                    Some(_) => {}
                    None => is_min = Some(kind),
                }
                let (Some(ma), Some(mb)) = (leaf_mask(&defs, a), leaf_mask(&defs, b)) else {
                    break;
                };
                if ma & mb != 0 || defs.iter().any(|(r, _)| *r == dst) {
                    break;
                }
                defs.push((dst, ma | mb));
                if leaves >= 2 && ma | mb == (1u64 << leaves) - 1 {
                    done.push((idx, dst, ma | mb));
                }
            }
            _ => break,
        }
        idx += 1;
    }
    let count = leaves;
    let span = WIDTH.checked_mul(count)?;
    base.checked_add(span)?;
    let (end, root, _) = *done.last()?;
    if count < 2 || root != defs.last()?.0 {
        return None;
    }
    let is_min = is_min?;
    let dst = root;
    if !disjoint(dst, w, dir, w) || !disjoint(dst, w, base, u32::from(span)) {
        return None;
    }
    // Intermediates must not clobber the direction or a candidate the chain still reads.
    for &(r, _) in &defs {
        if r == dst {
            continue;
        }
        if !outside(r, dir, w) || !outside(r, base, u32::from(span)) {
            return None;
        }
        // Every intermediate result must be dead after the chain.
        if reads_reg(&ops[end + 1..], r) {
            return None;
        }
    }
    Some(Reduce {
        len: end + 1 - start,
        fused: Op::ReduceDot3 {
            dst,
            dir,
            base,
            count: count as u8,
            is_min,
        },
    })
}

/// Tries both commutative operand orders of the first `Dot3` for a `Max`/`Min` reduction.
fn match_reduce(ops: &[Op], start: usize) -> Option<Reduce> {
    let Op::Dot3 { a, b, .. } = *ops.get(start)? else {
        return None;
    };
    if let Some(found) = reduce_chain(ops, start, a, b) {
        return Some(found);
    }
    if a != b {
        return reduce_chain(ops, start, b, a);
    }
    None
}

/// A `MaskPush`/`MaskedMov`/`MaskPop` window that clears `dst` where `cond` holds.
fn match_clear(ops: &[Op], counts: &[u32], known: &HashMap<u16, u32>, i: usize) -> Option<Op> {
    let Op::MaskPush { cond, skip } = *ops.get(i)? else {
        return None;
    };
    let Op::MaskedMov { dst, src } = *ops.get(i + 1)? else {
        return None;
    };
    if !matches!(ops.get(i + 2), Some(Op::MaskPop)) {
        return None;
    }
    // Only this `MaskPush` may target the pop: any other entry into the window would differ.
    if skip as usize != i + 2
        || counts.get(i + 1).copied().unwrap_or(1) != 0
        || counts.get(i + 2).copied().unwrap_or(2) != 1
    {
        return None;
    }
    if known.get(&src).copied() != Some(0) {
        return None;
    }
    Some(Op::MaskedClearIf { dst, cond })
}

/// Replaces `if (cond) x = 0.0;` mask windows with one `Op::MaskedClearIf`.
#[inline(never)]
pub fn fuse_masked_clears(shader: &mut CompiledShader) {
    if shader.ops.len() < 3 {
        return;
    }
    let n = shader.num_regs;
    let mut written_in_ops = vec![false; n];
    for op in &shader.ops {
        op.mark_writes_into(&mut written_in_ops, true);
    }
    let known = constant_reg_values(shader, &written_in_ops);
    if known.is_empty() {
        return;
    }
    let targets = collect_jump_targets(&shader.ops);
    let counts = super::jump_target_counts(&shader.ops);
    let mut out = Vec::with_capacity(shader.ops.len());
    let mut remap = vec![0u32; shader.ops.len() + 1];
    let mut i = 0;
    while i < shader.ops.len() {
        remap[i] = out.len() as u32;
        if !targets[i] {
            if let Some(op) = match_clear(&shader.ops, &counts, &known, i) {
                for slot in &mut remap[i + 1..i + 3] {
                    *slot = out.len() as u32;
                }
                out.push(op);
                i += 3;
                continue;
            }
        }
        out.push(shader.ops[i]);
        i += 1;
    }
    if out.len() == shader.ops.len() {
        return;
    }
    remap[shader.ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    shader.ops = out;
}

/// Compile-time `dot(dir, seed)` in the VM's exact association order.
fn dot_bits(dir: [u32; 3], seed: [u32; 3]) -> u32 {
    let f = |v: [u32; 3]| {
        [
            f32::from_bits(v[0]),
            f32::from_bits(v[1]),
            f32::from_bits(v[2]),
        ]
    };
    let (d, s) = (f(dir), f(seed));
    (d[0] * s[0] + d[1] * s[1] + d[2] * s[2]).to_bits()
}

/// Index of the positive unit axis in `bits`, when it is exactly `(1,0,0)`, `(0,1,0)` or `(0,0,1)`.
fn unit_axis(bits: &[u32]) -> Option<u16> {
    let one = 1.0f32.to_bits();
    let zero = 0.0f32.to_bits();
    (0..WIDTH).find(|&k| {
        bits.get(k as usize).copied() == Some(one)
            && (0..WIDTH).all(|j| j == k || bits.get(j as usize).copied() == Some(zero))
    })
}

/// Reads the constant bits of `base..base + len`, all of which must be immutable draw constants.
fn constant_range(known: &HashMap<u16, u32>, base: u16, len: u16) -> Option<Vec<u32>> {
    (0..len)
        .map(|k| known.get(&base.checked_add(k)?).copied())
        .collect()
}

/// Fresh packed constant blocks, keyed by their `(count + 1) * 3` bit patterns, so every
/// identical `[init, candidates..]` block shares one base.
type PackedBlocks = HashMap<Vec<u32>, u16>;

/// Allocates (or reuses) the packed block and returns its base register.
#[optimize(size)]
fn pack_seed_block(
    key: &[u32],
    fresh: &mut u16,
    created: &mut Vec<(u16, f32)>,
    packed: &mut PackedBlocks,
) -> Option<u16> {
    if let Some(&base) = packed.get(key) {
        return Some(base);
    }
    let total = u16::try_from(key.len()).ok()?;
    let end = u32::from(*fresh).checked_add(u32::from(total))?;
    if end > u32::from(u16::MAX) + 1 {
        return None;
    }
    let base = *fresh;
    for (k, &bits) in key.iter().enumerate() {
        created.push((base.wrapping_add(k as u16), f32::from_bits(bits)));
    }
    *fresh = base.wrapping_add(total);
    packed.insert(key.to_vec(), base);
    Some(base)
}

/// Rewrites `VecMov{dst,init}; ArgDot3{dst,..,score,count}` as a self-seeded `ArgDot3` whose
/// packed base holds `[init, candidates..]`, dropping the per-fragment seed copy.
fn match_seed(
    ops: &[Op],
    targets: &[bool],
    known: &HashMap<u16, u32>,
    fresh: &mut u16,
    created: &mut Vec<(u16, f32)>,
    packed: &mut PackedBlocks,
    i: usize,
) -> Option<Op> {
    let Op::VecMov {
        count: 3,
        dst,
        src: init,
    } = *ops.get(i)?
    else {
        return None;
    };
    let Op::ArgDot3 {
        dst: d2,
        dir,
        base,
        score,
        count,
        cmp,
    } = *ops.get(i + 1)?
    else {
        return None;
    };
    if d2 != dst
        || score == u16::MAX
        || count == u8::MAX
        || targets.get(i + 1).copied().unwrap_or(true)
    {
        return None;
    }
    let w = u32::from(WIDTH);
    let span = u32::from(WIDTH) * u32::from(count);
    if !disjoint(dst, w, dir, w) || !disjoint(dst, w, base, span) {
        return None;
    }
    if dst != init && !disjoint(dst, w, init, w) {
        return None;
    }
    // `score` must survive the seed copy and must not alias the candidates or the seed block.
    if !outside(score, dst, w) || !outside(score, init, w) || !outside(score, base, span) {
        return None;
    }
    let seed = constant_range(known, init, WIDTH)?;
    let cands = constant_range(known, base, WIDTH * u16::from(count))?;
    let mut exact = match (
        constant_range(known, dir, WIDTH),
        known.get(&score).copied(),
    ) {
        (Some(dir_bits), Some(score_bits)) => {
            dot_bits(
                [dir_bits[0], dir_bits[1], dir_bits[2]],
                [seed[0], seed[1], seed[2]],
            ) == score_bits
        }
        _ => false,
    };
    if !exact {
        if let Some(axis) = unit_axis(&seed) {
            // `dot(dir, (1,0,0))` folds to `dir.x` for finite components, so the seed score is that
            // direction component (`±0` compares equal, so the comparison mask is unchanged).
            exact = dir.checked_add(axis) == Some(score);
        }
    }
    if !exact {
        // The seed score must be exactly the `Dot3` that immediately precedes the copy.
        if let Some(Op::Dot3 { dst: s, a, b }) = i.checked_sub(1).and_then(|j| ops.get(j)).copied()
        {
            exact = !targets[i]
                && s == score
                && dot_matches(a, b, dir, init)
                && outside(score, dir, w)
                && !reads_reg(&ops[i + 2..], score);
        }
    }
    if !exact {
        return None;
    }
    let key: Vec<u32> = seed.iter().chain(cands.iter()).copied().collect();
    let packed_base = pack_seed_block(&key, fresh, created, packed)?;
    Some(Op::ArgDot3 {
        dst,
        dir,
        base: packed_base,
        score: u16::MAX,
        count: count + 1,
        cmp,
    })
}

/// Drops `dst` from `stable` unless the write copies the same constant bits it already declares.
fn recheck(dst: u16, src: u16, known: &HashMap<u16, u32>, stable: &mut HashMap<u16, u32>) {
    if let Some(&want) = stable.get(&dst) {
        if known.get(&src).copied() != Some(want) {
            stable.remove(&dst);
        }
    }
}

/// `known` plus draw constants that `ops` only ever re-stores unchanged. A register whose every
/// write is a `Mov`/`VecMov` from an immutable constant of the same bits holds that value at every
/// program point, so a constant block re-materialised inside a loop still counts as constant.
fn stable_constants(shader: &CompiledShader, known: &HashMap<u16, u32>) -> HashMap<u16, u32> {
    let mut stable: HashMap<u16, u32> = HashMap::new();
    for &(r, v) in &shader.const_inits {
        if !known.contains_key(&r) {
            stable.insert(r, v.to_bits());
        }
    }
    if stable.is_empty() {
        return known.clone();
    }
    for op in &shader.ops {
        match *op {
            Op::Mov { dst, src } | Op::MaskedMov { dst, src } => {
                recheck(dst, src, known, &mut stable);
            }
            Op::VecMov { count, dst, src } | Op::VecMaskedMov { count, dst, src } => {
                for k in 0..u16::from(count) {
                    recheck(dst.wrapping_add(k), src.wrapping_add(k), known, &mut stable);
                }
            }
            _ => {
                let mut written: Vec<u16> = Vec::new();
                op.collect_writes(&mut written);
                for r in written {
                    stable.remove(&r);
                }
            }
        }
    }
    let mut all = known.clone();
    all.extend(stable);
    all
}

/// Self-seeds `ArgDot3` from a packed constant block, deleting the `VecMov` seed copy.
#[inline(never)]
#[optimize(size)]
pub fn self_seed_arg_dot3(shader: &mut CompiledShader) {
    if shader.ops.len() < 2 {
        return;
    }
    let n = shader.num_regs;
    let mut written_in_ops = vec![false; n];
    for op in &shader.ops {
        op.mark_writes_into(&mut written_in_ops, true);
    }
    let known = constant_reg_values(shader, &written_in_ops);
    if known.is_empty() {
        return;
    }
    let known = stable_constants(shader, &known);
    let targets = collect_jump_targets(&shader.ops);
    let mut fresh = n.min(u16::MAX as usize) as u16;
    let mut created: Vec<(u16, f32)> = Vec::new();
    let mut packed: PackedBlocks = HashMap::new();
    let mut out = Vec::with_capacity(shader.ops.len());
    let mut remap = vec![0u32; shader.ops.len() + 1];
    let mut i = 0;
    while i < shader.ops.len() {
        remap[i] = out.len() as u32;
        if !targets[i] {
            if let Some(fused) = match_seed(
                &shader.ops,
                &targets,
                &known,
                &mut fresh,
                &mut created,
                &mut packed,
                i,
            ) {
                for slot in &mut remap[i + 1..i + 2] {
                    *slot = out.len() as u32;
                }
                out.push(fused);
                i += 2;
                continue;
            }
        }
        out.push(shader.ops[i]);
        i += 1;
    }
    if out.len() == shader.ops.len() {
        return;
    }
    remap[shader.ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    shader.ops = out;
    if !created.is_empty() {
        shader.const_inits.extend(created);
        shader.num_regs = shader.num_regs.max(usize::from(fresh));
    }
}
