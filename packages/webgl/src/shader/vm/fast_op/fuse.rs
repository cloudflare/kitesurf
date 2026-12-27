// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

use super::super::SELF_SEED_SCORE;
use super::{FastOp, Tag};
use crate::shader::ir::{CmpOp, VecBinOp, VecUnOp};

/// Replaces the immediate field of `op`, preserving tag and operand bytes.
#[inline(always)]
fn with_imm(op: FastOp, imm: u16) -> FastOp {
    FastOp((op.0 & 0x0000_FFFF_FFFF_FFFF) | ((imm as u64) << 48))
}

/// Builds a fused word from its tag, five operand bytes and immediate.
#[inline(always)]
fn fo(tag: u8, f: [u8; 5], imm: u16) -> Option<FastOp> {
    Some(FastOp::new(tag, f[0], f[1], f[2], f[3], f[4], imm))
}

/// Tags whose immediate field is an op index that moves when ops are fused.
const JUMP_TARGET_TAGS: &[u8] = &[
    Tag::Jump,
    Tag::LoopPush,
    Tag::LoopLt,
    Tag::LoopLtAnd,
    Tag::LoopEnd,
    Tag::MaskPush,
    Tag::IfCmp,
    Tag::MaskElse,
    Tag::ExitIf,
    Tag::ExitIfCmp,
    Tag::EndIfExit,
    Tag::IfCmpMov,
    Tag::MaskElseAdd,
    Tag::EndIfExitMul,
    Tag::MaskPopIfCmp,
    Tag::MaskPopMaskedAddLoopEnd,
    Tag::MaskedAddMaskPopMaskedAddLoopEnd,
    Tag::MulMulAddExitVecBin2,
    Tag::MaskElseAddPop,
    Tag::MaskPushMov,
    Tag::MaskPushMov2,
];

#[inline(always)]
fn jump_target_tag(tag: u8) -> bool {
    JUMP_TARGET_TAGS.contains(&tag)
}

/// `Sub` feeding a `Max`/`Min`: bit 0 of the immediate says which operand slot the subtraction
/// lands in, so the fused body keeps the operand order.
fn sub_min_max(a: FastOp, b: FastOp, tag: u8) -> Option<FastOp> {
    let (other, flag) = if b.b() == a.a() {
        (b.c(), 0u16)
    } else if b.c() == a.a() {
        (b.b(), 1u16)
    } else {
        return None;
    };
    fo(tag, [a.a(), a.b(), a.c(), b.a(), other], flag)
}

/// `dot3(a, b)` followed by a `Max` that reads the dot: the dot stays in a register for the
/// clamp while its destination is still written for later readers.
fn dot3_max(a: FastOp, b: FastOp) -> Option<FastOp> {
    let (other, flag) = if b.b() == a.a() {
        (b.c(), 1u16)
    } else if b.c() == a.a() {
        (b.b(), 0u16)
    } else {
        return None;
    };
    fo(Tag::Dot3Max, [b.a(), a.a(), a.b(), a.c(), other], flag)
}

/// `VecBinS Mul` followed by another `VecBinS` over the same window: `second` picks the fused
/// tag and its immediate flag. Both windows must be disjoint or share a start, and the second
/// scalar must sit outside the first destination window.
fn fuse_vec_bin_s_pair(a: FastOp, b: FastOp, second: VecBinOp) -> Option<FastOp> {
    let count = a.d();
    if a.e() != VecBinOp::Mul as u8
        || b.e() != second as u8
        || b.b() != a.a()
        || b.d() != count
        || count > 4
        || !ranges_disjoint_or_same(a.a(), a.b(), count)
        || !ranges_disjoint_or_same(b.a(), b.b(), count)
        || !ranges_disjoint_or_same(b.a(), a.b(), count)
        || reg_in_window(b.c(), a.a(), count)
    {
        return None;
    }
    let (tag, flag) = match second {
        VecBinOp::Add => (Tag::VecBinSMulAddS, u16::from(a.a() == b.a()) << 8),
        VecBinOp::Sub => (Tag::VecBinSMulSub, 0),
        VecBinOp::SubR => (Tag::VecBinSMulSub, 0x100),
        _ => (Tag::VecBinSMulMul, 0),
    };
    fo(
        tag,
        [a.a(), a.b(), a.c(), b.a(), b.c()],
        u16::from(count) | flag,
    )
}

