// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Dynamic scope lowering for `with` statements.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::{Compiler, MAX_LOCAL_REG};
use crate::compiler::scope::Resolved;
use crate::compiler::with_lvalue::{PLAIN_MARK, collect_stmt_lvalue};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;
use crate::value::ChunkId;
use crate::vm::sign_extend_24;

use super::Ctx;

const WITH_SRC_CLOSURE: u8 = 0xFE;
const WITH_CLOSURE_MAGIC: u8 = 0x5A;
const WITH_PUSH: u8 = 0xA0;
const WITH_GET: u8 = 0xA1;
const WITH_SET: u8 = 0xA2;
const WITH_TYPEOF: u8 = 0xA3;
const WITH_DELETE: u8 = 0xA4;
const WITH_THIS: u8 = 0xA5;
const WITH_GET_REF: u8 = 0xA6;
const WITH_SET_REF: u8 = 0xA7;
const WITH_CAPTURE: u8 = 0xA8;

fn with_custom(sub: u8, source: u8, skip: u8, reg: u8, atom: u16) -> [u32; 2] {
    [
        encode_abx(
            Opcode::Ext,
            ExtOp::PopWith as u8,
            u16::from(source) | (u16::from(skip) << 8),
        ),
        u32::from(atom) | (u32::from(reg) << 16) | (u32::from(sub) << 24),
    ]
}

fn op_width(op: Opcode) -> usize {
    match op {
        Opcode::Ext | Opcode::BinaryConst => 2,
        Opcode::LtJmpFalseImm
        | Opcode::LeJmpFalseImm
        | Opcode::EqJmpFalseImm
        | Opcode::AddIntImmJmp
        | Opcode::UpdateNumericJmp => 2,
        _ => 1,
    }
}

fn closure_header() -> u32 {
    let op = ExtOp::PopWith as u8;
    encode_abx(Opcode::Ext, op, WITH_SRC_CLOSURE as u16)
}

fn push_fallback_words(
    new_code: &mut Vec<u32>,
    new_spans: &mut Vec<Span>,
    fallback: &[u32],
    span: Span,
) {
    if fallback.is_empty() {
        return;
    }
    new_code.extend_from_slice(fallback);
    new_spans.resize(new_spans.len() + fallback.len(), span);
}

fn set_sub(
    span: Span,
    atom_idx: u16,
    pending_ref: &mut Option<u16>,
    lvalue_spans: &[(u32, u32)],
) -> u8 {
    let plain = lvalue_spans.contains(&(span.start | PLAIN_MARK, span.end));
    if plain || *pending_ref == Some(atom_idx) {
        *pending_ref = None;
        WITH_SET_REF
    } else {
        WITH_SET
    }
}

fn capture_plan(
    code: &[u32],
    spans: &[Span],
    start: usize,
    end: usize,
    marks: &[(u32, u32)],
) -> Vec<(usize, u16)> {
    let mut plan = Vec::new();
    let mut pc = start;
    while pc < end {
        let word = code[pc];
        let op = decode_op(word);
        if op == Opcode::Ext
            && decode_a(word) == ExtOp::SetGlobalIc as u8
            && let Some(span) = spans.get(pc).copied()
            && marks.iter().any(|&(s, e)| {
                s & PLAIN_MARK != 0 && (s & !PLAIN_MARK) == span.start && e == span.end
            })
        {
            let mut pos = pc;
            while pos > start
                && spans
                    .get(pos - 1)
                    .is_some_and(|s| s.start >= span.start && s.end <= span.end)
            {
                pos -= 1;
            }
            plan.push((pos, code.get(pc + 1).copied().unwrap_or(0) as u16));
        }
        pc += op_width(op);
    }
    plan.sort_by_key(|entry| entry.0);
    plan
}

fn is_delete_follow(id_span: Span, code: &[u32], spans: &[Span], next: usize) -> bool {
    let Some(&word) = code.get(next) else {
        return false;
    };
    if decode_op(word) != Opcode::LoadPrim || decode_bx(word) != PrimKind::True as u16 {
        return false;
    }
    let nspan = spans.get(next).copied().unwrap_or_default();
    nspan.start <= id_span.start
        && nspan.end >= id_span.end
        && (nspan.start != id_span.start || nspan.end != id_span.end)
}

