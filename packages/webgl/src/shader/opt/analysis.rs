// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Op inspection visitors, control-flow helpers, reference adjacency, and bounds verification.

use super::*;

/// One register operand of an op, as a lane span.
#[derive(Clone, Copy)]
pub(super) struct RegSpan {
    /// First register the span names.
    pub(super) base: u16,
    /// Lanes the span covers: 1 for `Scalar`, the lane count for `Range` and `Broadcast`.
    pub(super) len: u32,
    pub(super) kind: SpanKind,
    /// Kept out of `for_each_range`: `ArgDot3`'s `dst` write when `score == u16::MAX`.
    pub(super) hidden: bool,
}

/// How a `RegSpan` names its registers.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SpanKind {
    /// One register, named once.
    Scalar,
    /// The contiguous run `base..base + len`.
    Range,
    /// One register read once per lane of a `len`-lane operand (Smoothstep's broadcast edges).
    Broadcast,
}

/// A span that names no lane, for initializing the inline operand lists.
const NO_SPAN: RegSpan = RegSpan {
    base: 0,
    len: 0,
    kind: SpanKind::Scalar,
    hidden: false,
};

/// Most read operands one op has (`BitfieldInsert`, `ArgDot3`).
const MAX_READS: usize = 4;
/// Most write operands one op has (`SinCos` writes two registers).
const MAX_WRITES: usize = 2;

/// Lane count of an indexed array operand: `len` entries of `stride` registers.
fn span_len(len: u16, stride: u8) -> u32 {
    u32::from(len).saturating_mul(u32::from(stride))
}

impl RegSpan {
    fn new(base: u16, len: u32, kind: SpanKind) -> RegSpan {
        RegSpan {
            base,
            len,
            kind,
            hidden: false,
        }
    }

    fn scalar(base: u16) -> RegSpan {
        RegSpan::new(base, 1, SpanKind::Scalar)
    }

    fn range(base: u16, len: u32) -> RegSpan {
        RegSpan::new(base, len, SpanKind::Range)
    }

    fn broadcast(base: u16, len: u32) -> RegSpan {
        RegSpan::new(base, len, SpanKind::Broadcast)
    }

    /// Largest `register + 1` this span touches, or zero when it names no lane.
    fn max_end(&self) -> usize {
        match self.kind {
            SpanKind::Range => span_max_end(self.base, self.len),
            SpanKind::Scalar | SpanKind::Broadcast => {
                if self.len == 0 {
                    0
                } else {
                    usize::from(self.base) + 1
                }
            }
        }
    }

    /// True when this span touches a register in `base..base + len`.
    fn hits_query(&self, base: u16, len: u32) -> bool {
        match self.kind {
            SpanKind::Range => span_hits_query(self.base, self.len, base, len),
            SpanKind::Scalar | SpanKind::Broadcast => {
                self.len != 0 && in_query(self.base, base, len)
            }
        }
    }

    /// True when this span touches register `r`.
    fn has_reg(&self, reg: u16) -> bool {
        match self.kind {
            SpanKind::Range => lane_has(reg, self.base, self.len),
            SpanKind::Scalar | SpanKind::Broadcast => self.len != 0 && self.base == reg,
        }
    }

    /// Marks every register this span touches in `flags`.
    fn mark(&self, flags: &mut [bool], value: bool) {
        match self.kind {
            SpanKind::Range => mark_span(flags, self.base, self.len, value),
            SpanKind::Scalar | SpanKind::Broadcast => {
                if self.len != 0 {
                    mark_reg(flags, self.base, value);
                }
            }
        }
    }

    /// Adds one to every register this span touches in `counts`.
    fn bump(&self, counts: &mut [u32]) {
        match self.kind {
            SpanKind::Range => bump_span(counts, self.base, self.len),
            SpanKind::Scalar => bump_reg(counts, self.base),
            SpanKind::Broadcast => {
                for _ in 0..self.len {
                    bump_reg(counts, self.base);
                }
            }
        }
    }

    /// Appends every register this span names to `out`, in lane order.
    fn push_lanes(&self, out: &mut Vec<u16>) {
        match self.kind {
            SpanKind::Range => push_span(out, self.base, self.len),
            SpanKind::Scalar => out.push(self.base),
            SpanKind::Broadcast => {
                for _ in 0..self.len {
                    out.push(self.base);
                }
            }
        }
    }

    /// Calls `f` once per register this span names, in lane order.
    fn each_lane(&self, mut f: impl FnMut(u16)) {
        match self.kind {
            SpanKind::Range => {
                for k in 0..self.len {
                    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::Acquire);
                    f(self.base.wrapping_add(k as u16));
                }
            }
            SpanKind::Scalar => f(self.base),
            SpanKind::Broadcast => {
                for _ in 0..self.len {
                    f(self.base);
                }
            }
        }
    }

    /// Reports this span to a `for_each_range` walker as `(base, lane count)`; a broadcast edge
    /// counts as the one register it names, and a scalar span is not a range.
    fn visit_range(&self, f: &mut dyn FnMut(u16, usize)) {
        match self.kind {
            SpanKind::Range => f(self.base, self.len as usize),
            SpanKind::Broadcast => f(self.base, 1),
            SpanKind::Scalar => {}
        }
    }
}

/// One op's register operands as fixed-size inline lists, so inspection never allocates.
pub(super) struct OpOperands {
    reads: [RegSpan; MAX_READS],
    writes: [RegSpan; MAX_WRITES],
    nreads: usize,
    nwrites: usize,
}

impl OpOperands {
    fn new() -> OpOperands {
        OpOperands {
            reads: [NO_SPAN; MAX_READS],
            writes: [NO_SPAN; MAX_WRITES],
            nreads: 0,
            nwrites: 0,
        }
    }

    pub(super) fn reads(&self) -> &[RegSpan] {
        &self.reads[..self.nreads]
    }

    pub(super) fn writes(&self) -> &[RegSpan] {
        &self.writes[..self.nwrites]
    }

    fn read_one(&mut self, base: u16) {
        self.push_read(RegSpan::scalar(base));
    }

    fn read_range(&mut self, base: u16, len: u32) {
        self.push_read(RegSpan::range(base, len));
    }

    fn write_one(&mut self, base: u16) {
        self.push_write(RegSpan::scalar(base));
    }

    fn write_range(&mut self, base: u16, len: u32) {
        self.push_write(RegSpan::range(base, len));
    }