/// Fuses one adjacent op pair into a single packed op; operands stay single bytes, with the last
/// two packed into the immediate for seven-operand pairs. `next` is the tag after the pair, so a
/// rule that would preempt a longer chain can stand aside for it.
#[inline(always)]
fn fuse_pair(a: FastOp, b: FastOp, next: u8) -> Option<FastOp> {
    let pair_imm = |lo: u8, hi: u8| u16::from(lo) | (u16::from(hi) << 8);
    match (a.tag(), b.tag()) {
        (Tag::Mul, Tag::Fract) if b.b() == a.a() => {
            fo(Tag::MulFract, [a.a(), a.b(), a.c(), b.a(), 0], 0)
        }
        (Tag::Sub, Tag::MulAdd)
            if b.b() == a.a() && b.d() == a.c() && a.a() != a.c() && b.c() != a.a() =>
        {
            fo(Tag::SubMulAddFast, [a.a(), a.b(), a.c(), b.a(), b.c()], 0)
        }
        (Tag::Sub, Tag::MulAdd) => fo(
            Tag::SubMulAdd,
            [a.a(), a.b(), a.c(), b.a(), b.b()],
            pair_imm(b.c(), b.d()),
        ),
        (Tag::MulAdd, Tag::UnaryMath) => fo(
            Tag::MulAddUnary,
            [a.a(), a.b(), a.c(), a.d(), b.a()],
            pair_imm(b.b(), b.c()),
        ),
        (Tag::Sub, Tag::Mul) => fo(
            Tag::SubMul,
            [a.a(), a.b(), a.c(), b.a(), b.b()],
            pair_imm(b.c(), 0),
        ),
        (Tag::Mul, Tag::MaskedMulAdd) => fo(
            Tag::MulMaskedMulAdd,
            [a.a(), a.b(), a.c(), b.a(), b.b()],
            pair_imm(b.c(), b.d()),
        ),
        (Tag::MaskedAdd, Tag::MaskedMulAdd) => fo(
            Tag::MaskedAddMaskedMulAdd,
            [a.a(), a.b(), a.c(), b.a(), b.b()],
            pair_imm(b.c(), b.d()),
        ),
        (Tag::ArgDot3, Tag::VecFmsubS)
            if a.d() == 4
                && a.imm() == SELF_SEED_SCORE
                && a.e() & 0x7F == CmpOp::Gt as u8
                && a.e() & 0x80 != 0
                && b.e() == 3 =>
        {
            fo(
                Tag::ArgDot3VecFmsub,
                [a.a(), a.b(), a.c(), b.a(), b.b()],
                pair_imm(b.c(), b.d()),
            )
        }
        (Tag::IfCmp, Tag::MaskedMov) => {
            fo(Tag::IfCmpMov, [a.a(), a.b(), a.c(), b.a(), b.b()], a.imm())
        }
        (Tag::MaskElse, Tag::MaskedAdd) => {
            fo(Tag::MaskElseAdd, [b.a(), b.b(), b.c(), 0, 0], a.imm())
        }
        (Tag::Mul, Tag::Max) => fo(
            Tag::MulMax,
            [a.a(), a.b(), a.c(), b.a(), b.b()],
            b.c().into(),
        ),
        (Tag::EndIfExit, Tag::Mul) => {
            fo(Tag::EndIfExitMul, [a.a(), b.a(), b.b(), b.c(), 0], a.imm())
        }
        (Tag::Gt, Tag::Gt) => fo(Tag::GtGt, [a.a(), a.b(), a.c(), b.a(), b.b()], b.c().into()),
        (Tag::Or, Tag::MaskedClearIf) => {
            fo(Tag::OrMaskedClearIf, [a.a(), a.b(), a.c(), b.a(), b.b()], 0)
        }
        (Tag::MaskPop, Tag::MaskedAdd) => fo(Tag::MaskPopMaskedAdd, [b.a(), b.b(), b.c(), 0, 0], 0),
        (Tag::MaskPop, Tag::IfCmp) => fo(Tag::MaskPopIfCmp, [b.a(), b.b(), b.c(), 0, 0], b.imm()),
        (Tag::MaskPopMaskedAdd, Tag::LoopEnd) => fo(
            Tag::MaskPopMaskedAddLoopEnd,
            [a.a(), a.b(), a.c(), 0, 0],
            b.imm(),
        ),
        (Tag::MaskedAdd, Tag::MaskPopMaskedAddLoopEnd)
            if a.b() == a.a() && b.b() == b.a() && a.c() == b.c() && a.c() != a.a() =>
        {
            let f = [a.a(), b.a(), a.c(), 0, 0];
            fo(Tag::MaskedAddMaskPopMaskedAddLoopEnd, f, b.imm())
        }
        (Tag::Add, Tag::Mul) => {
            let fast = if b.b() == a.a() { 0x8000 } else { 0 };
            let f = [a.a(), a.b(), a.c(), b.a(), b.b()];
            fo(Tag::AddMul, f, u16::from(b.c()) | fast)
        }
        (Tag::MulAddUnary, Tag::MulFract)
            if a.imm() as u8 == a.a() && b.a() == a.a() && b.b() == a.e() && b.d() == a.e() =>
        {
            // Bit 7 of the high immediate byte marks a hash step whose intermediate writes
            // cannot alias `b.c()`, so the hot arm runs it without per-op alias checks.
            let safe = b.c() != a.a() && b.c() != a.e() && a.e() != a.a();
            let code = (a.imm() >> 8) as u8 | if safe { 0x80 } else { 0 };
            let f = [a.a(), a.b(), a.c(), a.d(), a.e()];
            fo(Tag::MulAddUnaryMulFract, f, pair_imm(b.c(), code))
        }
        // Two masked moves stay independent only when they write different slots: the fused body
        // reads both old values before either store, so a shared destination would see the first
        // store instead of the pre-pair value the second move reads. The first destination must
        // also not be the second source, which the unfused pair would read after the first store.
        (Tag::MaskedMov, Tag::MaskedMov) if a.a() != b.a() && a.a() != b.b() => {
            fo(Tag::MaskedMov2, [a.a(), a.b(), b.a(), b.b(), 0], 0)
        }
        // A `MulAdd` feeding a unary op already chains into `MulAddUnary` + `MulFract`, which is
        // shorter than taking the `Mul` here and leaving the unary pair split.
        (Tag::Mul, Tag::MulAdd) if b.d() == a.a() && next != Tag::UnaryMath => fo(
            Tag::MulMulAdd,
            [a.a(), a.b(), a.c(), b.a(), b.b()],
            b.c().into(),
        ),
        // `Max`/`Min` read their result in either operand slot, so the flag in the immediate says
        // which side the subtraction lands on and the fused body keeps the operand order.
        (Tag::Sub, Tag::Max) => sub_min_max(a, b, Tag::SubMax),
        (Tag::Sub, Tag::Min) => sub_min_max(a, b, Tag::SubMin),
        // Two unrelated multiplies: the fused body loads both operand pairs before the first
        // store, so the first destination must not be an operand of the second.
        (Tag::Mul, Tag::Mul) if a.a() != b.b() && a.a() != b.c() => {
            fo(Tag::Mul2, [a.a(), a.b(), a.c(), b.b(), b.c()], b.a().into())
        }
        (Tag::MulAdd, Tag::MulAdd) if b.d() == a.a() => fo(
            Tag::MulAddMulAdd,
            [a.a(), a.b(), a.c(), a.d(), b.a()],
            pair_imm(b.b(), b.c()),
        ),
        (Tag::MaskPush, Tag::MaskedMov) => {
            fo(Tag::MaskPushMov, [a.a(), b.a(), b.b(), 0, 0], a.imm())
        }
        (Tag::MaskPush, Tag::MaskedMov2) => fo(
            Tag::MaskPushMov2,
            [a.a(), b.a(), b.b(), b.c(), b.d()],
            a.imm(),
        ),
        (Tag::Div, Tag::Lt) => fo(
            Tag::DivLt,
            [a.a(), a.b(), a.c(), b.a(), b.b()],
            b.c().into(),
        ),
        (Tag::Max, Tag::Min) => fo(
            Tag::MaxMin,
            [a.a(), a.b(), a.c(), b.a(), b.b()],
            b.c().into(),
        ),
        // `sqrt(b*b + c*c)` with the multiply-add destination read by the root and the multiply
        // destination overwritten by it: the product stays local instead of round-tripping.
        (Tag::MulMulAdd, Tag::Sqrt)
            if b.a() == a.a() && b.b() == a.d() && a.a() != a.e() && a.a() != a.imm() as u8 =>
        {
            fo(
                Tag::SqrtMulMulAdd,
                [a.a(), a.b(), a.c(), a.d(), a.e()],
                a.imm(),
            )
        }
        // `max(fwidth(x), eps)`: bit 0 of the immediate marks a fused max whose destination and
        // other operand ride in `d` and `e`; the derivative stays in a register for the max.
        (Tag::Deriv, Tag::Max) if a.imm() == 0 && a.c() == 2 && b.b() == a.a() => {
            fo(Tag::Deriv, [a.a(), a.b(), a.c(), b.a(), b.c()], 1)
        }
        (Tag::VecLoadInput, Tag::ReturnVec4)
            if a.b() == 4 && b.a() == a.a() && a.imm() <= u8::MAX as u16 =>
        {
            fo(
                Tag::VecLoadInputReturnVec4,
                [a.a(), a.imm() as u8, 0, 0, 0],
                0,
            )
        }
        (Tag::LoadInput, Tag::StoreOutput) if b.a() == a.a() && b.imm() <= u8::MAX as u16 => fo(
            Tag::LoadInputStoreOutput,
            [a.a(), b.imm() as u8, 0, 0, 0],
            a.imm(),
        ),
        (Tag::VecBinS, Tag::VecBinS) => match b.e() {
            x if x == VecBinOp::Add as u8 => fuse_vec_bin_s_pair(a, b, VecBinOp::Add),
            x if x == VecBinOp::Sub as u8 => fuse_vec_bin_s_pair(a, b, VecBinOp::Sub),
            x if x == VecBinOp::SubR as u8 => fuse_vec_bin_s_pair(a, b, VecBinOp::SubR),
            x if x == VecBinOp::Mul as u8 => fuse_vec_bin_s_pair(a, b, VecBinOp::Mul),
            _ => None,
        },
        // Three-lane vector add/sub followed by the normalization of its result: the difference
        // stays in locals instead of round-tripping through the register file.
        (Tag::VecBin, Tag::Norm3)
            if a.d() == 3
                && b.b() == a.a()
                && (a.e() == VecBinOp::Add as u8 || a.e() == VecBinOp::Sub as u8)
                && ranges_disjoint_or_same(a.a(), a.b(), 3)
                && ranges_disjoint_or_same(a.a(), a.c(), 3) =>
        {
            fo(Tag::VecBinNorm3, [b.a(), a.a(), a.b(), a.c(), a.e()], 0)
        }
        (Tag::Dot3, Tag::Max) => dot3_max(a, b),
        (Tag::VecClampS, Tag::Sample2DShadow)
            if a.e() == 2
                && a.a() != u8::MAX
                && b.imm() == 0
                && b.e() < 0x80
                && b.b() == a.a()
                && b.c() == a.a().wrapping_add(1) =>
        {
            let imm = u16::from(a.c()) | (u16::from(a.d()) << 8);
            fo(
                Tag::Sample2DShadow,
                [b.a(), a.a(), a.b(), b.d(), b.e() | 0x80],
                imm,
            )
        }
        _ => None,
    }
}

