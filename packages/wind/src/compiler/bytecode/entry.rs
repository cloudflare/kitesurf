// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a call has to know about a function. Working it out once per function leaves a single
//! word to read per call, which matters for functions that do little more than return.

use super::{
    Chunk, ChunkBody, ChunkFlags, ExtOp, Opcode, RETURN_UNDEFINED, decode_a, decode_b, decode_bx,
    decode_c, decode_op,
};
use crate::value::Value;

/// The number of registers, the number of parameters and the flags below. Zero stands for a
/// function that has not run since its code was loaded.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) struct Entry(u64);

impl Entry {
    /// Set for every function that can run. The other kinds of call start with it when they
    /// have checked the function in their own way.
    pub(crate) const RUNS: u64 = 1 << 32;
    /// A plain call only needs a frame. It does more for generators, async functions and bound
    /// functions, and it throws for classes, which only their closure tells apart.
    pub(crate) const CALLS: u64 = 1 << 33;
    /// `new` only needs an instance and a frame. For the constructor of a class that is true
    /// once `CreateClass` has marked the closure, hence the second flag.
    pub(crate) const CONSTRUCTS: u64 = 1 << 34;
    pub(crate) const CONSTRUCTS_CLASS: u64 = 1 << 35;
    pub(crate) const STRICT: u64 = 1 << 36;
    /// The function sees the global object or a wrapper when its receiver is not an object.
    /// Strict functions take any receiver as it is, and arrow functions ignore theirs.
    pub(crate) const CONVERTS_THIS: u64 = 1 << 37;
    pub(crate) const CAPTURES: u64 = 1 << 38;
    /// The frame can go on after it was suspended: a generator in the loop that asks for its next
    /// value, an async function in a job. Async generators do more, and go another way.
    pub(crate) const RESUMES: u64 = 1 << 39;
    /// Stands for another function. Its own code only runs for `new`.
    pub(crate) const BINDS: u64 = 1 << 40;
    /// A derived class constructor with code of its own rather than the empty default.
    /// `new` starts it with an empty `this` and leaves allocation to `super()`.
    pub(crate) const CONSTRUCTS_DERIVED: u64 = 1 << 41;
    /// The function reads `new.target`, calls `super()`, or runs direct `eval`.
    /// Callers with a different `new.target` then have to keep it in a cold frame.
    pub(crate) const NEEDS_NEW_TARGET: u64 = 1 << 42;
    pub(crate) const ASYNC_SYNC: u64 = 1 << 43;
    pub(crate) const READS_EXTRA_ARGS: u64 = 1 << 44;

    /// The getter pattern that `of` found for this function's code, or `TrivialTag::None`.
    #[inline(always)]
    pub(crate) const fn trivial_tag(self) -> u8 {
        ((self.0 >> TRIVIAL_TAG_SHIFT) & 0b111) as u8
    }

    /// The literal or index the trivial getter pattern reads.
    #[inline(always)]
    pub(crate) const fn trivial_arg(self) -> u16 {
        (self.0 >> TRIVIAL_ARG_SHIFT) as u16
    }

    /// Returns `Some(descending)` when the function only returns `a - b` (`false`) or `b - a`
    /// (`true`), and `None` for any other function.
    #[inline(always)]
    pub(crate) const fn trivial_sub_descending(self) -> Option<bool> {
        if self.trivial_tag() == TRIVIAL_SUB_ARGS {
            Some(self.trivial_arg() != 0)
        } else {
            None
        }
    }

    /// Returns the packed sync-resolve argument when the function only calls its first parameter.
    /// Returns `None` for any other function so `new Promise` runs the normal executor frame.
    #[inline(always)]
    pub(crate) const fn trivial_promise_resolve(self) -> Option<u16> {
        if self.trivial_tag() == TRIVIAL_PROMISE_RESOLVE {
            Some(self.trivial_arg())
        } else {
            None
        }
    }