fn is_undefined_receiver(code: &[u32], next: usize, dst: u8) -> bool {
    let Some(&word) = code.get(next) else {
        return false;
    };
    decode_op(word) == Opcode::LoadPrim
        && decode_bx(word) == PrimKind::Undefined as u16
        && decode_a(word) == dst + 1
}

fn read_fallback_words(resolved: Resolved, dst: u8) -> (u8, Vec<u32>) {
    match resolved {
        Resolved::Local { reg, .. } => (1, vec![encode_abx(Opcode::Mov, dst, reg as u16)]),
        Resolved::WideLocal { slot, .. } => (
            2,
            vec![
                encode_abx(Opcode::Ext, ExtOp::GetWideLocal as u8, dst as u16),
                u32::from(slot),
            ],
        ),
        Resolved::Upval { index, .. } => (1, vec![encode_abx(Opcode::GetUpval, dst, index)]),
        Resolved::Global => (0, Vec::new()),
    }
}

fn set_fallback_words(resolved: Resolved, value_reg: u8) -> (u8, Vec<u32>) {
    match resolved {
        Resolved::Local { reg, .. } => (1, vec![encode_abx(Opcode::Mov, reg, value_reg as u16)]),
        Resolved::WideLocal { slot, .. } => (
            2,
            vec![
                encode_abx(Opcode::Ext, ExtOp::SetWideLocal as u8, value_reg as u16),
                u32::from(slot),
            ],
        ),
        Resolved::Upval { index, .. } => (1, vec![encode_abx(Opcode::SetUpval, value_reg, index)]),
        Resolved::Global => (0, Vec::new()),
    }
}

fn typeof_fallback_words(resolved: Resolved, dst: u8) -> (u8, Vec<u32>) {
    match resolved {
        Resolved::Local { reg, .. } => (
            2,
            vec![
                encode_abx(Opcode::Ext, ExtOp::TypeOf as u8, dst as u16),
                u32::from(reg),
            ],
        ),
        Resolved::WideLocal { slot, .. } => (
            4,
            vec![
                encode_abx(Opcode::Ext, ExtOp::GetWideLocal as u8, dst as u16),
                u32::from(slot),
                encode_abx(Opcode::Ext, ExtOp::TypeOf as u8, dst as u16),
                u32::from(dst),
            ],
        ),
        Resolved::Upval { index, .. } => (
            3,
            vec![
                encode_abx(Opcode::GetUpval, dst, index),
                encode_abx(Opcode::Ext, ExtOp::TypeOf as u8, dst as u16),
                u32::from(dst),
            ],
        ),
        Resolved::Global => (0, Vec::new()),
    }
}

impl<'a> Compiler<'a> {
    pub(super) fn compile_with(
        &mut self,
        object: ExprId,
        body: StmtId,
        span: Span,
        ctx: &mut Ctx,
    ) -> Result<(), JsError> {
        let mark = self.temp_mark();
        let obj = self.alloc_temp(span)?;
        self.compile_expr_to(object, obj)?;
        let head = self.alloc_hidden_local(span)?;
        let _this = self.alloc_hidden_local(span)?;
        let _ref_obj = self.alloc_hidden_local(span)?;
        let _ref_atom = self.alloc_hidden_local(span)?;
        let mut lvalue_spans = Vec::new();
        collect_stmt_lvalue(self.arena, body, &mut lvalue_spans);
        let parent = ctx.with_stack.last().copied().unwrap_or(WITH_SRC_CLOSURE);
        let push_header = encode_abx(
            Opcode::Ext,
            ExtOp::PopWith as u8,
            u16::from(obj) | (u16::from(parent) << 8),
        );
        let push_payload = (u32::from(head) << 16) | (u32::from(WITH_PUSH) << 24);
        self.emit(push_header, span);
        self.emit(push_payload, span);
        self.ctx_mut().flags |= ChunkFlags::HAS_DYNAMIC_ENV;
        let start = self.ctx().code.len();
        let chunks_before = self.chunks.len();
        let saved = self.hide_with_scopes();
        ctx.with_stack.push(head);
        let result = self.compile_stmt_with(body, ctx);
        ctx.with_stack.pop();
        self.restore_with_scopes(saved);
        if result.is_ok() {
            let end = self.ctx().code.len();
            if let Err(error) = self.rewrite_cur_with(start, end, head, &lvalue_spans) {
                self.free_temps(mark);
                return Err(error);
            }
            if let Err(error) = self.rewrite_new_chunks(chunks_before, &lvalue_spans) {
                self.free_temps(mark);
                return Err(error);
            }
        }
        self.free_temps(mark);
        result
    }