    /// Adds the span a `visit_regs_mut` callback reported, in its read and/or write list.
    fn push_role(&mut self, role: RegRole, base: u16, len: u32) {
        match role {
            RegRole::ReadScalar => self.read_one(base),
            // An exit gate flag is read and written, and never retargeted through the read.
            RegRole::ReadGate => {
                self.read_one(base);
                self.write_one(base);
            }
            RegRole::ReadBroadcast => self.push_read(RegSpan::broadcast(base, len)),
            RegRole::ReadRange | RegRole::ReadIndexed => self.read_range(base, len),
            RegRole::ReadWriteRange => {
                self.read_range(base, len);
                self.write_range(base, len);
            }
            RegRole::WriteScalar => self.write_one(base),
            RegRole::WriteRange => self.write_range(base, len),
            RegRole::WriteRangeHidden => {
                let mut span = RegSpan::range(base, len);
                span.hidden = true;
                self.push_write(span);
            }
        }
    }

    /// Adds a read span. The list is sized for every op in the IR, so an overrun is a bug in
    /// `visit_regs_mut` and panics instead of dropping an operand.
    fn push_read(&mut self, span: RegSpan) {
        self.reads[self.nreads] = span;
        self.nreads += 1;
    }

    fn push_write(&mut self, span: RegSpan) {
        self.writes[self.nwrites] = span;
        self.nwrites += 1;
    }
}

/// What a `visit_regs_mut` callback is looking at.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum RegRole {
    /// Single-register read the scalar-read walkers may retarget.
    ReadScalar,
    /// Scalar read broadcast across its lanes (Smoothstep's flagged edges): one register, still
    /// retargeted by the scalar-read walkers.
    ReadBroadcast,
    /// Read-modify-write exit gate flag: read, but never retargeted, because rewriting the read
    /// would retarget the write.
    ReadGate,
    /// Base of a contiguous read span of `len` registers.
    ReadRange,
    /// Base of an indexed array read (`LoadRegIndexed`): a read range only `operands` reports.
    ReadIndexed,
    /// Base of a span the op both reads and writes (`StoreRegIndexed`, seeded `ArgDot3`).
    ReadWriteRange,
    /// Single-register write.
    WriteScalar,
    /// Base of a contiguous write span of `len` registers.
    WriteRange,
    /// `ArgDot3`'s `dst` write when the scan self-seeds: a write hidden from `for_each_range`.
    WriteRangeHidden,
}

impl Op {
    /// Jump target of a control-flow op, if it has one.
    pub(super) fn jump_target(&self) -> Option<u32> {
        match *self {
            Op::Jump { target }
            | Op::LoopEnd { target }
            | Op::LoopPush { exit: target, .. }
            | Op::LoopLt { exit: target, .. }
            | Op::LoopLtAnd { exit: target, .. }
            | Op::MaskPush { skip: target, .. }
            | Op::IfCmp { skip: target, .. }
            | Op::ExitIf { skip: target, .. }
            | Op::ExitIfCmp { skip: target, .. }
            | Op::EndIfExit { skip: target, .. }
            | Op::MaskElse { skip: target } => Some(target),
            _ => None,
        }
    }

    pub(super) fn remap_target(&mut self, remap: &[u32]) {
        match self {
            Op::Jump { target }
            | Op::LoopEnd { target }
            | Op::LoopPush { exit: target, .. }
            | Op::LoopLt { exit: target, .. }
            | Op::LoopLtAnd { exit: target, .. }
            | Op::MaskPush { skip: target, .. }
            | Op::IfCmp { skip: target, .. }
            | Op::ExitIf { skip: target, .. }
            | Op::ExitIfCmp { skip: target, .. }
            | Op::EndIfExit { skip: target, .. }
            | Op::MaskElse { skip: target } => {
                if let Some(mapped) = remap.get(*target as usize) {
                    *target = *mapped;
                }
            }
            _ => {}
        }
    }

    /// Ends a straight-line block: control flow, a mask pop, or a lane retirement.
    pub(super) fn is_control(&self) -> bool {
        matches!(
            self,
            Op::Jump { .. }
                | Op::LoopEnd { .. }
                | Op::LoopPush { .. }
                | Op::LoopLt { .. }
                | Op::LoopLtAnd { .. }
                | Op::MaskPush { .. }
                | Op::IfCmp { .. }
                | Op::ExitIf { .. }
                | Op::ExitIfCmp { .. }
                | Op::EndIfExit { .. }
                | Op::MaskElse { .. }
                | Op::MaskPop
                | Op::ReturnVec4 { .. }
        )
    }

    /// Texture sampling and fetch ops, which `is_reorder_barrier` keeps in place.
    pub(super) fn is_sampler(&self) -> bool {
        matches!(
            self,
            Op::Sample2D { .. }
                | Op::Sample2DLod { .. }
                | Op::SampleCube { .. }
                | Op::TexelFetch2D { .. }
                | Op::SampleCubeLod { .. }
                | Op::Sample2DShadow { .. }
                | Op::SampleCubeShadow { .. }
                | Op::Sample2DArrayShadow { .. }
                | Op::Sample2DArray { .. }
                | Op::Sample2DArrayLod { .. }
                | Op::Sample3D { .. }
                | Op::Sample3DLod { .. }
                | Op::TexelFetch2DArray { .. }
                | Op::TexelFetch3D { .. }
        )
    }

    /// Ops that must survive dead-op elimination even when their writes are unread.
    pub(super) fn is_root(&self) -> bool {
        matches!(
            self,
            Op::StoreOutput { .. }
                | Op::VecStoreOutput { .. }
                | Op::StoreRegIndexed { .. }
                | Op::Discard
                | Op::ReturnVec4 { .. }
                | Op::Jump { .. }
                | Op::LoopEnd { .. }
                | Op::LoopPush { .. }
                | Op::LoopLt { .. }
                | Op::LoopLtAnd { .. }
                | Op::MaskPush { .. }
                | Op::IfCmp { .. }
                | Op::ExitIf { .. }
                | Op::ExitIfCmp { .. }
                | Op::EndIfExit { .. }
                | Op::MaskElse { .. }
                | Op::MaskPop
        )
    }

    /// Root ops that also write a register, so liveness can test a writer without a control-flow
    /// scan: every other root op reports `writes_any == false` and seeds on that path already.
    pub(super) fn is_writing_root(&self) -> bool {
        matches!(
            self,
            Op::StoreRegIndexed { .. }
                | Op::ExitIf { .. }
                | Op::ExitIfCmp { .. }
                | Op::EndIfExit { .. }
        )
    }

    /// Register operands of this op as fixed-size inline span lists. One outlined table serves
    /// every read and write walker below.
    #[inline(never)]
    pub(super) fn operands(&self) -> OpOperands {
        let mut op = *self;
        let mut ops = OpOperands::new();
        {
            let mut collect = |role: RegRole, base: &mut u16, len: u32| {
                ops.push_role(role, *base, len);
            };
            op.visit_regs_mut(&mut collect);
        }
        ops
    }