    /// Returns `None` for code that could run past its end. The interpreter loop relies on the
    /// last instruction, as comparing the position with the length each time would cost more.
    fn of(body: &ChunkBody) -> Option<Self> {
        let scan = if body.flags.has(ChunkFlags::SCAN_VALID) {
            ((body.flags.0 >> 11) & 0b111) as u8
        } else {
            scan_code(&body.code)?
        };
        const UNUSUAL: u16 = ChunkFlags::GENERATOR | ChunkFlags::ASYNC | ChunkFlags::BOUND;
        const NEVER_NEW: u16 =
            UNUSUAL | ChunkFlags::ARROW | ChunkFlags::METHOD | ChunkFlags::DERIVED_CTOR;
        let flags = body.flags;
        let is_lazy = body.lazy_id().is_some();
        let resumes = flags.has(ChunkFlags::GENERATOR) != flags.has(ChunkFlags::ASYNC);
        let derived = flags.has(ChunkFlags::DERIVED_CTOR)
            && !flags.has(UNUSUAL | ChunkFlags::ARROW | ChunkFlags::METHOD)
            && !is_default_derived_body(body);
        let constructible = !flags.has(UNUSUAL | ChunkFlags::ARROW | ChunkFlags::METHOD);
        // A lazy stub hides the code that reads `new.target` until the first call, so it
        // has to keep the cold frame that a function reading it may need.
        let needs_new_target = flags.has(ChunkFlags::BOUND)
            || (constructible
                && (flags.has(ChunkFlags::DERIVED_CTOR) || is_lazy || scan & SCAN_NEW_TARGET != 0));
        let constructs = if flags.has(ChunkFlags::CONSTRUCTOR) {
            Self::CONSTRUCTS_CLASS
        } else {
            Self::CONSTRUCTS
        };
        let async_sync = flags.has(ChunkFlags::ASYNC)
            && !flags.has(ChunkFlags::GENERATOR | ChunkFlags::BOUND)
            && !is_lazy
            && scan & SCAN_AWAIT == 0;
        let reads_extra_args = flags.has(ChunkFlags::NEEDS_ARGUMENTS | ChunkFlags::HAS_DYNAMIC_ENV)
            || is_lazy
            || scan & SCAN_EXTRA_ARGS != 0;
        let mut word = u64::from(body.max_regs) | (u64::from(body.param_count) << 16) | Self::RUNS;
        for (applies, bit) in [
            (!flags.has(UNUSUAL), Self::CALLS),
            (!flags.has(NEVER_NEW), constructs),
            (flags.has(ChunkFlags::STRICT), Self::STRICT),
            (
                !flags.has(ChunkFlags::STRICT | ChunkFlags::ARROW),
                Self::CONVERTS_THIS,
            ),
            (!body.upvalues.is_empty(), Self::CAPTURES),
            (resumes, Self::RESUMES),
            (flags.has(ChunkFlags::BOUND), Self::BINDS),
            (derived, Self::CONSTRUCTS_DERIVED),
            (needs_new_target, Self::NEEDS_NEW_TARGET),
            (async_sync, Self::ASYNC_SYNC),
            (reads_extra_args, Self::READS_EXTRA_ARGS),
        ] {
            word |= if applies { bit } else { 0 };
        }
        if !is_lazy && !flags.has(UNUSUAL) {
            if body.param_count == 0 {
                word |= trivial_bits_of(body);
            } else if (body.param_count == 1 || body.param_count == 2)
                && !flags.has(
                    ChunkFlags::CONSTRUCTOR
                        | ChunkFlags::DERIVED_CTOR
                        | ChunkFlags::NEEDS_ARGUMENTS
                        | ChunkFlags::HAS_DYNAMIC_ENV,
                )
                && body.handlers().is_empty()
            {
                let sub = if body.param_count == 2 {
                    trivial_sub_bits_of(body)
                } else {
                    0
                };
                if sub != 0 {
                    word |= sub;
                } else if body.child_chunks().is_empty() {
                    word |= trivial_promise_resolve_bits_of(body);
                }
            }
        }
        Some(Self(word))
    }

    /// Whether any flag in `flags` is set.
    #[inline(always)]
    pub(crate) const fn has(self, flags: u64) -> bool {
        self.0 & flags != 0
    }

    #[inline(always)]
    pub(crate) const fn raw(self) -> u64 {
        self.0
    }

    #[inline(always)]
    pub(crate) const fn registers(self) -> usize {
        self.0 as u16 as usize
    }

    #[inline(always)]
    pub(crate) const fn parameters(self) -> usize {
        (self.0 >> 16) as u16 as usize
    }

    #[inline(always)]
    pub(crate) const fn from_raw(bits: u64) -> Self {
        Self(bits)
    }
}

/// The side-effect-free getter pattern a chunk matches, found once when its entry is built
/// and packed into the entry's high bits with a 16-bit argument.
#[repr(u8)]
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum TrivialTag {
    None = 0,
    /// `Prim`: 0 undefined, 1 null, 2 false, 3 true, 4 this.
    Prim = 1,
    /// `Smi`: the argument read as an `i16`.
    Smi = 2,
    /// The primitive constant at the argument's index in the body's constants.
    ConstIdx = 3,
    /// The closure upvalue at the argument's index.
    UpvalIdx = 4,
    /// The own field named by the body IC at the argument's index.
    OwnFieldIc = 5,
}

impl TrivialTag {
    /// Reads a tag back from the entry bits, where an unknown value means `None`.
    #[inline(always)]
    pub(crate) const fn from_raw(raw: u8) -> Self {
        match raw {
            1 => Self::Prim,
            2 => Self::Smi,
            3 => Self::ConstIdx,
            4 => Self::UpvalIdx,
            5 => Self::OwnFieldIc,
            _ => Self::None,
        }
    }
}

const TRIVIAL_TAG_SHIFT: u32 = 45;
const TRIVIAL_ARG_SHIFT: u32 = 48;
// Reserves tag 6 for `(a, b) => a - b` and `b - a` so getter binding still sees `None`.
// Tag 7 holds trivial sync-resolve promise executors within the same 64-bit word.
const TRIVIAL_SUB_ARGS: u8 = 6;
const TRIVIAL_PROMISE_RESOLVE: u8 = 7;
pub(crate) const PROMISE_RESOLVE_KIND_MASK: u16 = 0b11 << 14;
pub(crate) const PROMISE_RESOLVE_ARG_MASK: u16 = (1 << 14) - 1;
pub(crate) const PROMISE_RESOLVE_PRIM: u16 = 0 << 14;
pub(crate) const PROMISE_RESOLVE_SMI: u16 = 1 << 14;
pub(crate) const PROMISE_RESOLVE_CONST: u16 = 2 << 14;
pub(crate) const PROMISE_RESOLVE_UPVAL: u16 = 3 << 14;

