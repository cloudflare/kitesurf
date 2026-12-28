// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Constants stay the same for as long as their chunk does. Those that one collection has marked
//! are of no interest to the young ones after it, and a large script has very many of them.

use super::ChunkArena;
use crate::compiler::expr::unwrap_paren;
use crate::heap::ElementsKind;
use crate::parser::ast::{ArrayElem, AstArena, ExprId, ExprKind, StrId, UnaryOp};
use crate::value::{ChunkId, Value};

/// Packed primitive array literal stored on a chunk and copied on each evaluation.
/// `Values` holds numbers, null, booleans, undefined and strings. Every string is also in the
/// chunk's constants, so the collector marks it there and swap keeps it as a root.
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

    pub(crate) fn to_elements_kind(&self) -> ElementsKind {
        match self {
            Self::I32(items) => match items.as_ref() {
                [a] => ElementsKind::InlineI32 {
                    len: 1,
                    data: [*a, 0, 0],
                },
                [a, b] => ElementsKind::InlineI32 {
                    len: 2,
                    data: [*a, *b, 0],
                },
                [a, b, c] => ElementsKind::InlineI32 {
                    len: 3,
                    data: [*a, *b, *c],
                },
                _ => ElementsKind::PackedI32(items.to_vec()),
            },
            Self::F64(items) => ElementsKind::PackedF64(items.to_vec()),
            Self::Values(items) => ElementsKind::PackedValues(items.to_vec()),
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

    #[cfg(test)]
    pub(crate) fn same(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::I32(a), Self::I32(b)) => a == b,
            (Self::F64(a), Self::F64(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|(x, y)| x.to_bits() == y.to_bits())
            }
            (Self::Values(a), Self::Values(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|(x, y)| x.to_bits() == y.to_bits())
            }
            _ => false,
        }
    }
}

pub(crate) const CONST_ARRAY_MIN_LEN: usize = 4;

/// Packs a side-effect-free primitive literal slice into a chunk constant array.
/// Two passes reject mixed expressions without allocating and size the output once.
#[optimize(size)]
pub(crate) fn pack_const_array(
    arena: &AstArena,
    items: &[ArrayElem],
    mut string_value: impl FnMut(StrId) -> Value,
) -> Option<ConstArray> {
    let mut all_i32 = true;
    let mut all_num = true;
    for item in items {
        let ArrayElem::Expr(id) = *item else {
            return None;
        };
        let value = const_array_value(arena, id, &mut |_| Value::UNDEFINED)?;
        if !value.is_i32() {
            all_i32 = false;
            if !value.is_f64() {
                all_num = false;
            }
        }
    }
    if all_i32 {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let ArrayElem::Expr(id) = *item else {
                return None;
            };
            out.push(const_array_value(arena, id, &mut string_value)?.as_i32_unchecked());
        }
        return Some(ConstArray::I32(out.into_boxed_slice()));
    }
    if all_num {
        let mut out = Vec::with_capacity(items.len());
        for item in items {
            let ArrayElem::Expr(id) = *item else {
                return None;
            };
            out.push(const_array_value(arena, id, &mut string_value)?.as_number_unchecked());
        }
        return Some(ConstArray::F64(out.into_boxed_slice()));
    }
    let mut out = Vec::with_capacity(items.len());
    for item in items {
        let ArrayElem::Expr(id) = *item else {
            return None;
        };
        out.push(const_array_value(arena, id, &mut string_value)?);
    }
    Some(ConstArray::Values(out.into_boxed_slice()))
}

fn const_array_value(
    arena: &AstArena,
    expr: ExprId,
    string_value: &mut impl FnMut(StrId) -> Value,
) -> Option<Value> {
    let id = unwrap_paren(arena, expr);
    match arena.expr(id).kind {
        ExprKind::Number(number) => Some(Value::from_number(number)),
        ExprKind::String(text) => Some(string_value(text)),
        ExprKind::Null => Some(Value::NULL),
        ExprKind::Boolean(value) => Some(if value { Value::TRUE } else { Value::FALSE }),
        ExprKind::Unary { op, arg } => const_array_unary(arena, op, arg),
        _ => None,
    }
}

fn const_array_unary(arena: &AstArena, op: UnaryOp, arg: ExprId) -> Option<Value> {
    let inner = &arena.expr(unwrap_paren(arena, arg)).kind;
    match (op, inner) {
        (UnaryOp::Minus, ExprKind::Number(number)) => Some(Value::from_number(-*number)),
        (UnaryOp::Plus, ExprKind::Number(number)) => Some(Value::from_number(*number)),
        (UnaryOp::Void, ExprKind::Number(_) | ExprKind::Null | ExprKind::Boolean(_)) => {
            Some(Value::UNDEFINED)
        }
        _ => None,
    }
}