    /// True when this op reads a register in `base..base + len`.
    pub(super) fn reads_in_range(&self, base: u16, len: u32) -> bool {
        self.operands()
            .reads()
            .iter()
            .any(|s| s.hits_query(base, len))
    }

    /// True when this op reads register `r`.
    pub(super) fn reads_reg(&self, reg: u16) -> bool {
        self.operands().reads().iter().any(|s| s.has_reg(reg))
    }

    /// True when this op writes a register in `base..base + len`.
    pub(super) fn writes_in_range(&self, base: u16, len: u32) -> bool {
        self.operands()
            .writes()
            .iter()
            .any(|s| s.hits_query(base, len))
    }

    /// True when this op writes register `r`.
    pub(super) fn writes_reg(&self, reg: u16) -> bool {
        self.operands().writes().iter().any(|s| s.has_reg(reg))
    }

    /// Largest `register + 1` this op reads, or zero when it reads none.
    pub(super) fn max_read_end(&self) -> usize {
        let ops = self.operands();
        ops.reads().iter().map(RegSpan::max_end).max().unwrap_or(0)
    }

    /// Largest `register + 1` this op writes, or zero when it writes none.
    pub(super) fn max_write_end(&self) -> usize {
        let ops = self.operands();
        ops.writes().iter().map(RegSpan::max_end).max().unwrap_or(0)
    }

    /// Marks every register this op reads in `flags`.
    pub(super) fn mark_reads_into(&self, flags: &mut [bool], value: bool) {
        for span in self.operands().reads() {
            span.mark(flags, value);
        }
    }

    /// Marks every register this op writes in `flags`.
    pub(super) fn mark_writes_into(&self, flags: &mut [bool], value: bool) {
        for span in self.operands().writes() {
            span.mark(flags, value);
        }
    }

    /// Counts every register this op reads in `counts`.
    pub(super) fn bump_reads_into(&self, counts: &mut [u32]) {
        for span in self.operands().reads() {
            span.bump(counts);
        }
    }

    /// Counts every register this op writes in `counts`.
    pub(super) fn bump_writes_into(&self, counts: &mut [u32]) {
        for span in self.operands().writes() {
            span.bump(counts);
        }
    }

    /// Appends every register this op reads to `out`, in lane order.
    pub(super) fn collect_reads(&self, out: &mut Vec<u16>) {
        for span in self.operands().reads() {
            span.push_lanes(out);
        }
    }

    /// Appends every register this op writes to `out`, in lane order.
    pub(super) fn collect_writes(&self, out: &mut Vec<u16>) {
        for span in self.operands().writes() {
            span.push_lanes(out);
        }
    }

    /// Records every read/write site of this op in the adjacency fill pass.
    pub(super) fn fill_sites<const WRITES: bool>(
        &self,
        cursor: &mut [u32],
        idx: &mut [u32],
        site: u32,
    ) {
        let ops = self.operands();
        let spans = if WRITES { ops.writes() } else { ops.reads() };
        for span in spans {
            span.each_lane(|r| fill_site(cursor, idx, r, site));
        }
    }

    /// Marks every register this op reads live and queues newly live registers.
    pub(super) fn mark_live_reads(&self, live: &mut [bool], queue: &mut Vec<u16>) {
        for span in self.operands().reads() {
            span.each_lane(|r| mark_live_reg(live, queue, r));
        }
    }

    /// Marks every register this op writes tainted and queues newly tainted registers.
    pub(super) fn mark_tainted_writes(
        &self,
        tainted: &mut [bool],
        queue: &mut Vec<u16>,
        count: &mut usize,
    ) {
        for span in self.operands().writes() {
            span.each_lane(|r| taint_reg(tainted, queue, count, r));
        }
    }

    /// True when every register this op reads is set in `flags`.
    pub(super) fn all_reads_in(&self, flags: &[bool]) -> bool {
        let mut all = true;
        for span in self.operands().reads() {
            span.each_lane(|r| all &= flags.get(r as usize).copied().unwrap_or(false));
        }
        all
    }

    /// True when this op writes at least one register.
    pub(super) fn writes_any(&self) -> bool {
        !matches!(
            *self,
            Op::StoreOutput { .. }
                | Op::VecStoreOutput { .. }
                | Op::Jump { .. }
                | Op::LoopPush { .. }
                | Op::LoopLt { .. }
                | Op::LoopLtAnd { .. }
                | Op::LoopEnd { .. }
                | Op::MaskPush { .. }
                | Op::IfCmp { .. }
                | Op::MaskElse { .. }
                | Op::MaskPop
                | Op::Discard
                | Op::UniformSpan { .. }
                | Op::ReturnVec4 { .. }
        )
    }

    pub(super) fn for_each_read(&self, mut f: impl FnMut(u16)) {
        self.visit_reads(&mut f);
    }

    pub(super) fn visit_reads(&self, f: &mut impl FnMut(u16)) {
        for span in self.operands().reads() {
            span.each_lane(&mut *f);
        }
    }

    /// Visits every register this op writes (masked writes included).
    pub(crate) fn for_each_write(&self, mut f: impl FnMut(u16)) {
        self.visit_writes(&mut f);
    }

    pub(super) fn visit_writes(&self, f: &mut impl FnMut(u16)) {
        for span in self.operands().writes() {
            span.each_lane(&mut *f);
        }
    }

    /// Visits operands that name one register (never the base of a contiguous range), returning
    /// whether a map rewrote one.
    pub(super) fn for_each_scalar_read_mut(&mut self, f: &mut ScalarReadState<'_>) -> bool {
        f.changed = false;
        self.visit_scalar_reads_mut(f);
        f.changed
    }

    #[inline(never)]
    pub(super) fn visit_scalar_reads_mut(&mut self, f: &mut ScalarReadState<'_>) {
        let mut visit = |role: RegRole, reg: &mut u16, _len: u32| {
            if matches!(role, RegRole::ReadScalar | RegRole::ReadBroadcast) {
                f.map(reg);
            }
        };
        self.visit_regs_mut(&mut visit);
    }

    /// Visits each multi-register operand as `(base, len)`.
    pub(super) fn for_each_range(&self, mut f: impl FnMut(u16, usize)) {
        self.visit_ranges(&mut f);
    }

    #[inline(never)]
    pub(super) fn visit_ranges(&self, f: &mut dyn FnMut(u16, usize)) {
        let ops = self.operands();
        for span in ops.writes() {
            if !span.hidden {
                span.visit_range(&mut *f);
            }
        }
        for span in ops.reads() {
            span.visit_range(&mut *f);
        }
    }