/// Whether a constant can stand in for running a getter: no object, and not the empty sentinel.
#[inline(always)]
pub(crate) fn is_trivial_const(value: Value) -> bool {
    !value.is_empty() && (value.is_f64() || value.is_i32() || value.is_bool() || value.is_nullish())
}

#[inline(always)]
const fn pack_trivial(tag: TrivialTag, arg: u16) -> u64 {
    ((tag as u64) << TRIVIAL_TAG_SHIFT) | ((arg as u64) << TRIVIAL_ARG_SHIFT)
}

/// Reads the one-to-four-word getter body `body` has, if it returns a primitive, `this`, an
/// upvalue or its receiver's own field without side effects.
fn trivial_bits_of(body: &ChunkBody) -> u64 {
    let code = &body.code[..];
    let Some(&first) = code.first() else {
        return 0;
    };
    if decode_op(first) == Opcode::Return && decode_a(first) == 0 {
        let bx = decode_bx(first);
        if bx == RETURN_UNDEFINED {
            return pack_trivial(TrivialTag::Prim, 0);
        }
        return if bx == 0 {
            pack_trivial(TrivialTag::Prim, 4)
        } else {
            0
        };
    }
    let returns = |at: usize, reg: u8| {
        code.get(at).is_some_and(|&word| {
            decode_op(word) == Opcode::Return && decode_bx(word) == 0 && decode_a(word) == reg
        })
    };
    if returns(1, decode_a(first))
        && let Some(bits) = trivial_load(body, first)
    {
        return bits;
    }
    if code.len() >= 3
        && decode_op(first) == Opcode::LoadPrim
        && decode_bx(first) == 5
        && decode_op(code[1]) == Opcode::GetPropIc
        && decode_b(code[1]) == decode_a(first)
        && returns(2, decode_a(code[1]))
    {
        return pack_trivial(TrivialTag::OwnFieldIc, u16::from(decode_c(code[1])));
    }
    if code.len() >= 4
        && decode_op(first) == Opcode::GetUpval
        && decode_op(code[1]) == Opcode::Ext
        && decode_a(code[1]) == ExtOp::CheckTdz as u8
        && (decode_bx(code[1]) as u8) == decode_a(first)
        && returns(3, decode_a(first))
    {
        return pack_trivial(TrivialTag::UpvalIdx, decode_bx(first));
    }
    0
}

/// Reads the single instruction in front of a `Return` of its own register.
fn trivial_load(body: &ChunkBody, first: u32) -> Option<u64> {
    match decode_op(first) {
        Opcode::LoadSmi => Some(pack_trivial(TrivialTag::Smi, decode_bx(first))),
        Opcode::LoadPrim => match decode_bx(first) {
            0..=3 => Some(pack_trivial(TrivialTag::Prim, decode_bx(first))),
            5 => Some(pack_trivial(TrivialTag::Prim, 4)),
            _ => None,
        },
        Opcode::LoadConst => {
            let index = decode_bx(first);
            let value = *body.consts.get(usize::from(index))?;
            is_trivial_const(value).then(|| pack_trivial(TrivialTag::ConstIdx, index))
        }
        Opcode::GetUpval => Some(pack_trivial(TrivialTag::UpvalIdx, decode_bx(first))),
        Opcode::GetPropIc if decode_b(first) == 0 => Some(pack_trivial(
            TrivialTag::OwnFieldIc,
            u16::from(decode_c(first)),
        )),
        _ => None,
    }
}

/// Matches a two-parameter comparator whose entry is `Sub dst, 1, 2; Return dst, 0` (or `2, 1`).
/// Default, rest, and destructured parameters emit prologue code before `Sub` and never match.
fn trivial_sub_bits_of(body: &ChunkBody) -> u64 {
    let code = &body.code[..];
    if code.len() < 2 {
        return 0;
    }
    let (first, second) = (code[0], code[1]);
    if decode_op(first) != Opcode::Sub
        || decode_op(second) != Opcode::Return
        || decode_bx(second) != 0
        || decode_a(second) != decode_a(first)
    {
        return 0;
    }
    match (decode_b(first), decode_c(first)) {
        (1, 2) => u64::from(TRIVIAL_SUB_ARGS) << TRIVIAL_TAG_SHIFT,
        (2, 1) => (u64::from(TRIVIAL_SUB_ARGS) << TRIVIAL_TAG_SHIFT) | (1u64 << TRIVIAL_ARG_SHIFT),
        _ => 0,
    }
}