/// True when two equal-length register windows `a..a + count` and `b..b + count` never overlap.
#[inline(always)]
fn ranges_disjoint(a: u8, b: u8, count: u8) -> bool {
    let (a, b, n) = (u16::from(a), u16::from(b), u16::from(count));
    a + n <= b || b + n <= a
}

/// True when two equal-length windows are either disjoint or start at the same register, where a
/// lane reads a slot before writing the same slot.
#[inline(always)]
fn ranges_disjoint_or_same(a: u8, b: u8, count: u8) -> bool {
    a == b || ranges_disjoint(a, b, count)
}

/// True when every `(a, b)` window pair of `pairs` is disjoint or starts at the same register.
fn all_disjoint_or_same(pairs: &[(u8, u8)], count: u8) -> bool {
    pairs
        .iter()
        .all(|&(a, b)| ranges_disjoint_or_same(a, b, count))
}

/// True when register `r` lies inside the `count`-slot window starting at `base`.
#[inline(always)]
fn reg_in_window(r: u8, base: u8, count: u8) -> bool {
    let (r, base, end) = (
        u16::from(r),
        u16::from(base),
        u16::from(base) + u16::from(count),
    );
    r >= base && r < end
}

/// Fuses `VecFmaddS`, `VecUn Floor` and `VecUn Fract` on the same destination into one packed op.
/// Both unary ops must read the fmadd result and share its lane count. A `MaskPush` guarding two
/// independent masked moves also folds into one op so the push and both moves stay a single
/// dispatch.
#[inline(always)]
fn fuse_triple(a: FastOp, b: FastOp, c: FastOp) -> Option<FastOp> {
    if a.tag() == Tag::MaskPush && b.tag() == Tag::MaskedMov && c.tag() == Tag::MaskedMov {
        if b.a() != c.a() && b.a() != c.b() {
            let f = [a.a(), b.a(), b.b(), c.a(), c.b()];
            return fo(Tag::MaskPushMov2, f, a.imm());
        }
        return None;
    }
    // Three consecutive `pow`s over contiguous register windows with one shared exponent
    // collapse into one `BinaryMath` word with a nonzero `e` count; `exec_pow_vec_fast` runs
    // the window with one uniform-exponent check and one splat.
    if a.tag() == Tag::BinaryMath
        && b.tag() == Tag::BinaryMath
        && c.tag() == Tag::BinaryMath
        && [a, b, c]
            .iter()
            .all(|op| op.d() == 0 && op.e() == 0 && op.imm() == 0)
    {
        let (dst, src, exp) = (a.a(), a.b(), a.c());
        if dst < 254
            && src < 254
            && b.a() == dst + 1
            && c.a() == dst + 2
            && b.b() == src + 1
            && c.b() == src + 2
            && b.c() == exp
            && c.c() == exp
            && !reg_in_window(exp, dst, 3)
            && ranges_disjoint_or_same(dst, src, 3)
        {
            return fo(Tag::BinaryMath, [dst, src, exp, 0, 3], 0);
        }
    }
    // `z.xy * z.xy` feeding a dot product, an early-exit compare on that dot and a second
    // `z.xy * z.xy`: the second multiply reuses the first square and the source of the dot.
    if a.tag() == Tag::MulMulAdd && b.tag() == Tag::ExitIfCmp && c.tag() == Tag::VecBin {
        let sd = u16::from(a.a());
        let ss = u16::from(a.b());
        let disjoint = sd + 1 < ss || ss + 1 < sd;
        if a.c() == a.b()
            && a.imm() <= u16::from(u8::MAX)
            && a.e() == a.imm() as u8
            && a.d() == a.a().wrapping_add(1)
            && a.e() == a.b().wrapping_add(1)
            && b.ra() == a.rd()
            && c.e() == VecBinOp::Mul as u8
            && c.rd() == 2
            && c.rb() == c.rc()
            && c.ra() == a.ra()
            && c.rb() == a.rb()
            && disjoint
            && b.c() != a.b()
            && b.c() != a.b().wrapping_add(1)
            && b.c() != a.a()
            && u16::from(b.b()) != a.rd()
            && u16::from(b.c()) != a.rd()
        {
            let f = [a.a(), a.b(), b.b(), b.c(), b.d()];
            return fo(Tag::MulMulAddExitVecBin2, f, b.imm());
        }
    }
    if a.tag() == Tag::Sub && b.tag() == Tag::Div && c.tag() == Tag::Clamp {
        if b.b() == a.a()
            && c.b() == b.a()
            && c.a() == a.a()
            && b.a() != a.a()
            && b.c() != a.a()
            && c.c() != a.a()
            && c.d() != a.a()
            && c.c() != b.a()
            && c.d() != b.a()
        {
            let imm = u16::from(c.c()) | (u16::from(c.d()) << 8);
            let f = [a.a(), a.b(), a.c(), b.a(), b.c()];
            return fo(Tag::SubDivClamp, f, imm);
        }
        return None;
    }
    if a.tag() != Tag::VecFmaddS
        || b.tag() != Tag::VecUn
        || c.tag() != Tag::VecUn
        || b.e() != VecUnOp::Floor as u8
        || c.e() != VecUnOp::Fract as u8
        || b.b() != a.a()
        || c.b() != a.a()
        || b.d() != a.e()
        || c.d() != a.e()
    {
        return None;
    }
    let count = a.e();
    let safe = ranges_disjoint(b.a(), a.a(), count)
        && all_disjoint_or_same(
            &[
                (c.a(), a.a()),
                (b.a(), c.a()),
                (b.a(), a.b()),
                (b.a(), a.d()),
                (c.a(), a.b()),
                (c.a(), a.d()),
            ],
            count,
        );
    // Bit 15 marks interleave-safe register windows so the hot arm runs one lane at a time.
    let imm = u16::from(c.a()) | (u16::from(count) << 8) | if safe { 0x8000 } else { 0 };
    let f = [a.a(), a.b(), a.c(), a.d(), b.a()];
    fo(Tag::VecFmaddFloorFract, f, imm)
}