    /// Visits each multi-register operand that is only read, as `(&mut base, len)`.
    pub(super) fn for_each_read_range_mut(&mut self, mut f: impl FnMut(&mut u16, usize)) {
        self.visit_read_ranges_mut(&mut f);
    }

    #[inline(never)]
    pub(super) fn visit_read_ranges_mut(&mut self, f: &mut dyn FnMut(&mut u16, usize)) {
        let mut visit = |role: RegRole, base: &mut u16, len: u32| match role {
            RegRole::ReadRange => f(base, len as usize),
            // A broadcast edge names one register, whatever its lane count.
            RegRole::ReadBroadcast => f(base, 1),
            _ => {}
        };
        self.visit_regs_mut(&mut visit);
    }

    /// Replaces every register operand, including the base of a range, with `f(r)`.
    pub(super) fn map_regs(&mut self, f: impl Fn(u16) -> u16) {
        let mut visit = |_role: RegRole, reg: &mut u16, _len: u32| *reg = f(*reg);
        self.visit_regs_mut(&mut visit);
    }

    /// Visits every register field of this op once, with its role and lane count: the single
    /// outlined table behind `operands` and the mutable operand walkers.
    #[inline(never)]
    pub(super) fn visit_regs_mut(&mut self, f: &mut dyn FnMut(RegRole, &mut u16, u32)) {
        macro_rules! rd {
            ($e:expr) => {
                f(RegRole::ReadScalar, $e, 1)
            };
        }
        macro_rules! rds {
            ($($e:expr),+) => {
                $(rd!($e);)+
            };
        }
        macro_rules! rr {
            ($e:expr, $n:expr) => {
                f(RegRole::ReadRange, $e, $n)
            };
        }
        macro_rules! wr {
            ($e:expr) => {
                f(RegRole::WriteScalar, $e, 1)
            };
        }
        macro_rules! wrr {
            ($e:expr, $n:expr) => {
                f(RegRole::WriteRange, $e, $n)
            };
        }
        match self {
            Op::LoadBuiltin { dst, .. } | Op::LoadInput { dst, .. } | Op::LoadConst { dst, .. } => {
                wr!(dst)
            }
            Op::StoreOutput { src, .. } => rd!(src),
            Op::VecLoadInput { dst, count, .. } => wrr!(dst, u32::from(*count)),
            Op::VecStoreOutput { src, count, .. } => rr!(src, u32::from(*count)),
            Op::LoadUniformIndexed { dst, idx, .. } => {
                wr!(dst);
                rd!(idx);
            }
            Op::LoadRegIndexed {
                dst,
                idx,
                base,
                stride,
                len,
                ..
            } => {
                wr!(dst);
                rd!(idx);
                f(RegRole::ReadIndexed, base, span_len(*len, *stride));
            }
            Op::StoreRegIndexed {
                base,
                idx,
                src,
                stride,
                len,
            } => {
                f(RegRole::ReadWriteRange, base, span_len(*len, *stride));
                rds!(idx, src);
            }
            Op::Mov { dst, src }
            | Op::Neg { dst, src }
            | Op::Not { dst, src }
            | Op::Sin { dst, src }
            | Op::Cos { dst, src }
            | Op::Tan { dst, src }
            | Op::Asin { dst, src }
            | Op::Acos { dst, src }
            | Op::Atan { dst, src }
            | Op::Sinh { dst, src }
            | Op::Cosh { dst, src }
            | Op::Tanh { dst, src }
            | Op::Sqrt { dst, src }
            | Op::Rsqrt { dst, src }
            | Op::Abs { dst, src }
            | Op::Floor { dst, src }
            | Op::Fract { dst, src }
            | Op::Exp { dst, src }
            | Op::Exp2 { dst, src }
            | Op::Log { dst, src }
            | Op::Log2 { dst, src }
            | Op::Sign { dst, src }
            | Op::Trunc { dst, src }
            | Op::Ceil { dst, src }
            | Op::Round { dst, src }
            | Op::DfDx { dst, src }
            | Op::DfDy { dst, src }
            | Op::Fwidth { dst, src }
            | Op::MaskedMov { dst, src }
            | Op::BitCast { dst, src, .. }
            | Op::IntUn { dst, src, .. }
            | Op::BitUn { dst, src, .. } => {
                wr!(dst);
                rd!(src);
            }
            Op::Add { dst, a, b }
            | Op::Sub { dst, a, b }
            | Op::Mul { dst, a, b }
            | Op::Div { dst, a, b }
            | Op::Mod { dst, a, b }
            | Op::FloorMod { dst, a, b }
            | Op::BitBin { dst, a, b, .. }
            | Op::IntBin { dst, a, b, .. }
            | Op::Lt { dst, a, b }
            | Op::Le { dst, a, b }
            | Op::Gt { dst, a, b }
            | Op::Ge { dst, a, b }
            | Op::Eq { dst, a, b }
            | Op::Ne { dst, a, b }
            | Op::And { dst, a, b }
            | Op::Or { dst, a, b }
            | Op::Min { dst, a, b }
            | Op::Max { dst, a, b }
            | Op::Pow { dst, a, b }
            | Op::Atan2 { dst, y: a, x: b }
            | Op::Step { dst, edge: a, x: b }
            | Op::MaskedAdd { dst, a, b }
            | Op::MaskedSub { dst, a, b }
            | Op::MaskedMul { dst, a, b } => {
                wr!(dst);
                rds!(a, b);
            }
            Op::MulAdd { dst, a, b, c }
            | Op::MaskedMulAdd { dst, a, b, c }
            | Op::Clamp {
                dst,
                x: a,
                lo: b,
                hi: c,
            } => {
                wr!(dst);
                rds!(a, b, c);
            }
            Op::SinCos {
                dst_sin,
                dst_cos,
                src,
            } => {
                wr!(dst_sin);
                wr!(dst_cos);
                rd!(src);
            }
            Op::Select {
                dst,
                cond,
                t,
                f: fv,
            } => {
                wr!(dst);
                rds!(cond, t, fv);
            }
            Op::MaskedClearIf { dst, cond } => {
                wr!(dst);
                rd!(cond);
            }
            Op::Dot3 { dst, a, b } => {
                wr!(dst);
                rr!(a, 3);
                rr!(b, 3);
            }
            Op::Cross3 { dst, a, b } => {
                wrr!(dst, 3);
                rr!(a, 3);
                rr!(b, 3);
            }
            Op::Norm3 { dst, src } => {
                wrr!(dst, 3);
                rr!(src, 3);
            }
            Op::Reflect3 { dst, i, n } => {
                wrr!(dst, 3);
                rr!(i, 3);
                rr!(n, 3);
            }
            Op::ArgDot3 {
                dst,
                dir,
                base,
                score,
                count,
                ..
            } => {
                if *score == u16::MAX {
                    f(RegRole::WriteRangeHidden, dst, 3);
                } else {
                    f(RegRole::ReadWriteRange, dst, 3);
                    rd!(score);
                }
                rr!(dir, 3);
                rr!(base, 3 * u32::from(*count));
            }
            Op::ReduceDot3 {
                dst,
                dir,
                base,
                count,
                ..
            } => {
                wr!(dst);
                rr!(dir, 3);
                rr!(base, 3 * u32::from(*count));
            }
            Op::Smoothstep {
                dst,
                x,
                e0,
                e1,
                count,
                flags,
                ..
            } => {
                let n = u32::from(*count);
                wrr!(dst, n);
                for (r, bit) in [(x, 0b100u8), (e0, 0b1), (e1, 0b10)] {
                    if *flags & bit != 0 {
                        f(RegRole::ReadBroadcast, r, n);
                    } else {
                        f(RegRole::ReadRange, r, n);
                    }
                }
            }
            Op::VecMov {
                count, dst, src, ..
            }
            | Op::VecMaskedMov {
                count, dst, src, ..
            }
            | Op::VecUn {
                count, dst, src, ..
            } => {
                let n = u32::from(*count);
                wrr!(dst, n);
                rr!(src, n);
            }
            Op::VecBin {
                count, dst, a, b, ..
            } => {
                let n = u32::from(*count);
                wrr!(dst, n);
                rr!(a, n);
                rr!(b, n);
            }
            Op::VecBinS {
                count, dst, a, s, ..
            } => {
                let n = u32::from(*count);
                wrr!(dst, n);
                rr!(a, n);
                rd!(s);
            }
            Op::VecFmaddS {
                count,
                dst,
                a,
                s,
                c,
                ..
            }
            | Op::VecMaskedFmaddS {
                count,
                dst,
                a,
                s,
                c,
                ..
            }
            | Op::VecFmsubS {
                count,
                dst,
                a,
                s,
                c,
                ..
            } => {
                let n = u32::from(*count);
                wrr!(dst, n);
                rr!(a, n);
                rd!(s);
                rr!(c, n);
            }
            Op::VecFmadd {
                count,
                dst,
                a,
                b,
                c,
                ..
            } => {
                let n = u32::from(*count);
                wrr!(dst, n);
                rr!(a, n);
                rr!(b, n);
                rr!(c, n);
            }
            Op::VecSelect {
                count,
                dst,
                cond,
                t,
                f: fv,
                ..
            } => {
                let n = u32::from(*count);
                wrr!(dst, n);
                rd!(cond);
                rr!(t, n);
                rr!(fv, n);
            }
            Op::VecMixS {
                count,
                dst,
                a,
                b,
                t,
                ..
            } => {
                let n = u32::from(*count);
                wrr!(dst, n);
                rr!(a, n);
                rr!(b, n);
                rd!(t);
            }
            Op::VecClampS {
                count,
                dst,
                src,
                lo,
                hi,
                ..
            } => {
                let n = u32::from(*count);
                wrr!(dst, n);
                rr!(src, n);
                rds!(lo, hi);
            }
            Op::Sample2D { dst, u, v, .. } => {
                wrr!(dst, 4);
                rds!(u, v);
            }
            Op::Sample2DLod { dst, u, v, lod, .. } => {
                wrr!(dst, 4);
                rds!(u, v, lod);
            }
            Op::SampleCube { dst, x, y, z, .. } => {
                wrr!(dst, 4);
                rds!(x, y, z);
            }
            Op::TexelFetch2D { dst, x, y, lod, .. } => {
                wrr!(dst, 4);
                rds!(x, y, lod);
            }
            Op::TextureSize2D { dst, lod, .. } => {
                wrr!(dst, 2);
                rd!(lod);
            }
            Op::TextureSize3D { dst, lod, .. } => {
                wrr!(dst, 3);
                rd!(lod);
            }
            Op::SampleCubeLod { dst, dir, lod, .. } => {
                wrr!(dst, 4);
                rr!(dir, 3);
                rd!(lod);
            }
            Op::Sample2DShadow {
                dst, u, v, ref_z, ..
            } => {
                wrr!(dst, 1);
                rds!(u, v, ref_z);
            }
            Op::SampleCubeShadow {
                dst, dir, ref_z, ..
            } => {
                wrr!(dst, 1);
                rr!(dir, 3);
                rd!(ref_z);
            }
            Op::Sample2DArrayShadow {
                dst, uvl, ref_z, ..
            } => {
                wrr!(dst, 1);
                rr!(uvl, 3);
                rd!(ref_z);
            }
            Op::Sample2DArray {
                dst, u, v, layer, ..
            } => {
                wrr!(dst, 4);
                rds!(u, v, layer);
            }
            Op::Sample2DArrayLod { dst, uvl, lod, .. } => {
                wrr!(dst, 4);
                rr!(uvl, 3);
                rd!(lod);
            }
            Op::Sample3D { dst, u, v, w, .. } => {
                wrr!(dst, 4);
                rds!(u, v, w);
            }
            Op::Sample3DLod { dst, uvw, lod, .. } => {
                wrr!(dst, 4);
                rr!(uvw, 3);
                rd!(lod);
            }
            Op::TexelFetch2DArray { dst, xyl, lod, .. } => {
                wrr!(dst, 4);
                rr!(xyl, 3);
                rd!(lod);
            }
            Op::TexelFetch3D { dst, xyz, lod, .. } => {
                wrr!(dst, 4);
                rr!(xyz, 3);
                rd!(lod);
            }
            Op::BitfieldExtract {
                dst,
                val,
                offset,
                bits,
                ..
            } => {
                wr!(dst);
                rds!(val, offset, bits);
            }
            Op::BitfieldInsert {
                dst,
                base,
                insert,
                offset,
                bits,
                ..
            } => {
                wr!(dst);
                rds!(base, insert, offset, bits);
            }
            Op::LoopLtAnd { a, b, flag, .. } => {
                rds!(a, b, flag);
            }
            Op::ExitIfCmp { a, b, flag, .. } => {
                rds!(a, b);
                f(RegRole::ReadGate, flag, 1);
            }
            Op::ExitIf { cond, flag, .. } => {
                rd!(cond);
                f(RegRole::ReadGate, flag, 1);
            }
            Op::EndIfExit { flag, .. } => f(RegRole::ReadGate, flag, 1),
            Op::LoopLt { a, b, .. } | Op::IfCmp { a, b, .. } => {
                rds!(a, b);
            }
            Op::LoopPush { cond, .. } | Op::MaskPush { cond, .. } => rd!(cond),
            Op::ReturnVec4 { src } => rr!(src, 4),
            Op::UniformSpan { .. }
            | Op::Jump { .. }
            | Op::LoopEnd { .. }
            | Op::MaskElse { .. }
            | Op::MaskPop
            | Op::Discard => {}
        }
    }