/// Matches `(r[, j]) => r()`, `r(prim|smi|const|upval)`, or block `{ r(...); }` executors.
/// Rejects any prologue, extra instructions, or nested closures so escaping resolves fall back.
fn trivial_promise_resolve_bits_of(body: &ChunkBody) -> u64 {
    let code = &body.code[..];
    let Some(&w0) = code.first() else {
        return 0;
    };
    if decode_op(w0) != Opcode::Mov || decode_bx(w0) != 1 {
        return 0;
    }
    let base = decode_a(w0);
    if base < 2 {
        return 0;
    }
    let mut pc = 1usize;
    if code.get(pc).is_some_and(|&w| {
        decode_op(w) == Opcode::LoadPrim && decode_a(w) == base + 1 && decode_bx(w) == 0
    }) {
        pc += 1;
    }
    let Some(&word) = code.get(pc) else {
        return 0;
    };
    let (encoded, after_call) = if decode_op(word) == Opcode::Call
        && decode_a(word) == base
        && decode_b(word) == 0
        && (decode_c(word) == 0 || decode_c(word) == super::NO_RECEIVER)
    {
        (PROMISE_RESOLVE_PRIM, pc + 1)
    } else {
        let arg_reg = base + 2;
        if decode_a(word) != arg_reg {
            return 0;
        }
        let (encoded, call_pc) = match decode_op(word) {
            Opcode::LoadPrim if decode_bx(word) <= 3 => {
                (PROMISE_RESOLVE_PRIM | decode_bx(word), pc + 1)
            }
            Opcode::LoadSmi => {
                let smi = decode_bx(word) as i16;
                if !(-8192..=8191).contains(&smi) {
                    return 0;
                }
                (
                    PROMISE_RESOLVE_SMI | (decode_bx(word) & PROMISE_RESOLVE_ARG_MASK),
                    pc + 1,
                )
            }
            Opcode::LoadConst => {
                let idx = decode_bx(word);
                let ok = idx <= PROMISE_RESOLVE_ARG_MASK
                    && body
                        .consts
                        .get(usize::from(idx))
                        .is_some_and(|&v| is_trivial_const(v));
                if !ok {
                    return 0;
                }
                (PROMISE_RESOLVE_CONST | idx, pc + 1)
            }
            Opcode::GetUpval => {
                let idx = decode_bx(word);
                if idx > PROMISE_RESOLVE_ARG_MASK {
                    return 0;
                }
                let has_tdz = code.get(pc + 1).is_some_and(|&w| {
                    decode_op(w) == Opcode::Ext
                        && decode_a(w) == ExtOp::CheckTdz as u8
                        && (decode_bx(w) as u8) == arg_reg
                });
                (
                    PROMISE_RESOLVE_UPVAL | idx,
                    if has_tdz { pc + 3 } else { pc + 1 },
                )
            }
            _ => return 0,
        };
        let Some(&call) = code.get(call_pc) else {
            return 0;
        };
        if decode_op(call) != Opcode::Call
            || decode_a(call) != base
            || decode_b(call) != 1
            || (decode_c(call) != 0 && decode_c(call) != super::NO_RECEIVER)
        {
            return 0;
        }
        (encoded, call_pc + 1)
    };
    let mut ret_pc = after_call;
    let mut result_reg = base;
    if let Some(&mov) = code.get(ret_pc)
        && decode_op(mov) == Opcode::Mov
        && decode_bx(mov) == u16::from(base)
    {
        result_reg = decode_a(mov);
        ret_pc += 1;
    }
    let Some(&ret) = code.get(ret_pc) else {
        return 0;
    };
    if ret_pc + 1 != code.len() || decode_op(ret) != Opcode::Return {
        return 0;
    }
    let ret_ok =
        decode_bx(ret) == RETURN_UNDEFINED || (decode_bx(ret) == 0 && decode_a(ret) == result_reg);
    if !ret_ok {
        return 0;
    }
    (u64::from(TRIVIAL_PROMISE_RESOLVE) << TRIVIAL_TAG_SHIFT)
        | (u64::from(encoded) << TRIVIAL_ARG_SHIFT)
}

fn is_default_derived_body(body: &ChunkBody) -> bool {
    body.code.len() == 2
        && decode_op(body.code[0]) == Opcode::LoadPrim
        && decode_op(body.code[1]) == Opcode::Return
        && body.param_count == 0
        && body.consts.is_empty()
        && body.atoms().is_empty()
        && body.ic_count() == 0
        && body.upvalues.is_empty()
        && body.handlers().is_empty()
        && body.child_chunks().is_empty()
}

pub(crate) const SCAN_NEW_TARGET: u8 = 1 << 0;
pub(crate) const SCAN_AWAIT: u8 = 1 << 1;
pub(crate) const SCAN_EXTRA_ARGS: u8 = 1 << 2;

pub(crate) const fn flags_from_scan(bits: u8) -> u16 {
    ChunkFlags::SCAN_VALID | (((bits & 0b111) as u16) << 11)
}

pub(crate) fn scan_code(code: &[u32]) -> Option<u8> {
    let mut pc = 0usize;
    let mut last = None;
    let mut bits = 0u8;
    while pc < code.len() {
        let word = code[pc];
        let width = crate::compiler::bytecode::decode::instruction_words(word);
        if pc + width > code.len() {
            return None;
        }
        match decode_op(word) {
            Opcode::KeepArguments | Opcode::ApplyArguments => bits |= SCAN_EXTRA_ARGS,
            Opcode::Ext => bits |= scan_ext(decode_a(word)),
            _ => {}
        }
        last = Some((pc, word));
        pc += width;
    }
    let (last_pc, word) = last?;
    let safe = match decode_op(word) {
        Opcode::Return => true,
        Opcode::Ext => last_pc + 2 == code.len() && decode_a(word) == ExtOp::Throw as u8,
        _ => false,
    };
    safe.then_some(bits)
}

