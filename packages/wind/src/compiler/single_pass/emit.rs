// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Shared bytecode emission helpers for the single-pass compiler.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::{Fixup, FixupKind, FuncCtx, MAX_LOCAL_REG};
use crate::compiler::scope::Resolved;
use crate::error::Span;
use crate::value::{ChunkId, Value};

use super::lexer::{Token, decode_string_units, regexp_flag_units};
use super::{R, SinglePass};

impl<'a> SinglePass<'a> {
    #[inline]
    pub(super) fn ctx(&self) -> &FuncCtx {
        &self.funcs[self.cur_func]
    }

    #[inline]
    pub(super) fn ctx_mut(&mut self) -> &mut FuncCtx {
        &mut self.funcs[self.cur_func]
    }

    #[inline]
    pub(super) fn emit(&mut self, word: u32, span: Span) {
        let f = &mut self.funcs[self.cur_func];
        f.code.push(word);
        f.spans.push(span);
    }

    #[inline]
    pub(super) fn emit_op(&mut self, word: u32, span: Span) {
        let f = &mut self.funcs[self.cur_func];
        f.last_op = Some(f.code.len());
        f.code.push(word);
        f.spans.push(span);
    }

    #[inline]
    pub(super) fn emit_abc(&mut self, op: Opcode, a: u8, b: u8, c: u8, span: Span) {
        self.emit_op(encode_abc(op, a, b, c), span);
    }

    #[inline]
    pub(super) fn emit_abx(&mut self, op: Opcode, a: u8, bx: u16, span: Span) {
        self.emit_op(encode_abx(op, a, bx), span);
    }

    #[inline]
    pub(super) fn emit_abci(&mut self, op: Opcode, a: u8, b: u8, imm: i8, span: Span) {
        self.emit_op(encode_abci(op, a, b, imm), span);
    }

    #[inline]
    pub(super) fn emit_sjx(&mut self, op: Opcode, delta: i32, span: Span) {
        self.emit_op(encode_sjx(op, delta), span);
    }

    #[inline]
    pub(super) fn emit_ext(&mut self, op: ExtOp, arg0: u16, payload: u32, span: Span) {
        let header = encode_abx(Opcode::Ext, op as u8, arg0);
        self.emit_op(header, span);
        self.emit(payload, span);
    }

    pub(super) fn new_label(&mut self) -> usize {
        let f = self.ctx_mut();
        f.labels.push(None);
        f.labels.len() - 1
    }

    pub(super) fn bind_label(&mut self, label: usize) -> usize {
        let pos = self.ctx().code.len();
        if let Some(slot) = self.ctx_mut().labels.get_mut(label) {
            *slot = Some(pos);
        }
        self.ctx_mut().last_label = Some(pos);
        pos
    }

    pub(super) fn add_fixup(&mut self, pc: usize, label: usize, kind: FixupKind) {
        self.ctx_mut().fixups.push(Fixup { pc, label, kind });
    }

    pub(super) fn emit_jmp_label(&mut self, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        self.emit_sjx(Opcode::Jmp, 0, span);
        self.add_fixup(pc, label, FixupKind::Rel24);
    }

    pub(super) fn emit_jmp_if_false_label(&mut self, reg: u8, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        self.emit_abx(Opcode::JmpIfFalse, reg, 0, span);
        self.add_fixup(
            pc,
            label,
            FixupKind::Rel16 {
                op: Opcode::JmpIfFalse,
                a: reg,
            },
        );
    }

    pub(super) fn emit_jmp_if_true_label(&mut self, reg: u8, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        self.emit_abx(Opcode::JmpIfTrue, reg, 0, span);
        self.add_fixup(
            pc,
            label,
            FixupKind::Rel16 {
                op: Opcode::JmpIfTrue,
                a: reg,
            },
        );
    }

    pub(super) fn emit_ext_nullish_jump(&mut self, op: ExtOp, reg: u8, label: usize, span: Span) {
        let pc = self.ctx().code.len();
        self.emit_ext(op, u16::from(reg), 0, span);
        self.add_fixup(pc, label, FixupKind::ExtRel24);
    }

    #[inline(always)]
    pub(super) fn temp_mark(&self) -> u16 {
        self.ctx().temp_live
    }

    #[inline(always)]
    pub(super) fn free_temps(&mut self, mark: u16) {
        self.ctx_mut().temp_live = mark;
    }

    pub(super) fn alloc_temps(&mut self, n: u16) -> R<u8> {
        let f = self.ctx_mut();
        let base = f.locals_next + f.temp_live;
        if n > 0 && base + n > MAX_LOCAL_REG {
            return Err(());
        }
        f.temp_live += n;
        let high = base + n;
        if high > f.max_regs {
            f.max_regs = high;
        }
        if high > f.max_fast_regs {
            f.max_fast_regs = high;
        }
        Ok(base as u8)
    }

