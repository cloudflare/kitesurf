// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Instructions that both compilers emit in the same way. Each has its own functions for all the
//! others, because one reports errors and the other one only gives up.

use crate::compiler::bytecode::{
    CompareTest, Opcode, PrimKind, decode_a, decode_b, decode_bx, decode_c, decode_op, encode_abc,
    encode_abx,
};
use crate::compiler::emit::{Compiler, Fixup, FixupKind, FuncCtx, SMALL_MAP_LIMIT};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::{PoolStr, StrId};
use crate::value::Value;

impl FuncCtx {
    /// Returns the place of a constant in the pool, which holds each only once. `None` means
    /// that there are more than an index can tell apart.
    pub(crate) fn add_const(&mut self, value: Value) -> Option<u32> {
        debug_assert!(!value.is_empty(), "internal sentinel cannot be interned");
        if value.is_empty() {
            return None;
        }
        let bits = value.to_bits();
        let count = self.consts.len();
        if count < SMALL_MAP_LIMIT {
            let known = self.consts.iter().position(|entry| entry.to_bits() == bits);
            if let Some(index) = known {
                return Some(index as u32);
            }
        } else {
            // Tables and templates add many constants at once, so the pool can already be far
            // over the limit when the first single one arrives.
            if self.const_map.is_empty() {
                for (index, entry) in self
                    .consts
                    .iter()
                    .enumerate()
                    .filter(|(_, entry)| !entry.is_empty())
                {
                    self.const_map.insert(entry.to_bits(), index as u32);
                }
            }
            if let Some(&index) = self.const_map.get(&bits) {
                return Some(index);
            }
        }
        let index = u32::try_from(count).ok()?;
        self.consts.push(value);
        if count >= SMALL_MAP_LIMIT {
            self.const_map.insert(bits, index);
        }
        Some(index)
    }

    /// Emits a test of two words that jumps to `label` when its result is `when`. Instructions
    /// that only know one test have `StrictEq` in the second word.
    #[optimize(size)]
    pub(crate) fn emit_test(
        &mut self,
        header: u32,
        test: CompareTest,
        label: usize,
        when: bool,
        span: Span,
    ) {
        let pc = self.code.len();
        self.last_op = Some(pc);
        self.code.extend([header, test.payload(when)]);
        self.spans.push_n(span, 2);
        let kind = FixupKind::ExtRel24;
        self.fixups.push(Fixup { pc, label, kind });
    }

    /// Jumps to `label` when `reg === constant` is `when`, for a constant from `strict_key`.
    /// Returns false without emitting anything if no single instruction can do that.
    #[optimize(size)]
    pub(crate) fn emit_constant_jump(
        &mut self,
        reg: u8,
        constant: Value,
        label: usize,
        when: bool,
        span: Span,
    ) -> bool {
        let small = constant.as_i32().and_then(|int| u16::try_from(int).ok());
        let (op, operand) = match (prim_kind(constant), small) {
            (Some(prim), _) => (Opcode::CmpPrimJmp, prim as u16),
            (_, Some(int)) if when => (Opcode::CmpImmJmp, int),
            (_, Some(int)) => (Opcode::EqJmpFalseImm, int),
            _ => {
                // This one only jumps forward. Nearly every test does, and the checks of a
                // backward jump would make up most of its code in the interpreter loop.
                let ahead = self.labels.get(label).is_some_and(Option::is_none);
                let index = self.add_const(constant).map(u16::try_from);
                match index {
                    Some(Ok(index)) if ahead => (Opcode::CmpConstJmp, index),
                    _ => return false,
                }
            }
        };
        let header = encode_abx(op, reg, operand);
        self.emit_test(header, CompareTest::StrictEq, label, when, span);
        true
    }

    /// Loads `prim` into a register. Declarations do that for one register after the other, and
    /// a single instruction then does it for all of them.
    #[optimize(size)]
    pub(crate) fn emit_prim_run(&mut self, prim: PrimKind, reg: u8, span: Span) {
        let end = self.code.len();
        let last = self
            .last_op
            .filter(|&pc| pc + 1 == end && self.last_label != Some(end));
        if let Some(pc) = last {
            let word = self.code[pc];
            let count = match decode_op(word) {
                Opcode::LoadPrim if decode_bx(word) == prim as u16 => 1,
                Opcode::LoadPrims if decode_c(word) == prim as u8 => decode_b(word),
                _ => 0,
            };
            let first = decode_a(word);
            if count != 0 && first.checked_add(count) == Some(reg) {
                self.code[pc] = encode_abc(Opcode::LoadPrims, first, count + 1, prim as u8);
                return;
            }
        }
        self.last_op = Some(end);
        self.code
            .push(encode_abx(Opcode::LoadPrim, reg, prim as u16));
        self.spans.push(span);
    }
}

impl<'a> Compiler<'a> {
    pub(crate) fn pool_str_const_value(&mut self, id: StrId) -> Value {
        let strings = self.strings;
        let heap = &mut self.heap.strings;
        let id = match strings.slice(id) {
            PoolStr::Ascii(b) => heap.literal_ascii(b),
            PoolStr::Utf16(u) => heap.literal(u),
        };
        Value::from_string(id)
    }

    pub(crate) fn emit_pool_str(&mut self, dst: u8, id: StrId, span: Span) -> Result<(), JsError> {
        let value = self.pool_str_const_value(id);
        self.emit_const_value(dst, value, span)
    }

    pub(crate) fn intern_pool_str(&mut self, id: StrId) -> crate::value::StringId {
        let strings = self.strings;
        let heap = &mut self.heap.strings;
        match strings.slice(id) {
            PoolStr::Ascii(b) => heap.intern_ascii(b),
            PoolStr::Utf16(u) => heap.intern_utf16(u),
        }
    }
}

#[optimize(size)]
fn prim_kind(value: Value) -> Option<PrimKind> {
    if value.is_undefined() {
        return Some(PrimKind::Undefined);
    }
    if value.is_null() {
        return Some(PrimKind::Null);
    }
    value.as_bool().map(|value| match value {
        true => PrimKind::True,
        false => PrimKind::False,
    })
}