pub(crate) fn scan_ext(op: u8) -> u8 {
    if op == ExtOp::Await as u8 {
        return SCAN_AWAIT;
    }
    if op == ExtOp::CallDirectEval as u8 {
        return SCAN_NEW_TARGET | SCAN_EXTRA_ARGS;
    }
    if op == ExtOp::GetNewTarget as u8 || op == ExtOp::SuperConstruct as u8 {
        return SCAN_NEW_TARGET;
    }
    if op == ExtOp::CreateArguments as u8
        || op == ExtOp::RestParams as u8
        || op == ExtOp::GetArgumentsLength as u8
        || op == ExtOp::GetArgument as u8
        || op == ExtOp::CallSpread as u8
        || op == ExtOp::ConstructSpread as u8
    {
        return SCAN_EXTRA_ARGS;
    }
    0
}

pub(crate) fn ends_safely_code(code: &[u32]) -> bool {
    scan_code(code).is_some()
}

#[cfg(test)]
fn ends_safely(body: &ChunkBody) -> bool {
    ends_safely_code(&body.code)
}

impl Chunk {
    /// Returns the code when one of `flags` is set for it, together with all that is known
    /// about it. Code that was evicted and loaded again is looked at again.
    #[inline(always)]
    pub(crate) fn enter(&mut self, flags: u64) -> Option<(Entry, &ChunkBody)> {
        if !self.entry.has(flags) {
            self.first_entry(flags)?;
        }
        Some((self.entry, self.as_resident()?))
    }