impl ChunkArena {
    /// Leaves out what the last collection has marked. New chunks are in a list, because the
    /// number of one that was freed long ago says nothing about the age of what has it now.
    pub(crate) fn visit_new_constants(&self, visit: &mut impl FnMut(Value)) {
        for &id in self.recent.iter().chain(&self.renewed) {
            let constants = self.get(id).map_or(&[][..], |chunk| chunk.constants());
            constants.iter().for_each(|&value| visit(value));
        }
    }

    /// The other half of `visit_new_constants`, for the check that nothing in it is young.
    /// Only a chunk that changed without a call of `renew_constants` can fail it.
    #[cfg(test)]
    pub(crate) fn visit_marked_constants(&self, visit: &mut impl FnMut(Value)) {
        let new = self.recent.iter().chain(&self.renewed).copied();
        let new: rustc_hash::FxHashSet<ChunkId> = new.collect();
        for id in (0..self.len()).map(ChunkId::from_index) {
            let chunk = self.get(id).filter(|_| !new.contains(&id));
            let constants = chunk.map_or(&[][..], |chunk| chunk.constants());
            constants.iter().for_each(|&value| visit(value));
        }
    }

    /// Has to follow every collection that marked the constants, and no other one.
    /// The next young collection relies on it.
    pub(crate) fn constants_are_marked(&mut self) {
        self.recent = Vec::new();
        self.renewed = Vec::new();
    }

    /// Has to follow every change of the constants of a chunk that exists already.
    /// New chunks need no call.
    pub(crate) fn renew_constants(&mut self, id: ChunkId) {
        self.renewed.push(id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::compiler::bytecode::{ChunkBody, Opcode, VerifiedChunkBody, encode_abx};
    use crate::vm::Vm;

    fn body(constant: i32) -> VerifiedChunkBody {
        VerifiedChunkBody::verified_for_test(ChunkBody {
            consts: vec![Value::from_i32(constant)],
            code: Box::from([encode_abx(Opcode::Return, 0, 0)]),
            ..ChunkBody::default()
        })
    }

    fn new_constants(chunks: &ChunkArena) -> Vec<i32> {
        let mut found = Vec::new();
        chunks.visit_new_constants(&mut |value| found.push(value.as_i32().expect("number")));
        found
    }

    fn count_marked(chunks: &ChunkArena) -> usize {
        let mut count = 0;
        chunks.visit_marked_constants(&mut |_| count += 1);
        count
    }

    #[test]
    fn only_what_was_added_or_replaced_since_the_last_collection_is_new() {
        let mut chunks = ChunkArena::new();
        let stub = chunks.push(body(1));
        let template = chunks.push(body(2));
        assert_eq!(new_constants(&chunks), [1, 2]);
        chunks.constants_are_marked();
        assert!(new_constants(&chunks).is_empty());
        chunks.push(body(3));
        let root = chunks.push(body(4));
        assert_eq!(new_constants(&chunks), [3, 4]);
        assert!(chunks.replace_lazy_chunk(stub, root));
        assert_eq!(new_constants(&chunks), [3, 4]);
        chunks.renew_constants(template);
        assert_eq!(new_constants(&chunks), [3, 4, 2]);
        assert_eq!(count_marked(&chunks), 0);
        chunks.constants_are_marked();
        assert!(new_constants(&chunks).is_empty());
        assert_eq!(count_marked(&chunks), 3);
    }

    #[test]
    fn a_chunk_in_the_place_of_a_removed_one_is_new() {
        let mut chunks = ChunkArena::new();
        chunks.push(body(1));
        chunks.constants_are_marked();
        let mark = chunks.mark();
        chunks.push(body(2));
        chunks.truncate(mark);
        chunks.push(body(3));
        assert_eq!(new_constants(&chunks), [3]);
    }

    #[test]
    fn a_chunk_with_the_number_of_a_freed_one_is_new() {
        let mut vm = Vm::new();
        let dead = vm.chunks.push(body(1));
        let kept = vm.chunks.push(body(2));
        vm.chunks.hold(kept);
        vm.collect_garbage(&mut crate::DefaultHost);
        assert!(new_constants(&vm.chunks).is_empty());
        assert_eq!(vm.chunks.push(body(3)), dead);
        assert_eq!(new_constants(&vm.chunks), [3]);
        assert_eq!(count_marked(&vm.chunks), 1);
    }

    /// The realm of a page is a copy of one that no collection has seen since its builtins were
    /// installed. The first one of the page may be a young one.
    #[test]
    fn the_constants_of_the_builtins_are_new_at_first() {
        let mut chunks = ChunkArena::new();
        chunks.push(body(1));
        chunks.mark_builtins();
        assert_eq!(new_constants(&chunks.clone()), [1]);
    }
}