    /// False for masked writes and dynamic stores, which keep the inactive lanes' old values.
    pub(super) fn writes_all_lanes(&self) -> bool {
        !matches!(
            self,
            Op::MaskedMov { .. }
                | Op::MaskedAdd { .. }
                | Op::MaskedSub { .. }
                | Op::MaskedMul { .. }
                | Op::MaskedMulAdd { .. }
                | Op::MaskedClearIf { .. }
                | Op::VecMaskedMov { .. }
                | Op::VecMaskedFmaddS { .. }
                | Op::StoreRegIndexed { .. }
                | Op::ExitIf { .. }
                | Op::ExitIfCmp { .. }
                | Op::EndIfExit { .. }
        )
    }

    /// The op writing its result to `to` instead, if it is pure with a single destination.
    pub(super) fn retargeted(mut self, to: u16) -> Option<Op> {
        match &mut self {
            Op::Mov { dst, .. }
            | Op::Neg { dst, .. }
            | Op::Sin { dst, .. }
            | Op::Cos { dst, .. }
            | Op::Tan { dst, .. }
            | Op::Asin { dst, .. }
            | Op::Acos { dst, .. }
            | Op::Atan { dst, .. }
            | Op::Sinh { dst, .. }
            | Op::Cosh { dst, .. }
            | Op::Tanh { dst, .. }
            | Op::Sqrt { dst, .. }
            | Op::Rsqrt { dst, .. }
            | Op::Abs { dst, .. }
            | Op::Floor { dst, .. }
            | Op::Fract { dst, .. }
            | Op::Exp { dst, .. }
            | Op::Exp2 { dst, .. }
            | Op::Log { dst, .. }
            | Op::Log2 { dst, .. }
            | Op::Sign { dst, .. }
            | Op::Trunc { dst, .. }
            | Op::Ceil { dst, .. }
            | Op::Round { dst, .. }
            | Op::FloorMod { dst, .. }
            | Op::Mod { dst, .. }
            | Op::Add { dst, .. }
            | Op::Sub { dst, .. }
            | Op::Mul { dst, .. }
            | Op::MulAdd { dst, .. }
            | Op::Div { dst, .. }
            | Op::Min { dst, .. }
            | Op::Max { dst, .. }
            | Op::Clamp { dst, .. }
            | Op::Pow { dst, .. }
            | Op::Atan2 { dst, .. }
            | Op::BitBin { dst, .. }
            | Op::IntBin { dst, .. }
            | Op::IntUn { dst, .. }
            | Op::Dot3 { dst, .. } => *dst = to,
            _ => return None,
        }
        Some(self)
    }

