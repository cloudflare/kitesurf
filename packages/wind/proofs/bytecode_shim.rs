// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

// Bind Wind's real bytecode submodules and include the verbatim ISA slice from bytecode.rs.
// ConstArray, Return flags, and private_place are copied here; Add register checks skip them.

use crate::atom::Atom;
use crate::error::Span;
use crate::tuning;
use crate::value::{ChunkId, SymbolId, Value};

#[path = "../src/compiler/bytecode/cache.rs"]
mod cache;
#[path = "../src/compiler/bytecode/cold.rs"]
mod cold;
#[path = "../src/compiler/bytecode/decode.rs"]
pub(crate) mod decode;
#[path = "../src/compiler/bytecode/number.rs"]
pub(crate) mod number;
#[path = "../src/compiler/bytecode/operands.rs"]
mod operands;
#[path = "../src/compiler/bytecode/spans.rs"]
mod spans;

pub use cache::{IcKind, InlineCache, PicEntry, PicTable};
pub(crate) use cold::*;
pub use operands::CompareTest;
pub(crate) use operands::{ElemIndex, JUMP_WHEN_TRUE, WrapOperand};
pub use spans::SpanTable;
pub(crate) use spans::Checkpoint;

pub(crate) const RETURN_UNDEFINED: u16 = 1;
pub(crate) const RETURN_ITER_RESULT: u8 = 1;

#[derive(Clone, Debug)]
pub enum ConstArray {
    I32(Box<[i32]>),
    F64(Box<[f64]>),
    Values(Box<[Value]>),
}

impl ConstArray {
    pub(crate) fn len(&self) -> usize {
        match self {
            Self::I32(items) => items.len(),
            Self::F64(items) => items.len(),
            Self::Values(items) => items.len(),
        }
    }

    pub(crate) fn heap_bytes(&self) -> usize {
        match self {
            Self::I32(items) => items.len() * core::mem::size_of::<i32>(),
            Self::F64(items) => items.len() * core::mem::size_of::<f64>(),
            Self::Values(items) => items.len() * core::mem::size_of::<Value>(),
        }
    }

    #[inline]
    pub(crate) fn is_primitive_value(value: Value) -> bool {
        if value.is_f64() {
            return !value.as_f64_unchecked().is_nan()
                || value.to_bits() == crate::value::CANON_NAN;
        }
        if value.is_string() {
            return value.to_bits() >> 32 == crate::value::TAG_STRING >> 32;
        }
        value.is_i32() || value.is_null() || value.is_undefined() || value.is_bool()
    }
}

impl InlineCache {
    pub(crate) const PRIVATE_NAME: u32 = 0x6800_0000;

    #[inline]
    pub(crate) const fn private_place(&self) -> Option<u32> {
        match self.atom.symbol_id() {
            Some(SymbolId(name)) if name & Self::PRIVATE_NAME == Self::PRIVATE_NAME => {
                Some(name & !Self::PRIVATE_NAME)
            }
            _ => None,
        }
    }
}

include!(env!("WIND_BYTECODE_ISA"));