/// Fuses `VecLoadInput`, a following `LoadInputStoreOutput` of another register, and
/// `ReturnVec4` of the loaded window into one super-op.
fn fuse_vec_load_return(a: FastOp, b: FastOp, c: FastOp) -> Option<FastOp> {
    if a.tag() != Tag::VecLoadInput
        || b.tag() != Tag::LoadInputStoreOutput
        || c.tag() != Tag::ReturnVec4
    {
        return None;
    }
    if a.b() != 4
        || c.a() != a.a()
        || a.imm() > u8::MAX as u16
        || b.imm() > u8::MAX as u16
        || reg_in_window(b.a(), a.a(), 4)
    {
        return None;
    }
    let f = [a.a(), a.imm() as u8, b.a(), b.b(), b.imm() as u8];
    fo(Tag::VecLoadInputReturnVec4, f, 1)
}

/// Applies the adjacent-op peepholes until no rule fires, remapping jump targets.
pub(super) fn fuse_ops(raw: &[FastOp]) -> Option<Vec<FastOp>> {
    let mut cur = fuse_pass(raw)?;
    for _ in 0..3 {
        let next = fuse_pass(&cur)?;
        if next.len() == cur.len() {
            return Some(next);
        }
        cur = next;
    }
    Some(cur)
}

