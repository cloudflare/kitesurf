// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Chunk body data types and function flags stored on each compiled bytecode chunk.
//! Shared by the compiler, runtime chunk storage and Kani proof crate.

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::atom::Atom;
use crate::error::Span;
use crate::value::Value;

use super::{ChunkCold, InlineCache, Opcode, PicTable, SpanTable, decode_op};

/// Upvalue capture descriptor resolved by scope analysis.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct UpvalueDesc {
    pub is_local: bool,
    pub index: u16,
}

/// Zero-cost exception handler table entry for `try`/`catch`/`finally`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct ExceptionHandler {
    pub try_start: u32,
    pub try_end: u32,
    pub handler_pc: u32,
    pub catch_reg: u8,
    pub is_finally: bool,
}

/// Function kind flags stored on `ChunkBody`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub struct ChunkFlags(pub u16);

impl ChunkFlags {
    pub const STRICT: u16 = 1 << 0;
    pub const ARROW: u16 = 1 << 1;
    pub const GENERATOR: u16 = 1 << 2;
    pub const ASYNC: u16 = 1 << 3;
    pub const CONSTRUCTOR: u16 = 1 << 4;
    pub const DERIVED_CTOR: u16 = 1 << 5;
    pub const HAS_DYNAMIC_ENV: u16 = 1 << 6;
    pub const NEEDS_ARGUMENTS: u16 = 1 << 7;
    pub const HAS_RUN: u16 = 1 << 8;
    /// Concise method or accessor: non-constructible and no own prototype.
    pub const METHOD: u16 = 1 << 9;
    pub(crate) const SCAN_VALID: u16 = 1 << 10;
    pub(crate) const SCAN_NEW_TARGET: u16 = 1 << 11;
    pub(crate) const SCAN_AWAIT: u16 = 1 << 12;
    pub(crate) const SCAN_EXTRA_ARGS: u16 = 1 << 13;
    pub(crate) const SCAN_MASK: u16 =
        Self::SCAN_VALID | Self::SCAN_NEW_TARGET | Self::SCAN_AWAIT | Self::SCAN_EXTRA_ARGS;
    pub(crate) const NOT_FLAT_CTOR: u16 = 1 << 14;
    /// Made by `bind`, or the parameters of a generator. Neither is code that a call can run.
    /// The two never meet, so they share the bit.
    pub(crate) const BOUND: u16 = 1 << 15;

    /// Returns `true` when `flag` is set.
    #[inline]
    pub const fn has(self, flag: u16) -> bool {
        (self.0 & flag) != 0
    }
}

/// Compiled bytecode payload for a script, module, or function.
#[derive(Clone, Debug)]
pub struct ChunkBody {
    pub name: Atom,
    /// The name that a function without one gets from where it is defined, as in `f = () => 1`.
    /// Apart from `name`, which stack traces print and which can stand for `eval` code.
    pub inferred_name: Atom,
    pub flags: ChunkFlags,
    pub param_count: u16,
    pub length: u16,
    pub max_regs: u16,
    pub code: Box<[u32]>,
    pub consts: Vec<Value>,
    pub ics: Box<[InlineCache]>,
    pub(crate) ic_atoms: Box<[Atom]>,
    pub pics: Box<[PicTable]>,
    pub upvalues: Vec<UpvalueDesc>,
    pub spans: SpanTable,
    pub source_span: Span,
    pub(crate) cold: Option<Box<ChunkCold>>,
    pub expected_slots: u8,
    pub ctor_samples: u8,
    pub(crate) source_id: u16,
}

const _: () = crate::platform::assert_size_32::<ChunkBody>(104);

impl ChunkBody {
    /// The entry in the lazy store that this stub stands for.
    /// Once the function is compiled, nothing in the chunk refers to the entry.
    pub(crate) fn lazy_id(&self) -> Option<u32> {
        match self.code[..] {
            [word, id, ..] if decode_op(word) == Opcode::CompileLazy => Some(id),
            _ => None,
        }
    }

    /// Memory of the chunk and its lists. Its caches can grow while the code runs, so a
    /// collection measures it again.
    pub(super) fn bytes(&self) -> usize {
        fn list<T>(items: &Vec<T>) -> usize {
            items.capacity() * core::mem::size_of::<T>()
        }
        core::mem::size_of::<Self>()
            + core::mem::size_of_val(&*self.code)
            + list(&self.consts)
            + core::mem::size_of_val(&*self.ics)
            + core::mem::size_of_val(&*self.ic_atoms)
            + core::mem::size_of_val(&*self.pics)
            + list(&self.upvalues)
            + self.spans.bytes()
            + self.cold.as_deref().map_or(0, ChunkCold::bytes)
    }

    /// What the property `name` of a function with this code starts with.
    pub(crate) fn property_name(&self) -> Atom {
        if self.name.is_invalid() {
            self.inferred_name
        } else {
            self.name
        }
    }

    /// Names an anonymous function. Doing that for every closure instead would give each of
    /// them properties, and a `prototype`, that hardly anybody looks at.
    pub(crate) fn infer_name(&mut self, name: Atom) -> bool {
        let anonymous = self.property_name().is_invalid();
        if anonymous {
            self.inferred_name = name;
        }
        anonymous
    }
}

impl Default for ChunkBody {
    fn default() -> Self {
        Self {
            name: Atom::INVALID,
            inferred_name: Atom::INVALID,
            flags: ChunkFlags(0),
            param_count: 0,
            length: 0,
            max_regs: 1,
            code: Box::default(),
            consts: Vec::new(),
            ics: Box::default(),
            ic_atoms: Box::default(),
            pics: Box::default(),
            upvalues: Vec::new(),
            spans: SpanTable::default(),
            source_span: Span::default(),
            cold: None,
            expected_slots: 0,
            ctor_samples: 0,
            source_id: 0,
        }
    }
}