    pub(super) fn alloc_temp(&mut self) -> R<u8> {
        self.alloc_temps(1)
    }

    pub(super) fn alloc_hidden_local(&mut self) -> R<u8> {
        let f = self.ctx_mut();
        let reg = f.locals_next + f.temp_live;
        if reg >= MAX_LOCAL_REG {
            return Err(());
        }
        f.locals_next = reg + 1;
        let high = reg + 1;
        if high > f.max_regs {
            f.max_regs = high;
        }
        if high > f.max_fast_regs {
            f.max_fast_regs = high;
        }
        Ok(reg as u8)
    }

    #[inline]
    pub(super) fn emit_mov(&mut self, dst: u8, src: u8, span: Span) {
        if dst != src {
            self.emit_abx(Opcode::Mov, dst, u16::from(src), span);
        }
    }

    pub(super) fn emit_load_prim(&mut self, prim: PrimKind, dst: u8, span: Span) {
        self.emit_abx(Opcode::LoadPrim, dst, prim as u16, span);
    }

    pub(super) fn emit_undefined(&mut self, dst: u8, span: Span) {
        self.emit_load_prim(PrimKind::Undefined, dst, span);
    }

    pub(super) fn emit_bool(&mut self, value: bool, dst: u8, span: Span) {
        let prim = if value {
            PrimKind::True
        } else {
            PrimKind::False
        };
        self.emit_load_prim(prim, dst, span);
    }

    pub(super) fn intern_const(&mut self, value: Value) -> R<u16> {
        let bits = value.to_bits();
        let f = self.ctx_mut();
        if f.consts.len() < 8 {
            if let Some(idx) = f.consts.iter().position(|v| v.to_bits() == bits) {
                return Ok(idx as u16);
            }
        } else if let Some(&idx) = f.const_map.get(&bits) {
            return u16::try_from(idx).map_err(|_| ());
        }
        if f.consts.len() >= u16::MAX as usize {
            return Err(());
        }
        let idx = f.consts.len() as u32;
        if idx as usize == 8 && f.const_map.is_empty() {
            for (i, entry) in f.consts.iter().enumerate() {
                f.const_map.insert(entry.to_bits(), i as u32);
            }
        }
        f.consts.push(value);
        if idx as usize >= 8 {
            f.const_map.insert(bits, idx);
        }
        Ok(idx as u16)
    }

    pub(super) fn emit_const_value(&mut self, dst: u8, value: Value, span: Span) -> R<()> {
        let idx = self.intern_const(value)?;
        self.emit_abx(Opcode::LoadConst, dst, idx, span);
        Ok(())
    }

    pub(super) fn emit_number(&mut self, dst: u8, number: f64, span: Span) -> R<()> {
        let smi = number.fract() == 0.0
            && (-32768.0..=32767.0).contains(&number)
            && !(number == 0.0 && number.is_sign_negative());
        if smi {
            let raw = number as i16 as u16;
            self.emit_abx(Opcode::LoadSmi, dst, raw, span);
            return Ok(());
        }
        self.emit_const_value(dst, Value::from_number(number), span)
    }

    pub(super) fn emit_string_units(&mut self, dst: u8, units: &[u16], span: Span) -> R<()> {
        let id = self.heap.strings.intern_utf16(units);
        self.emit_const_value(dst, Value::from_string(id), span)
    }

    pub(super) fn string_const_value(&mut self, units: &[u16]) -> Value {
        let id = self.heap.strings.intern_utf16(units);
        Value::from_string(id)
    }

    pub(super) fn emit_atom_key_const(&mut self, atom: Atom, dst: u8, span: Span) -> R<()> {
        let text = self.atoms.resolve(atom).ok_or(())?;
        let mut units: SmallVec<[u16; 32]> = SmallVec::new();
        units.extend(text.encode_utf16());
        let value = self.string_const_value(&units);
        self.emit_const_value(dst, value, span)
    }

    pub(super) fn decode_string_token(&self, tok: Token) -> R<SmallVec<[u16; 32]>> {
        decode_string_units(self.lex.src, tok.start, tok.end, self.decode_surrogates)
    }

    pub(super) fn emit_regexp(&mut self, dst: u8, pattern: &str, flags: u16, span: Span) -> R<()> {
        let pattern_id = if self.decode_surrogates {
            self.heap
                .strings
                .intern_utf16(&crate::parser::parser_units(pattern))
        } else {
            self.heap.strings.intern_str(pattern)
        };
        let flag_units = regexp_flag_units(flags);
        let flag_id = self.heap.strings.intern_utf16(&flag_units);
        let pat_idx = self.intern_const(Value::from_string(pattern_id))?;
        let flag_idx = self.intern_const(Value::from_string(flag_id))?;
        let payload = u32::from(pat_idx) | (u32::from(flag_idx) << 16);
        self.emit_ext(ExtOp::NewRegExp, u16::from(dst), payload, span);
        Ok(())
    }