/// Appends one fused word at the current output position and maps `span` source ops onto it.
fn emit_group(
    out: &mut Vec<FastOp>,
    map: &mut [u16],
    i: usize,
    span: usize,
    op: FastOp,
) -> Option<()> {
    let at = u16::try_from(out.len()).ok()?;
    out.push(op);
    for k in 0..span {
        map[i + k] = at;
    }
    Some(())
}

/// One peephole sweep over the adjacent-op pairs and triples.
fn fuse_pass(raw: &[FastOp]) -> Option<Vec<FastOp>> {
    let n = raw.len();
    let mut targets = vec![false; n + 1];
    let mut target_hits = vec![0u16; n + 1];
    for op in raw {
        if jump_target_tag(op.tag()) {
            let t = usize::from(op.imm());
            if t > n {
                return None;
            }
            targets[t] = true;
            target_hits[t] = target_hits[t].saturating_add(1);
        }
    }
    let mut out = Vec::with_capacity(n);
    let mut map = vec![0u16; n + 1];
    let mut i = 0usize;
    while i < n {
        // `MaskElse` skips to the following `MaskPop` when no lane is active, so folding the
        // pop into the op still runs it on both paths; the skip target becomes the op after.
        if i + 1 < n
            && raw[i].tag() == Tag::MaskElseAdd
            && raw[i + 1].tag() == Tag::MaskPop
            && usize::from(raw[i].imm()) == i + 1
            && target_hits[i + 1] == 1
        {
            let next = u16::try_from(i + 2).ok()?;
            let f = [raw[i].a(), raw[i].b(), raw[i].c(), 0, 0];
            emit_group(&mut out, &mut map, i, 2, fo(Tag::MaskElseAddPop, f, next)?)?;
            i += 2;
            continue;
        }
        if i + 2 < n && !targets[i + 1] && !targets[i + 2] {
            let (x, y, z) = (raw[i], raw[i + 1], raw[i + 2]);
            if let Some(fused) = fuse_triple(x, y, z) {
                emit_group(&mut out, &mut map, i, 3, fused)?;
                i += 3;
                continue;
            }
            if let Some(fused) = fuse_vec_load_return(x, y, z) {
                emit_group(&mut out, &mut map, i, 3, fused)?;
                i += 3;
                continue;
            }
        }
        let else_heads_target = raw[i].tag() != Tag::MaskElse || targets[i];
        if else_heads_target && i + 1 < n && !targets[i + 1] {
            let next = if i + 2 < n {
                raw[i + 2].tag()
            } else {
                Tag::Slow
            };
            if let Some(fused) = fuse_pair(raw[i], raw[i + 1], next) {
                emit_group(&mut out, &mut map, i, 2, fused)?;
                i += 2;
                continue;
            }
        }
        emit_group(&mut out, &mut map, i, 1, raw[i])?;
        i += 1;
    }
    map[n] = u16::try_from(out.len()).ok()?;
    for op in &mut out {
        if jump_target_tag(op.tag()) {
            *op = with_imm(*op, map[usize::from(op.imm())]);
        }
    }
    Some(out)
}