    fn hide_with_scopes(&mut self) -> Vec<(usize, usize, bool)> {
        let mut saved = Vec::new();
        let mut next = Some(self.cur);
        while let Some(index) = next {
            let Some(ctx) = self.funcs.get_mut(index) else {
                break;
            };
            for (frame_idx, frame) in ctx.scopes.iter_mut().enumerate() {
                saved.push((index, frame_idx, frame.hidden));
                frame.hidden = true;
            }
            next = ctx.parent;
        }
        saved
    }

    fn restore_with_scopes(&mut self, saved: Vec<(usize, usize, bool)>) {
        for (func_idx, frame_idx, hidden) in saved.into_iter().rev() {
            if let Some(frame) = self
                .funcs
                .get_mut(func_idx)
                .and_then(|ctx| ctx.scopes.get_mut(frame_idx))
            {
                frame.hidden = hidden;
            }
        }
    }

    fn resolve_with_fallback(&mut self, atom: Atom) -> Result<Resolved, JsError> {
        let previous = self.resolve_hidden;
        self.resolve_hidden = true;
        let result = self.resolve_name(atom);
        self.resolve_hidden = previous;
        result
    }

    fn with_read_fallback(&mut self, atom: Atom, dst: u8) -> Result<(u8, Vec<u32>), JsError> {
        let resolved = self.resolve_with_fallback(atom)?;
        Ok(read_fallback_words(resolved, dst))
    }

    fn with_set_fallback(&mut self, atom: Atom, value_reg: u8) -> Result<(u8, Vec<u32>), JsError> {
        let resolved = self.resolve_with_fallback(atom)?;
        Ok(set_fallback_words(resolved, value_reg))
    }

    fn with_typeof_fallback(&mut self, atom: Atom, dst: u8) -> Result<(u8, Vec<u32>), JsError> {
        let resolved = self.resolve_with_fallback(atom)?;
        Ok(typeof_fallback_words(resolved, dst))
    }

    fn insert_cur_words(&mut self, at: usize, words: &[u32], span: Span) {
        let cur = self.cur;
        for (offset, &word) in words.iter().enumerate() {
            let pos = at + offset;
            let f = &mut self.funcs[cur];
            f.code.insert(pos, word);
            f.spans.insert(pos, span);
            for label in f.labels.iter_mut().flatten() {
                if *label >= pos {
                    *label += 1;
                }
            }
            for fixup in &mut f.fixups {
                if fixup.pc >= pos {
                    fixup.pc += 1;
                }
            }
            for handler in &mut f.handlers_pending {
                if handler.try_start >= pos {
                    handler.try_start += 1;
                }
                if handler.try_end >= pos {
                    handler.try_end += 1;
                }
                if handler.handler >= pos {
                    handler.handler += 1;
                }
            }
        }
    }