    pub(super) fn chunk_atom_idx(&mut self, atom: Atom) -> R<u16> {
        let f = self.ctx_mut();
        if f.chunk_atoms.len() < 8 {
            if let Some(idx) = f.chunk_atoms.iter().position(|&entry| entry == atom) {
                return Ok(idx as u16);
            }
        } else if let Some(&idx) = f.atom_map.get(&atom) {
            return Ok(idx);
        }
        if f.chunk_atoms.len() >= u16::MAX as usize {
            return Err(());
        }
        let idx = f.chunk_atoms.len() as u16;
        if idx as usize == 8 && f.atom_map.is_empty() {
            for (i, &entry) in f.chunk_atoms.iter().enumerate() {
                f.atom_map.insert(entry, i as u16);
            }
        }
        f.chunk_atoms.push(atom);
        if idx as usize >= 8 {
            f.atom_map.insert(atom, idx);
        }
        Ok(idx)
    }

    pub(super) fn ic_slot(&mut self, atom: Atom) -> Option<u8> {
        let f = self.ctx_mut();
        if f.ics.len() < 256 {
            let idx = f.ics.len() as u8;
            f.ics.push(InlineCache::new(atom));
            return Some(idx);
        }
        f.shared_ic_slot(atom)
    }

    pub(super) fn push_child_chunk(&mut self, parent: usize, child: ChunkId) -> R<u16> {
        let f = self.funcs.get_mut(parent).ok_or(())?;
        if f.child_chunks.len() >= u16::MAX as usize {
            return Err(());
        }
        let idx = f.child_chunks.len() as u16;
        f.child_chunks.push(child);
        Ok(idx)
    }

    pub(super) fn emit_new_closure(
        &mut self,
        parent: usize,
        dst: u8,
        child: ChunkId,
        span: Span,
    ) -> R<()> {
        let idx = self.push_child_chunk(parent, child)?;
        self.last_closure = Some((span.start, self.cur.start));
        self.last_closure_chunk = Some(child);
        let saved = self.cur_func;
        self.cur_func = parent;
        self.emit_ext(ExtOp::NewClosure, u16::from(dst), u32::from(idx), span);
        self.cur_func = saved;
        Ok(())
    }

    pub(super) fn name_last_closure(&mut self, name: Atom) -> bool {
        let Some(child) = self.last_closure_chunk else {
            return false;
        };
        // Most of the time it is the function that was finished last.
        // Numbers cannot be turned into positions, because freed ones are used again.
        let mut built = self.built.iter_mut().enumerate().rev();
        let Some((_, body)) = built.find(|&(index, _)| self.chunks.upcoming(index) == child) else {
            return false;
        };
        body.name = name;
        true
    }

    // The chunk cannot carry an inferred name: a page may pick "eval" or "script", which
    // scope lookup takes for an eval frame, and stack traces would start to print it.
    pub(super) fn emit_define_function_name(
        &mut self,
        value_reg: u8,
        name: Atom,
        span: Span,
    ) -> R<()> {
        let mark = self.temp_mark();
        let text = self.alloc_temp()?;
        self.emit_atom_key_const(name, text, span)?;
        let key = self.atoms.intern("name");
        let index = self.chunk_atom_idx(key)?;
        let payload = u32::from(value_reg) | (u32::from(text) << 8) | (u32::from(index) << 16);
        self.emit_ext(ExtOp::DefineDataProp, DEFINE_FUNCTION_NAME, payload, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(super) fn emit_this(&mut self, dst: u8, span: Span) -> R<()> {
        let atom = self.atom_this;
        match self.resolve_name(atom, span.start)? {
            Resolved::Local { reg, .. } => {
                self.emit_mov(dst, reg, span);
                Ok(())
            }
            Resolved::Upval { index, .. } => {
                self.emit_abx(Opcode::GetUpval, dst, index, span);
                Ok(())
            }
            Resolved::Global => {
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_abx(Opcode::GetGlobalIc, dst, idx, span);
                Ok(())
            }
            Resolved::WideLocal { .. } | Resolved::Dynamic { .. } => Err(()),
        }
    }

    pub(super) fn store_ident_value(&mut self, atom: Atom, value_reg: u8, span: Span) -> R<()> {
        match self.resolve_name(atom, span.start)? {
            Resolved::Local { reg, .. } => {
                self.emit_mov(reg, value_reg, span);
                Ok(())
            }
            Resolved::Upval { index, .. } => {
                self.emit_abx(Opcode::SetUpval, value_reg, index, span);
                Ok(())
            }
            Resolved::Global => {
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_ext(
                    ExtOp::SetGlobalIc,
                    u16::from(value_reg),
                    u32::from(idx),
                    span,
                );
                Ok(())
            }
            Resolved::WideLocal { .. } | Resolved::Dynamic { .. } => Err(()),
        }
    }
}