    /// The masked form of this op writing to `to`, if the VM has one.
    pub(super) fn masked_into(self, to: u16) -> Option<Op> {
        match self {
            Op::Add { a, b, .. } => Some(Op::MaskedAdd { dst: to, a, b }),
            Op::Sub { a, b, .. } => Some(Op::MaskedSub { dst: to, a, b }),
            Op::Mul { a, b, .. } => Some(Op::MaskedMul { dst: to, a, b }),
            Op::MulAdd { a, b, c, .. } => Some(Op::MaskedMulAdd { dst: to, a, b, c }),
            _ => None,
        }
    }

    /// Pure ALU with no loads, memory access, sampling, or derivatives.
    pub(super) fn is_pure_hoistable(&self) -> bool {
        matches!(
            self,
            Op::Mov { .. }
                | Op::Neg { .. }
                | Op::Not { .. }
                | Op::Sin { .. }
                | Op::Cos { .. }
                | Op::SinCos { .. }
                | Op::Tan { .. }
                | Op::Asin { .. }
                | Op::Acos { .. }
                | Op::Atan { .. }
                | Op::Sinh { .. }
                | Op::Cosh { .. }
                | Op::Tanh { .. }
                | Op::Sqrt { .. }
                | Op::Rsqrt { .. }
                | Op::Abs { .. }
                | Op::Floor { .. }
                | Op::Fract { .. }
                | Op::Exp { .. }
                | Op::Exp2 { .. }
                | Op::Log { .. }
                | Op::Log2 { .. }
                | Op::Sign { .. }
                | Op::Trunc { .. }
                | Op::Ceil { .. }
                | Op::Round { .. }
                | Op::FloorMod { .. }
                | Op::Mod { .. }
                | Op::BitBin { .. }
                | Op::IntBin { .. }
                | Op::IntUn { .. }
                | Op::Add { .. }
                | Op::Sub { .. }
                | Op::Mul { .. }
                | Op::MulAdd { .. }
                | Op::Div { .. }
                | Op::Min { .. }
                | Op::Max { .. }
                | Op::Clamp { .. }
                | Op::Pow { .. }
                | Op::Atan2 { .. }
                | Op::Dot3 { .. }
                | Op::Cross3 { .. }
                | Op::Norm3 { .. }
                | Op::Smoothstep { .. }
                | Op::Reflect3 { .. }
                | Op::Lt { .. }
                | Op::Le { .. }
                | Op::Gt { .. }
                | Op::Ge { .. }
                | Op::Eq { .. }
                | Op::Ne { .. }
                | Op::Step { .. }
                | Op::And { .. }
                | Op::Or { .. }
                | Op::Select { .. }
                | Op::BitUn { .. }
                | Op::BitfieldExtract { .. }
                | Op::BitfieldInsert { .. }
                | Op::VecMixS { .. }
                | Op::VecClampS { .. }
        )
    }
}

#[inline(never)]
pub(super) fn collect_jump_targets(ops: &[Op]) -> Vec<bool> {
    let mut targets = Vec::new();
    fill_jump_targets(ops, &mut targets);
    targets
}

/// Fills `targets` with one flag per op plus a trailing slot, for the ops a jump can enter.
#[inline(never)]
pub(super) fn fill_jump_targets(ops: &[Op], targets: &mut Vec<bool>) {
    targets.clear();
    targets.resize(ops.len() + 1, false);
    for op in ops {
        if let Some(t) = op.jump_target() {
            if let Some(slot) = targets.get_mut(t as usize) {
                *slot = true;
            }
        }
    }
}