    fn rewrite_cur_with(
        &mut self,
        start: usize,
        end: usize,
        source: u8,
        lvalue_spans: &[(u32, u32)],
    ) -> Result<(), JsError> {
        let cur = self.cur;
        let plan = capture_plan(
            &self.funcs[cur].code,
            &self.funcs[cur].spans,
            start,
            end,
            lvalue_spans,
        );
        for &(pos, atom_idx) in plan.iter().rev() {
            let span = self.funcs[cur].spans.get(pos).copied().unwrap_or_default();
            let custom = with_custom(WITH_CAPTURE, source, 0, 0, atom_idx);
            self.insert_cur_words(pos, &custom, span);
        }
        let mut pc = start;
        let mut end = end + plan.len() * 2;
        let mut pending_ref: Option<u16> = None;
        while pc < end {
            let word = self.funcs[cur].code[pc];
            let op = decode_op(word);
            let span = self.funcs[cur].spans.get(pc).copied().unwrap_or_default();
            if op == Opcode::GetGlobalIc {
                let dst = decode_a(word);
                let atom_idx = decode_bx(word);
                if pc + 1 < end
                    && is_delete_follow(span, &self.funcs[cur].code, &self.funcs[cur].spans, pc + 1)
                {
                    let custom = with_custom(WITH_DELETE, source, 0, dst, atom_idx);
                    self.funcs[cur].code[pc] = custom[0];
                    self.insert_cur_words(pc + 1, &[custom[1]], span);
                    end += 1;
                    pc += 2;
                    continue;
                }
                let call_this =
                    if pc + 1 < end && is_undefined_receiver(&self.funcs[cur].code, pc + 1, dst) {
                        Some(dst + 1)
                    } else {
                        None
                    };
                let atom = self.funcs[cur]
                    .chunk_atoms
                    .get(usize::from(atom_idx))
                    .copied()
                    .unwrap_or(Atom::INVALID);
                let is_lvalue = lvalue_spans.contains(&(span.start, span.end));
                if is_lvalue {
                    pending_ref = Some(atom_idx);
                }
                let (skip, fallback) = self.with_read_fallback(atom, dst)?;
                let sub = if is_lvalue { WITH_GET_REF } else { WITH_GET };
                let custom = with_custom(sub, source, skip, dst, atom_idx);
                self.funcs[cur].code[pc] = custom[0];
                self.insert_cur_words(pc + 1, &[custom[1]], span);
                end += 1;
                let mut insert_at = pc + 2;
                if !fallback.is_empty() {
                    self.insert_cur_words(insert_at, &fallback, span);
                    insert_at += fallback.len();
                    end += fallback.len();
                }
                if let Some(this_reg) = call_this {
                    let this = with_custom(WITH_THIS, source, 0, this_reg, 0);
                    self.funcs[cur].code[insert_at] = this[0];
                    self.insert_cur_words(insert_at + 1, &[this[1]], span);
                    end += 1;
                    pc += 2 + fallback.len() + 2;
                } else {
                    pc += 2 + fallback.len();
                }
                continue;
            }
            if op == Opcode::Ext {
                let payload = self.funcs[cur].code.get(pc + 1).copied().unwrap_or(0);
                let subop = decode_a(word);
                if subop == ExtOp::SetGlobalIc as u8 {
                    let value_reg = decode_bx(word) as u8;
                    let atom_idx = payload as u16;
                    let atom = self.funcs[cur]
                        .chunk_atoms
                        .get(usize::from(atom_idx))
                        .copied()
                        .unwrap_or(Atom::INVALID);
                    let (skip, fallback) = self.with_set_fallback(atom, value_reg)?;
                    let sub = set_sub(span, atom_idx, &mut pending_ref, lvalue_spans);
                    let custom = with_custom(sub, source, skip, value_reg, atom_idx);
                    self.funcs[cur].code[pc] = custom[0];
                    self.funcs[cur].code[pc + 1] = custom[1];
                    if !fallback.is_empty() {
                        self.insert_cur_words(pc + 2, &fallback, span);
                        end += fallback.len();
                    }
                    pc += 2 + fallback.len();
                    continue;
                }
                if subop == ExtOp::TypeOfGlobal as u8 {
                    let dst = decode_bx(word) as u8;
                    let atom_idx = payload as u16;
                    let atom = self.funcs[cur]
                        .chunk_atoms
                        .get(usize::from(atom_idx))
                        .copied()
                        .unwrap_or(Atom::INVALID);
                    let (skip, fallback) = self.with_typeof_fallback(atom, dst)?;
                    let custom = with_custom(WITH_TYPEOF, source, skip, dst, atom_idx);
                    self.funcs[cur].code[pc] = custom[0];
                    self.funcs[cur].code[pc + 1] = custom[1];
                    if !fallback.is_empty() {
                        self.insert_cur_words(pc + 2, &fallback, span);
                        end += fallback.len();
                    }
                    pc += 2 + fallback.len();
                    continue;
                }
                if subop == ExtOp::NewClosure as u8 && (payload >> 24) as u8 != WITH_CLOSURE_MAGIC {
                    let next = (payload & 0x00FF_FFFF)
                        | (u32::from(source) << 16)
                        | (u32::from(WITH_CLOSURE_MAGIC) << 24);
                    self.funcs[cur].code[pc + 1] = next;
                }
                pc += 2;
                continue;
            }
            pc += op_width(op);
        }
        Ok(())
    }

