// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! What a call has to know about a function. Working it out once per function leaves a single
//! word to read per call, which matters for functions that do little more than return.

use super::{Chunk, ChunkBody, ChunkFlags, ExtOp, Opcode, decode_a, decode_op};

/// Set in the operand `c` of `Call` when no register holds a receiver. The call fills it in,
/// which saves an instruction in front of every call that is not a method call.
pub(crate) const NO_RECEIVER: u8 = 1;
/// The operand `bx` of a `Return` that ignores its register. Most functions that return nothing
/// would otherwise load `undefined` first.
pub(crate) const RETURN_UNDEFINED: u16 = 1;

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

    /// Returns `None` for code that could run past its end. The interpreter loop relies on the
    /// last instruction, as comparing the position with the length each time would cost more.
    fn of(body: &ChunkBody) -> Option<Self> {
        if !ends_safely(body) {
            return None;
        }
        const UNUSUAL: u16 = ChunkFlags::GENERATOR | ChunkFlags::ASYNC | ChunkFlags::BOUND;
        const NEVER_NEW: u16 =
            UNUSUAL | ChunkFlags::ARROW | ChunkFlags::METHOD | ChunkFlags::DERIVED_CTOR;
        let flags = body.flags;
        let resumes = flags.has(ChunkFlags::GENERATOR) != flags.has(ChunkFlags::ASYNC);
        let constructs = if flags.has(ChunkFlags::CONSTRUCTOR) {
            Self::CONSTRUCTS_CLASS
        } else {
            Self::CONSTRUCTS
        };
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
        ] {
            word |= if applies { bit } else { 0 };
        }
        Some(Self(word))
    }

    /// Whether any flag in `flags` is set.
    #[inline(always)]
    pub(crate) const fn has(self, flags: u64) -> bool {
        self.0 & flags != 0
    }

    #[inline(always)]
    pub(crate) const fn registers(self) -> usize {
        self.0 as u16 as usize
    }

    #[inline(always)]
    pub(crate) const fn parameters(self) -> usize {
        (self.0 >> 16) as u16 as usize
    }
}

fn ends_safely(body: &ChunkBody) -> bool {
    let code = &body.code;
    let returns = code.last().is_some_and(|w| decode_op(*w) == Opcode::Return);
    returns
        || code.len() >= 2 && {
            let header = code[code.len() - 2];
            decode_op(header) == Opcode::Ext && decode_a(header) == ExtOp::Throw as u8
        }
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
        let body = self.as_resident_mut()?;
        let entry = Entry::of(body)?;
        body.flags.0 |= ChunkFlags::HAS_RUN;
        self.entry = entry;
        entry.has(flags).then_some(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::bytecode::{UpvalueDesc, encode_abx};

    fn entry(flags: u16) -> Entry {
        let mut chunk = Chunk::resident(ChunkBody {
            flags: ChunkFlags(flags),
            max_regs: 300,
            param_count: 7,
            code: vec![encode_abx(Opcode::Return, 0, 0)],
            ..ChunkBody::default()
        });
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
    fn only_code_that_ends_can_run() {
        let mut chunk = Chunk::resident(ChunkBody::default());
        assert!(chunk.enter(Entry::RUNS).is_none());
        let body = chunk.as_resident_mut().expect("resident");
        body.code.push(encode_abx(Opcode::Return, 0, 0));
        body.upvalues.push(UpvalueDesc {
            is_local: true,
            index: 0,
        });
        assert!(chunk.enter(Entry::CONSTRUCTS_CLASS).is_none());
        let (entry, body) = chunk.enter(Entry::CALLS).expect("code that returns");
        assert!(entry.has(Entry::CAPTURES) && body.flags.has(ChunkFlags::HAS_RUN));
    }
}