/// Marks jump targets in `targets`, control ops in `control` and whether a copy op exists,
/// sizing each table lazily so a branch-free stream fills neither.
pub(super) fn scan_targets_and_control(
    ops: &[Op],
    targets: &mut Vec<bool>,
    control: &mut Vec<bool>,
) -> (bool, bool, bool) {
    targets.clear();
    control.clear();
    let mut has_targets = false;
    let mut has_control = false;
    let mut has_copy = false;
    for (i, op) in ops.iter().enumerate() {
        if !has_copy && matches!(op, Op::Mov { .. } | Op::VecMov { .. }) {
            has_copy = true;
        }
        if let Some(t) = op.jump_target() {
            if !has_targets {
                targets.resize(ops.len() + 1, false);
                has_targets = true;
            }
            if let Some(slot) = targets.get_mut(t as usize) {
                *slot = true;
            }
            if !has_control {
                control.resize(ops.len(), false);
                has_control = true;
            }
            control[i] = true;
        } else if matches!(op, Op::MaskPop | Op::ReturnVec4 { .. }) {
            if !has_control {
                control.resize(ops.len(), false);
                has_control = true;
            }
            control[i] = true;
        }
    }
    (has_targets, has_control, has_copy)
}

pub(super) fn remap_targets(ops: &mut [Op], remap: &[u32]) {
    for op in ops {
        op.remap_target(remap);
    }
}

/// Flags every register `ops` write, for constant tracking and stability checks.
pub(super) fn written_reg_flags(ops: &[Op], num_regs: usize) -> Vec<bool> {
    let mut flags = vec![false; num_regs];
    for op in ops {
        op.mark_writes_into(&mut flags, true);
    }
    flags
}

/// A run replacement for `rewrite_ops`: `consumed` ops starting at the cursor become `first`
/// and optional `second`, and any jump target inside the run lands on `first`.
pub(super) struct RunRewrite {
    pub(super) consumed: usize,
    pub(super) first: Op,
    pub(super) second: Option<Op>,
}

/// Rewrites `ops` into a new stream, letting `plan(i)` replace the run starting at `i` with one
/// or two ops. The caller must keep jump targets out of the run's interior; every target is
/// remapped onto the replacement stream.
pub(super) fn rewrite_ops(
    ops: &[Op],
    mut plan: impl FnMut(usize) -> Option<RunRewrite>,
) -> Vec<Op> {
    let mut out = Vec::with_capacity(ops.len());
    let mut remap = vec![0u32; ops.len() + 1];
    let mut i = 0;
    while i < ops.len() {
        remap[i] = out.len() as u32;
        if let Some(rw) = plan(i) {
            let start = out.len() as u32;
            for slot in &mut remap[i + 1..i + rw.consumed] {
                *slot = start;
            }
            out.push(rw.first);
            if let Some(second) = rw.second {
                out.push(second);
            }
            i += rw.consumed;
            continue;
        }
        out.push(ops[i]);
        i += 1;
    }
    remap[ops.len()] = out.len() as u32;
    remap_targets(&mut out, &remap);
    out
}

/// Compressed per-register adjacency: `range(r)` is the op indices touching register `r`. One
/// instance is reused by every pass that needs it, so a compile does not allocate a fresh index
/// per `RegRefs` build (`dlmalloc` keeps freed wasm heap chunks live).
#[derive(Default)]
pub(super) struct Adjacency {
    pub(super) off: Vec<u32>,
    pub(super) idx: Vec<u32>,
    /// Fill cursor, the running copy of `off` the second pass writes through.
    pub(super) cursor: Vec<u32>,
}

impl Adjacency {
    /// One counting pass and one fill pass, specialized on direction so the per-op branch and
    /// unused operand table fold out of each build.
    #[inline(never)]
    pub(super) fn build<const WRITES: bool>(&mut self, ops: &[Op], num_regs: usize) {
        self.off.clear();
        self.off.resize(num_regs + 1, 0);
        {
            let off = &mut self.off[1..];
            for op in ops {
                if WRITES {
                    op.bump_writes_into(off);
                } else {
                    op.bump_reads_into(off);
                }
            }
        }
        for i in 0..num_regs {
            self.off[i + 1] += self.off[i];
        }
        let total = self.off.get(num_regs).copied().unwrap_or(0) as usize;
        self.idx.clear();
        self.idx.resize(total, 0);
        self.cursor.clear();
        self.cursor.extend_from_slice(&self.off);
        let cursor = &mut self.cursor;
        let idx = &mut self.idx;
        for (i, op) in ops.iter().enumerate() {
            op.fill_sites::<WRITES>(cursor, idx, i as u32);
        }
    }

    /// Op indices touching `r`, in program order.
    pub(super) fn range(&self, r: u16) -> &[u32] {
        let r = r as usize;
        match (self.off.get(r), self.off.get(r + 1)) {
            (Some(&lo), Some(&hi)) => self.idx.get(lo as usize..hi as usize).unwrap_or(&[]),
            _ => &[],
        }
    }
}

/// Per-register read and write sites, built in one linear pass so a pass can ask "who touches
/// this register" without rescanning the whole stream. Reused across passes.
#[derive(Default)]
pub(super) struct RegRefs {
    pub(super) reads: Adjacency,
    pub(super) writes: Adjacency,
    /// Whether each op writes any register, in range or not.
    pub(super) writes_any: Vec<bool>,
    /// Per-register writer chains `liveness` builds in one pass over the stream.
    pub(super) write_ops: Vec<u32>,
    pub(super) write_next: Vec<u32>,
    pub(super) write_head: Vec<u32>,
    /// Reused liveness scratch: live registers, kept ops, and the work queue.
    pub(super) live: Vec<bool>,
    pub(super) keep: Vec<bool>,
    pub(super) queue: Vec<u16>,
}

impl RegRefs {
    /// Writes-only index for the dead-op sweep, which asks only "who writes this register" and
    /// never consults the read side, so it skips both read passes.
    pub(super) fn rebuild_writes(&mut self, ops: &[Op], num_regs: usize) {
        self.writes.build::<true>(ops, num_regs);
    }

    pub(super) fn rebuild(&mut self, ops: &[Op], num_regs: usize) {
        self.rebuild_writes(ops, num_regs);
        self.reads.build::<false>(ops, num_regs);
    }

    /// Op indices reading `r`, in program order.
    pub(super) fn reads_of(&self, r: u16) -> &[u32] {
        self.reads.range(r)
    }

    /// Number of registers the index covers.
    pub(super) fn len(&self) -> usize {
        self.reads.off.len() - 1
    }

    /// Op indices writing `r`, in program order.
    pub(super) fn writes_of(&self, r: u16) -> &[u32] {
        self.writes.range(r)
    }