    fn rewrite_new_chunks(
        &mut self,
        before: usize,
        lvalue_spans: &[(u32, u32)],
    ) -> Result<(), JsError> {
        let total = self.chunks.len();
        for index in before + 1..=total {
            let Some(raw) = core::num::NonZeroU32::new(index as u32) else {
                continue;
            };
            self.rewrite_chunk_with(ChunkId::new(raw), lvalue_spans)?;
        }
        Ok(())
    }

    fn rewrite_chunk_with(
        &mut self,
        id: ChunkId,
        lvalue_spans: &[(u32, u32)],
    ) -> Result<(), JsError> {
        let fast_regs = self.chunks.fast_regs(id);
        let fallbacks = self
            .with_chunk_fallbacks
            .get(&id)
            .cloned()
            .unwrap_or_default();
        let Some(body) = self
            .chunks
            .get_mut(id)
            .and_then(|chunk| chunk.as_resident_mut())
        else {
            return Ok(());
        };
        let old_code = body.code.clone();
        let old_spans = body.spans.clone();
        let old_len = old_code.len();
        let mut new_code = Vec::with_capacity(old_len + 8);
        let mut new_spans = Vec::with_capacity(old_len + 8);
        let mut map = vec![0u32; old_len + 1];
        let mut jumps: Vec<(usize, i64)> = Vec::new();
        let plan = capture_plan(&old_code, &old_spans, 0, old_len, lvalue_spans);
        let mut capture_idx = 0usize;
        let mut pending_this: Option<usize> = None;
        let mut pending_ref: Option<u16> = None;
        let mut bumped = false;
        let mut i = 0usize;
        while i < old_len {
            let new_pc = new_code.len();
            map[i] = new_pc as u32;
            let span = old_spans.get(i).copied().unwrap_or_default();
            while capture_idx < plan.len() && plan[capture_idx].0 == i {
                let atom_idx = plan[capture_idx].1;
                let header = closure_header();
                let payload = u32::from(atom_idx) | (u32::from(WITH_CAPTURE) << 24);
                new_code.push(header);
                new_spans.push(span);
                new_code.push(payload);
                new_spans.push(span);
                capture_idx += 1;
            }
            if pending_this == Some(i) {
                let dst = decode_a(old_code[i]);
                let header = closure_header();
                let payload = (u32::from(dst) << 16) | (u32::from(WITH_THIS) << 24);
                new_code.push(header);
                new_spans.push(span);
                new_code.push(payload);
                new_spans.push(span);
                pending_this = None;
                i += 1;
                continue;
            }
            let word = old_code[i];
            let op = decode_op(word);
            if op == Opcode::GetGlobalIc {
                let dst = decode_a(word);
                let atom_idx = decode_bx(word);
                let is_delete =
                    i + 1 < old_len && is_delete_follow(span, &old_code, &old_spans, i + 1);
                let is_lvalue = !is_delete && lvalue_spans.contains(&(span.start, span.end));
                if is_lvalue {
                    pending_ref = Some(atom_idx);
                }
                let sub = if is_delete {
                    WITH_DELETE
                } else if is_lvalue {
                    WITH_GET_REF
                } else {
                    WITH_GET
                };
                let atom = body
                    .atoms
                    .get(usize::from(atom_idx))
                    .copied()
                    .unwrap_or(Atom::INVALID);
                let resolved = fallbacks.get(&atom).copied().unwrap_or(Resolved::Global);
                let (skip, fallback) = if is_delete {
                    (0, Vec::new())
                } else {
                    read_fallback_words(resolved, dst)
                };
                let custom = with_custom(sub, WITH_SRC_CLOSURE, skip, dst, atom_idx);
                new_code.push(custom[0]);
                new_spans.push(span);
                new_code.push(custom[1]);
                new_spans.push(span);
                push_fallback_words(&mut new_code, &mut new_spans, &fallback, span);
                if !is_delete {
                    bumped = true;
                    if is_undefined_receiver(&old_code, i + 1, dst) {
                        pending_this = Some(i + 1);
                    }
                }
                i += 1;
                continue;
            }
            if op == Opcode::Ext {
                let subop = decode_a(word);
                let payload = old_code.get(i + 1).copied().unwrap_or(0);
                if subop == ExtOp::SetGlobalIc as u8 {
                    let value_reg = decode_bx(word) as u8;
                    let atom_idx = payload as u16;
                    let atom = body
                        .atoms
                        .get(usize::from(atom_idx))
                        .copied()
                        .unwrap_or(Atom::INVALID);
                    let resolved = fallbacks.get(&atom).copied().unwrap_or(Resolved::Global);
                    let (skip, fallback) = set_fallback_words(resolved, value_reg);
                    let sub = set_sub(span, atom_idx, &mut pending_ref, lvalue_spans);
                    let custom = with_custom(sub, WITH_SRC_CLOSURE, skip, value_reg, atom_idx);
                    new_code.push(custom[0]);
                    new_spans.push(span);
                    new_code.push(custom[1]);
                    new_spans.push(old_spans.get(i + 1).copied().unwrap_or(span));
                    push_fallback_words(&mut new_code, &mut new_spans, &fallback, span);
                    map[i + 1] = new_pc as u32;
                    bumped = true;
                    i += 2;
                    continue;
                }
                if subop == ExtOp::TypeOfGlobal as u8 {
                    let dst = decode_bx(word) as u8;
                    let atom_idx = payload as u16;
                    let atom = body
                        .atoms
                        .get(usize::from(atom_idx))
                        .copied()
                        .unwrap_or(Atom::INVALID);
                    let resolved = fallbacks.get(&atom).copied().unwrap_or(Resolved::Global);
                    let (skip, fallback) = typeof_fallback_words(resolved, dst);
                    let custom = with_custom(WITH_TYPEOF, WITH_SRC_CLOSURE, skip, dst, atom_idx);
                    new_code.push(custom[0]);
                    new_spans.push(span);
                    new_code.push(custom[1]);
                    new_spans.push(old_spans.get(i + 1).copied().unwrap_or(span));
                    push_fallback_words(&mut new_code, &mut new_spans, &fallback, span);
                    map[i + 1] = new_pc as u32;
                    bumped = true;
                    i += 2;
                    continue;
                }
                if subop == ExtOp::NewClosure as u8 {
                    let output = if (payload >> 24) as u8 == WITH_CLOSURE_MAGIC {
                        payload
                    } else {
                        (payload & 0x00FF_FFFF)
                            | (u32::from(WITH_SRC_CLOSURE) << 16)
                            | (u32::from(WITH_CLOSURE_MAGIC) << 24)
                    };
                    new_code.push(word);
                    new_spans.push(span);
                    new_code.push(output);
                    new_spans.push(old_spans.get(i + 1).copied().unwrap_or(span));
                    map[i + 1] = new_pc as u32;
                    i += 2;
                    continue;
                }
            }
            let width = op_width(op);
            let target = match op {
                Opcode::Jmp => Some(i as i64 + 1 + i64::from(decode_sjx(word))),
                Opcode::JmpIfFalse | Opcode::JmpIfTrue => {
                    Some(i as i64 + 1 + i64::from(decode_sbx(word)))
                }
                Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
                    Some(i as i64 + 1 + i64::from(decode_imm8(word)))
                }
                Opcode::LtJmpFalseImm
                | Opcode::LeJmpFalseImm
                | Opcode::EqJmpFalseImm
                | Opcode::AddIntImmJmp
                | Opcode::UpdateNumericJmp => Some(i as i64 + 2 + sign_extend_24(old_code[i + 1])),
                Opcode::Ext => {
                    let sub = decode_a(word);
                    if sub == ExtOp::IterNext as u8
                        || sub == ExtOp::ForInNext as u8
                        || sub == ExtOp::JmpIfNullish as u8
                        || sub == ExtOp::JmpIfNotNullish as u8
                    {
                        Some(i as i64 + 2 + sign_extend_24(old_code[i + 1]))
                    } else {
                        None
                    }
                }
                _ => None,
            };
            for offset in 0..width {
                if i + offset < old_len {
                    new_code.push(old_code[i + offset]);
                    new_spans.push(old_spans.get(i + offset).copied().unwrap_or(span));
                    map[i + offset] = new_pc as u32;
                }
            }
            if let Some(old_target) = target {
                jumps.push((new_pc, old_target));
            }
            i += width;
        }
        map[old_len] = new_code.len() as u32;
        for (new_pc, old_target) in jumps {
            let target = map
                .get(old_target as usize)
                .copied()
                .unwrap_or(new_code.len() as u32) as i64;
            let header = new_code[new_pc];
            match decode_op(header) {
                Opcode::Jmp => {
                    let delta = target - (new_pc as i64 + 1);
                    new_code[new_pc] = encode_sjx(Opcode::Jmp, delta as i32);
                }
                Opcode::JmpIfFalse | Opcode::JmpIfTrue => {
                    let delta = target - (new_pc as i64 + 1);
                    new_code[new_pc] =
                        encode_abx(decode_op(header), decode_a(header), delta as i16 as u16);
                }
                Opcode::LtJmpFalse | Opcode::LeJmpFalse | Opcode::EqJmpFalse => {
                    let delta = target - (new_pc as i64 + 1);
                    new_code[new_pc] = encode_abci(
                        decode_op(header),
                        decode_a(header),
                        decode_b(header),
                        delta as i8,
                    );
                }
                Opcode::Ext
                | Opcode::LtJmpFalseImm
                | Opcode::LeJmpFalseImm
                | Opcode::EqJmpFalseImm
                | Opcode::AddIntImmJmp
                | Opcode::UpdateNumericJmp => {
                    let delta = (target - (new_pc as i64 + 2)) as i32;
                    if new_pc + 1 < new_code.len() {
                        new_code[new_pc + 1] =
                            (new_code[new_pc + 1] & 0xFF00_0000) | ((delta as u32) & 0x00FF_FFFF);
                    }
                }
                _ => {}
            }
        }
        for handler in &mut body.handlers {
            handler.try_start = map
                .get(handler.try_start as usize)
                .copied()
                .unwrap_or(handler.try_start);
            handler.try_end = map
                .get(handler.try_end as usize)
                .copied()
                .unwrap_or(handler.try_end);
            handler.handler_pc = map
                .get(handler.handler_pc as usize)
                .copied()
                .unwrap_or(handler.handler_pc);
        }
        if bumped {
            let fast = fast_regs.unwrap_or(body.max_regs);
            body.max_regs = align_with_scratch(body.max_regs, fast)?;
        }
        body.code = new_code;
        body.spans = new_spans;
        Ok(())
    }
}

/// Pads `max_regs` so runtime `aux_regs` (`max_regs - 3` as `u8`) lands at `fast`.
fn align_with_scratch(current: u16, fast: u16) -> Result<u16, JsError> {
    let target = fast.checked_add(3).filter(|&value| value <= MAX_LOCAL_REG);
    let Some(target) = target else {
        return Err(JsError::new(
            crate::error::ErrorKind::InternalError,
            "with scratch registers exhausted",
        ));
    };
    let needed = current.max(target);
    let rem = needed & 0xFF;
    let delta = if rem == target {
        0
    } else if target > rem {
        target - rem
    } else {
        256 - rem + target
    };
    needed.checked_add(delta).ok_or_else(|| {
        JsError::new(
            crate::error::ErrorKind::InternalError,
            "with scratch register padding overflow",
        )
    })
}