    #[cold]
    #[inline(never)]
    fn first_entry(&mut self, flags: u64) -> Option<()> {
        if self.entry.has(Entry::RUNS) {
            return None;
        }
        let body = self.as_verified_mut()?;
        let entry = Entry::of(body)?;
        body.warm_ics();
        body.mark_has_run();
        self.entry = entry;
        entry.has(flags).then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;
    use alloc::boxed::Box;
    use alloc::vec::Vec;
    use crate::atom::Atom;
    use crate::compiler::bytecode::{UpvalueDesc, VerifiedChunkBody, encode_abc, encode_abx};

    fn entry(flags: u16) -> Entry {
        let mut chunk = Chunk::resident(VerifiedChunkBody::verified_for_test(ChunkBody {
            flags: ChunkFlags(flags),
            max_regs: 300,
            param_count: 7,
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ..ChunkBody::default()
        }));
        chunk.enter(Entry::RUNS).expect("code that returns").0
    }

    #[test]
    fn each_kind_of_function_can_be_entered_its_own_way() {
        const WAYS: [u64; 3] = [Entry::CALLS, Entry::CONSTRUCTS, Entry::CONSTRUCTS_CLASS];
        for (flags, expected) in [
            (0, [true, true, false]),
            (ChunkFlags::STRICT, [true, true, false]),
            (ChunkFlags::ARROW, [true, false, false]),
            (ChunkFlags::METHOD, [true, false, false]),
            (ChunkFlags::CONSTRUCTOR, [true, false, true]),
            (ChunkFlags::DERIVED_CTOR, [true, false, false]),
            (ChunkFlags::GENERATOR, [false; 3]),
            (ChunkFlags::ASYNC | ChunkFlags::ARROW, [false; 3]),
            (ChunkFlags::ASYNC | ChunkFlags::GENERATOR, [false; 3]),
            (ChunkFlags::BOUND, [false; 3]),
        ] {
            let entry = entry(flags);
            assert_eq!(WAYS.map(|way| entry.has(way)), expected, "{flags:#x}");
            assert_eq!((entry.registers(), entry.parameters()), (300, 7));
            const SUSPENDS: u16 = ChunkFlags::GENERATOR | ChunkFlags::ASYNC;
            let resumes = !matches!(flags & SUSPENDS, 0 | SUSPENDS);
            assert_eq!(entry.has(Entry::RESUMES), resumes, "{flags:#x}");
            assert_eq!(entry.has(Entry::BINDS), flags == ChunkFlags::BOUND);
        }
        assert!(entry(0).has(Entry::CONVERTS_THIS));
        assert!(!entry(ChunkFlags::ARROW).has(Entry::CONVERTS_THIS));
        assert!(!entry(ChunkFlags::STRICT).has(Entry::CONVERTS_THIS));
    }

    #[test]
    fn derived_and_new_target_entry_flags() {
        let ret = encode_abx(Opcode::Return, 0, 0);
        let load = encode_abx(Opcode::LoadPrim, 0, 0);
        let ext = |op: ExtOp| [encode_abx(Opcode::Ext, op as u8, 0), 0];
        let make_with_consts =
            |flags: u16, param_count: u16, code: Vec<u32>, consts: Vec<Value>| {
                let mut chunk = Chunk::resident(VerifiedChunkBody::verified_for_test(ChunkBody {
                    flags: ChunkFlags(flags),
                    max_regs: 300,
                    param_count,
                    code: code.into_boxed_slice(),
                    consts,
                    ..ChunkBody::default()
                }));
                chunk.enter(Entry::RUNS).expect("code that ends").0
            };
        let make = |flags: u16, param_count: u16, code: Vec<u32>| {
            make_with_consts(flags, param_count, code, Vec::new())
        };
        let derived = make(
            ChunkFlags::DERIVED_CTOR,
            7,
            [ext(ExtOp::SuperConstruct), [load, ret]].concat(),
        );
        assert!(derived.has(Entry::CONSTRUCTS_DERIVED));
        assert!(derived.has(Entry::NEEDS_NEW_TARGET));

        let default = make(ChunkFlags::DERIVED_CTOR, 0, vec![load, ret]);
        assert!(!default.has(Entry::CONSTRUCTS_DERIVED));
        assert!(default.has(Entry::NEEDS_NEW_TARGET));

        let base = make(ChunkFlags::CONSTRUCTOR, 7, vec![ret]);
        assert!(!base.has(Entry::CONSTRUCTS_DERIVED));
        assert!(!base.has(Entry::NEEDS_NEW_TARGET));

        let add_wrap = encode_abx(Opcode::AddWrap, 0, 0);
        let payload = encode_abx(Opcode::Ext, ExtOp::GetNewTarget as u8, 0);
        let skipped = make(ChunkFlags::CONSTRUCTOR, 7, vec![add_wrap, payload, ret]);
        assert!(!skipped.has(Entry::NEEDS_NEW_TARGET));
        for op in [ExtOp::GetNewTarget, ExtOp::CallDirectEval] {
            let body = [vec![add_wrap, 0], ext(op).to_vec(), vec![ret]].concat();
            let consts = if op == ExtOp::CallDirectEval {
                vec![Value::UNDEFINED]
            } else {
                Vec::new()
            };
            let entry = make_with_consts(ChunkFlags::CONSTRUCTOR, 7, body, consts);
            assert!(!entry.has(Entry::CONSTRUCTS_DERIVED));
            assert!(entry.has(Entry::NEEDS_NEW_TARGET));
        }

        let bound = make(ChunkFlags::BOUND, 7, vec![ret]);
        assert!(!bound.has(Entry::CONSTRUCTS_DERIVED));
        assert!(bound.has(Entry::NEEDS_NEW_TARGET));
    }

    #[test]
    fn only_code_that_ends_can_run() {
        let raw = ChunkBody::default();
        assert!(Entry::of(&raw).is_none());
        assert!(VerifiedChunkBody::verify(raw).is_err());
        let mut chunk = Chunk::resident(VerifiedChunkBody::verified_for_test(ChunkBody {
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            upvalues: vec![UpvalueDesc {
                is_local: true,
                index: 0,
            }],
            ..ChunkBody::default()
        }));
        assert!(chunk.enter(Entry::CONSTRUCTS_CLASS).is_none());
        let (entry, body) = chunk.enter(Entry::CALLS).expect("code that returns");
        assert!(entry.has(Entry::CAPTURES) && body.flags.has(ChunkFlags::HAS_RUN));
    }

    #[test]
    fn a_two_word_ext_payload_is_not_a_final_instruction() {
        let body = ChunkBody {
            code: Box::from([
                encode_abc(Opcode::Ext, ExtOp::Nop as u8, 0, 0),
                Opcode::Return as u32,
            ]),
            ..ChunkBody::default()
        };
        assert!(!ends_safely(&body));
        let throwing = ChunkBody {
            code: Box::from([encode_abc(Opcode::Ext, ExtOp::Throw as u8, 0, 0), 0]),
            ..ChunkBody::default()
        };
        assert!(ends_safely(&throwing));
    }

    #[test]
    fn extra_args_entry_flag() {
        let ret = encode_abx(Opcode::Return, 0, 0);
        let make = |flags: u16, code: Vec<u32>| {
            let mut chunk = Chunk::resident(VerifiedChunkBody::verified_for_test(ChunkBody {
                flags: ChunkFlags(flags),
                max_regs: 300,
                param_count: 7,
                code: code.into_boxed_slice(),
                consts: vec![Value::UNDEFINED],
                ..ChunkBody::default()
            }));
            chunk.enter(Entry::RUNS).expect("code that ends").0
        };
        let plain = make(0, vec![ret]);
        assert!(!plain.has(Entry::READS_EXTRA_ARGS));
        let add_wrap = encode_abx(Opcode::AddWrap, 0, 0);
        let payload = encode_abx(Opcode::Ext, ExtOp::CreateArguments as u8, 0);
        let skipped = make(0, vec![add_wrap, payload, ret]);
        assert!(!skipped.has(Entry::READS_EXTRA_ARGS));
        for flags in [ChunkFlags::NEEDS_ARGUMENTS, ChunkFlags::HAS_DYNAMIC_ENV] {
            let entry = make(flags, vec![ret]);
            assert!(entry.has(Entry::READS_EXTRA_ARGS), "{flags:#x}");
        }
        let lazy = make(0, vec![encode_abx(Opcode::CompileLazy, 0, 0), 0, ret]);
        assert!(lazy.has(Entry::READS_EXTRA_ARGS));
        for op in [Opcode::KeepArguments, Opcode::ApplyArguments] {
            let entry = make(0, vec![encode_abc(op, 0, 0, 0), ret]);
            assert!(entry.has(Entry::READS_EXTRA_ARGS), "{op:?}");
        }
        for op in [
            ExtOp::CreateArguments,
            ExtOp::RestParams,
            ExtOp::GetArgumentsLength,
            ExtOp::GetArgument,
            ExtOp::CallDirectEval,
            ExtOp::CallSpread,
            ExtOp::ConstructSpread,
        ] {
            let code = vec![encode_abx(Opcode::Ext, op as u8, 0), 0, ret];
            let entry = make(0, code);
            assert!(entry.has(Entry::READS_EXTRA_ARGS), "{op:?}");
        }
    }

    #[test]
    fn verified_scan_bits_match_scan_code_across_all_ext_and_arg_forms() {
        let source = r#"
            function plain(a) { return a + 1; }
            function extra() { return arguments.length; }
            function applied() { return f.apply(this, arguments); }
            async function waits(x) { return await x; }
            function target() { return new.target; }
            function evals() { return eval("1"); }
        "#;
        let mut atoms = crate::atom::AtomTable::new();
        let program = crate::parser::parse_script(source, &mut atoms, false).expect("parse");
        let mut heap = crate::heap::Heap::new();
        let mut chunks = crate::compiler::bytecode::ChunkArena::new();
        crate::compiler::compile_script(&program, &mut heap, &mut atoms, &mut chunks, false)
            .expect("compile");
        let mut found = 0;
        for index in 0..chunks.len() {
            let Some(chunk) = chunks.get(crate::value::ChunkId::from_index(index)) else {
                continue;
            };
            let Some(body) = chunk.as_resident() else {
                continue;
            };
            assert!(body.flags.has(ChunkFlags::SCAN_VALID));
            assert_eq!(
                ((body.flags.0 >> 11) & 0b111) as u8,
                scan_code(&body.code).unwrap()
            );
            found += 1;
        }
        assert!(found >= 6, "found {found}");
    }

    #[test]
    fn trivial_getter_patterns_are_classified_with_the_entry() {
        let make_full = |flags: u16,
                         param_count: u16,
                         code: Vec<u32>,
                         consts: Vec<Value>,
                         ic_atoms: Box<[Atom]>,
                         upvalues: Vec<UpvalueDesc>| {
            let mut chunk = Chunk::resident(VerifiedChunkBody::verified_for_test(ChunkBody {
                flags: ChunkFlags(flags),
                max_regs: 8,
                param_count,
                code: code.into_boxed_slice(),
                consts,
                ic_atoms,
                upvalues,
                ..ChunkBody::default()
            }));
            chunk.enter(Entry::RUNS).expect("code that ends").0
        };
        let make = |flags: u16, param_count: u16, code: Vec<u32>, consts: Vec<Value>| {
            make_full(flags, param_count, code, consts, Box::default(), Vec::new())
        };
        let ret = |a: u8, bx: u16| encode_abx(Opcode::Return, a, bx);
        let one = |code: Vec<u32>| {
            let entry = make(0, 0, code, Vec::new());
            (entry.trivial_tag(), entry.trivial_arg())
        };
        let prim = TrivialTag::Prim as u8;
        assert_eq!(one(vec![ret(0, RETURN_UNDEFINED)]), (prim, 0));
        assert_eq!(one(vec![ret(0, 0)]), (prim, 4));
        let smi = (-3i16) as u16;
        assert_eq!(
            one(vec![encode_abx(Opcode::LoadSmi, 0, smi), ret(0, 0)]),
            (TrivialTag::Smi as u8, smi)
        );
        let load_prim = |bx: u16| vec![encode_abx(Opcode::LoadPrim, 0, bx), ret(0, 0)];
        assert_eq!(one(load_prim(1)), (prim, 1));
        assert_eq!(one(load_prim(5)), (prim, 4));
        assert_eq!(one(load_prim(4)), (TrivialTag::None as u8, 0));
        let const_getter = make(
            0,
            0,
            vec![encode_abx(Opcode::LoadConst, 0, 0), ret(0, 0)],
            vec![Value::from_i32(7)],
        );
        assert_eq!(
            (const_getter.trivial_tag(), const_getter.trivial_arg()),
            (TrivialTag::ConstIdx as u8, 0)
        );
        let empty_const = make(
            0,
            0,
            vec![encode_abx(Opcode::LoadConst, 0, 0), ret(0, 0)],
            vec![Value::EMPTY],
        );
        assert_eq!(empty_const.trivial_tag(), TrivialTag::None as u8);
        let field = make_full(
            0,
            0,
            vec![
                encode_abx(Opcode::LoadPrim, 0, 5),
                encode_abc(Opcode::GetPropIc, 1, 0, 2),
                ret(1, 0),
            ],
            Vec::new(),
            Box::from([Atom(0); 3]),
            Vec::new(),
        );
        assert_eq!(
            (field.trivial_tag(), field.trivial_arg()),
            (TrivialTag::OwnFieldIc as u8, 2)
        );
        let upval = make_full(
            0,
            0,
            vec![encode_abx(Opcode::GetUpval, 0, 1), ret(0, 0)],
            Vec::new(),
            Box::default(),
            vec![
                UpvalueDesc {
                    is_local: true,
                    index: 0,
                };
                2
            ],
        );
        assert_eq!(
            (upval.trivial_tag(), upval.trivial_arg()),
            (TrivialTag::UpvalIdx as u8, 1)
        );
        let tdz = make_full(
            0,
            0,
            vec![
                encode_abx(Opcode::GetUpval, 0, 1),
                encode_abx(Opcode::Ext, ExtOp::CheckTdz as u8, 0),
                0,
                ret(0, 0),
            ],
            Vec::new(),
            Box::default(),
            vec![
                UpvalueDesc {
                    is_local: true,
                    index: 0,
                };
                2
            ],
        );
        assert_eq!(
            (tdz.trivial_tag(), tdz.trivial_arg()),
            (TrivialTag::UpvalIdx as u8, 1)
        );
        let none = TrivialTag::None as u8;
        assert_eq!(make(0, 1, vec![ret(0, 0)], Vec::new()).trivial_tag(), none);
        let generator = make(ChunkFlags::GENERATOR, 0, vec![ret(0, 0)], Vec::new());
        assert_eq!(generator.trivial_tag(), none);
    }

    #[test]
    fn trivial_sub_comparator_patterns_are_classified_with_the_entry() {
        let make =
            |flags: u16,
             param_count: u16,
             code: Vec<u32>,
             handlers: Box<[crate::compiler::bytecode::ExceptionHandler]>| {
                let mut body = ChunkBody {
                    flags: ChunkFlags(flags),
                    max_regs: 8,
                    param_count,
                    code: code.into_boxed_slice(),
                    ..ChunkBody::default()
                };
                body.set_handlers(handlers);
                let mut chunk = Chunk::resident(VerifiedChunkBody::verified_for_test(body));
                chunk.enter(Entry::RUNS).expect("code that ends").0
            };
        let sub = |a: u8, b: u8, c: u8| encode_abc(Opcode::Sub, a, b, c);
        let ret = |a: u8, bx: u16| encode_abx(Opcode::Return, a, bx);
        let asc = vec![sub(3, 1, 2), ret(3, 0)];
        let desc = vec![sub(3, 2, 1), ret(3, 0)];
        let trailing = |mut code: Vec<u32>| {
            code.push(ret(0, RETURN_UNDEFINED));
            code
        };
        for flags in [0, ChunkFlags::STRICT, ChunkFlags::ARROW, ChunkFlags::METHOD] {
            for (code, expected) in [
                (asc.clone(), Some(false)),
                (desc.clone(), Some(true)),
                (trailing(asc.clone()), Some(false)),
                (trailing(desc.clone()), Some(true)),
            ] {
                let entry = make(flags, 2, code, Box::default());
                assert_eq!(entry.trivial_sub_descending(), expected, "{flags:#x}");
                assert_eq!(
                    TrivialTag::from_raw(entry.trivial_tag()),
                    TrivialTag::None,
                    "{flags:#x}"
                );
            }
        }
        let handler = crate::compiler::bytecode::ExceptionHandler {
            try_start: 0,
            try_end: 2,
            handler_pc: 0,
            catch_reg: 0,
            is_finally: false,
        };
        type Handlers = Box<[crate::compiler::bytecode::ExceptionHandler]>;
        let rejected: [(u16, u16, Vec<u32>, Handlers); 14] = [
            (0, 2, vec![sub(3, 1, 1), ret(3, 0)], Box::default()),
            (0, 2, vec![sub(3, 2, 2), ret(3, 0)], Box::default()),
            (0, 2, vec![sub(3, 1, 2), ret(2, 0)], Box::default()),
            (
                0,
                2,
                vec![sub(3, 1, 2), ret(3, RETURN_UNDEFINED)],
                Box::default(),
            ),
            (0, 1, asc.clone(), Box::default()),
            (0, 3, asc.clone(), Box::default()),
            (ChunkFlags::GENERATOR, 2, asc.clone(), Box::default()),
            (ChunkFlags::ASYNC, 2, asc.clone(), Box::default()),
            (ChunkFlags::BOUND, 2, asc.clone(), Box::default()),
            (ChunkFlags::CONSTRUCTOR, 2, asc.clone(), Box::default()),
            (ChunkFlags::DERIVED_CTOR, 2, asc.clone(), Box::default()),
            (ChunkFlags::NEEDS_ARGUMENTS, 2, asc.clone(), Box::default()),
            (ChunkFlags::HAS_DYNAMIC_ENV, 2, asc.clone(), Box::default()),
            (0, 2, asc.clone(), vec![handler].into_boxed_slice()),
        ];
        for (flags, param_count, code, handlers) in rejected {
            let entry = make(flags, param_count, code, handlers);
            assert_eq!(
                entry.trivial_sub_descending(),
                None,
                "{flags:#x} {param_count}"
            );
        }
    }
}