    /// True if any op outside `[lo, hi)` reads `r`.
    pub(super) fn read_outside(&self, r: u16, lo: usize, hi: usize) -> bool {
        let list = self.reads_of(r);
        let first = list.partition_point(|&j| (j as usize) < lo);
        first > 0 || list.last().is_some_and(|&j| (j as usize) >= hi)
    }

    /// True if any op in `[lo, hi)` reads `r`.
    pub(super) fn read_within(&self, r: u16, lo: usize, hi: usize) -> bool {
        let list = self.reads_of(r);
        let first = list.partition_point(|&j| (j as usize) < lo);
        list.get(first).is_some_and(|&j| (j as usize) < hi)
    }
}

#[inline(never)]
pub(super) fn count_reads(ops: &[Op], num_regs: usize) -> Vec<u32> {
    let mut counts = Vec::new();
    fill_read_counts(ops, num_regs, &mut counts);
    counts
}

/// Fills `counts` with one read count per register.
#[inline(never)]
pub(super) fn fill_read_counts(ops: &[Op], num_regs: usize, counts: &mut Vec<u32>) {
    counts.clear();
    counts.resize(num_regs, 0);
    for op in ops {
        op.bump_reads_into(counts);
    }
}

#[inline(never)]
pub(super) fn count_writes(ops: &[Op], num_regs: usize) -> Vec<u32> {
    let mut counts = vec![0u32; num_regs];
    for op in ops {
        op.bump_writes_into(&mut counts);
    }
    counts
}

/// Fills `counts` with one write count per register.
#[inline(never)]
pub(super) fn fill_write_counts(ops: &[Op], num_regs: usize, counts: &mut Vec<u32>) {
    counts.clear();
    counts.resize(num_regs, 0);
    for op in ops {
        op.bump_writes_into(counts);
    }
}

/// Straight-line block id per op: a new block starts at every jump target and after every
/// control op, so ops sharing an id always execute together.
pub(super) fn block_ids(ops: &[Op]) -> Vec<u32> {
    let targets = collect_jump_targets(ops);
    let mut ids = Vec::with_capacity(ops.len());
    let mut id = 0u32;
    for (i, op) in ops.iter().enumerate() {
        if targets[i] {
            id += 1;
        }
        ids.push(id);
        if op.is_control() {
            id += 1;
        }
    }
    ids
}

/// Drops ops where `keep` is false and retargets jumps to the next kept op.
pub(super) fn retain_ops(mut ops: Vec<Op>, keep: &[bool]) -> Vec<Op> {
    let len = ops.len();
    let mut out = 0usize;
    if ops.iter().any(|op| op.jump_target().is_some()) {
        let mut remap = vec![0u32; len + 1];
        for i in 0..len {
            remap[i] = out as u32;
            if keep[i] {
                let op = ops[i];
                ops[out] = op;
                out += 1;
            }
        }
        remap[len] = out as u32;
        ops.truncate(out);
        remap_targets(&mut ops, &remap);
        return ops;
    }
    for i in 0..len {
        if keep[i] {
            let op = ops[i];
            ops[out] = op;
            out += 1;
        }
    }
    ops.truncate(out);
    ops
}

/// Verifies every register index, jump target, and mask-stack depth in one pass.
#[inline(never)]
pub fn verify(shader: &CompiledShader) -> Result<(), String> {
    for (pc, op) in shader.setup_ops.iter().chain(&shader.ops).enumerate() {
        if let Op::LoadConst { idx, .. } = *op {
            if idx as usize >= shader.const_pool.len() {
                let len = shader.const_pool.len();
                return Err(format!("op {pc}: const_pool index {idx} >= {len}"));
            }
        }
    }
    verify_ops(&shader.setup_ops, shader.num_regs)?;
    verify_ops(&shader.ops, shader.num_regs)
}

pub(super) fn verify_ops(ops: &[Op], num_regs: usize) -> Result<(), String> {
    let limit = ops.len() as u32;
    let mut depth = 0usize;
    for (pc, op) in ops.iter().enumerate() {
        if let Op::UniformSpan { len } = *op {
            let end = pc + 1 + usize::from(len);
            if end > ops.len() {
                return Err(format!("op {pc}: uniform span past end {}", ops.len()));
            }
            if ops[pc + 1..end].iter().any(|inner| {
                inner.jump_target().is_some()
                    || matches!(
                        inner,
                        Op::MaskPop | Op::ReturnVec4 { .. } | Op::Discard | Op::UniformSpan { .. }
                    )
                    || !span_op_eligible(inner)
            }) {
                return Err(format!("op {pc}: uniform span holds a non-uniform op"));
            }
        }
        if let Some(t) = op.jump_target() {
            if t > limit {
                return Err(format!("op {pc}: jump target {t} past end {limit}"));
            }
            // Only `Jump` and `LoopEnd` carry a backward back edge; every other target is a
            // forward skip, so an optimizer bug cannot emit an uncounted backward branch.
            if t <= pc as u32 && !matches!(op, Op::Jump { .. } | Op::LoopEnd { .. }) {
                return Err(format!("op {pc}: backward jump target {t}"));
            }
        }
        let read_end = op.max_read_end();
        if read_end > num_regs {
            return Err(format!(
                "op {pc}: read register {} >= {num_regs}",
                read_end - 1
            ));
        }
        let write_end = op.max_write_end();
        if write_end > num_regs {
            return Err(format!(
                "op {pc}: write register {} >= {num_regs}",
                write_end - 1
            ));
        }
        let mut range_bad = None;
        op.for_each_range(|base, len| {
            if base as usize + len > num_regs && range_bad.is_none() {
                range_bad = Some(format!(
                    "op {pc}: range {base}..{} >= {num_regs}",
                    base as usize + len
                ));
            }
        });
        if let Some(e) = range_bad {
            return Err(e);
        }
        match op {
            Op::MaskPush { .. }
            | Op::IfCmp { .. }
            | Op::ExitIf { .. }
            | Op::ExitIfCmp { .. }
            | Op::LoopPush { .. }
            | Op::LoopLt { .. }
            | Op::LoopLtAnd { .. } => {
                depth += 1;
                if depth >= MASK_STACK_DEPTH {
                    return Err(format!(
                        "op {pc}: mask stack deeper than {}",
                        MASK_STACK_DEPTH - 1
                    ));
                }
            }
            Op::MaskPop | Op::LoopEnd { .. } => {
                depth = depth
                    .checked_sub(1)
                    .ok_or_else(|| format!("op {pc}: mask stack underflow"))?;
            }
            _ => {}
        }
    }
    Ok(())
}
