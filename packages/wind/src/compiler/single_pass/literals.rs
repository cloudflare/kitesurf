// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Array, object, and `new` expression emission.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::error::Span;
use crate::parser::ast::MethodKind;
use crate::shape::PropertyFlags;

use super::expr::Ev;
use super::lexer::{P, Tk};
use super::{R, SinglePass};

impl SinglePass<'_> {
    pub(super) fn parse_new(&mut self, span: Span) -> R<Ev> {
        self.expect_kw(super::lexer::Kw::New)?;
        let start = self.cur.start;
        let callee = self.parse_primary()?;
        let callee = self.parse_postfix(callee, false, start)?;
        let span = Span::new(span.start, self.last_end);
        let has_args = self.at_p(P::LParen);
        let base = self.reuse_dst_window()?;
        self.load_to(callee, base, span)?;
        if has_args {
            let before = self.ctx().temp_live;
            let argc = self.parse_args_window(base)?;
            if self.ctx().temp_live - before != u16::from(argc) {
                return Err(());
            }
            self.emit_abc(Opcode::Construct, base, argc, 0, span);
        } else {
            self.emit_abc(Opcode::Construct, base, 0, 0, span);
        }
        Ok(Ev::Temp(base))
    }

    pub(super) fn parse_array_literal(&mut self, span: Span) -> R<Ev> {
        self.expect_p(P::LBracket)?;
        let start = self.ctx().locals_next + self.ctx().temp_live;
        let mut count = 0u16;
        while !self.at_p(P::RBracket) {
            if self.at_p(P::Ellipsis) {
                return Err(());
            }
            if self.at_p(P::Comma) {
                let reg = self.alloc_temp()?;
                self.emit_load_prim(PrimKind::Empty, reg, self.cur_span());
                count += 1;
                self.bump()?;
                continue;
            }
            let reg = self.alloc_temp()?;
            // An earlier element may have allocated a hidden local, which leaves a gap.
            if u16::from(reg) != start + count {
                return Err(());
            }
            self.parse_assignment_into(reg)?;
            count += 1;
            if self.eat_p(P::Comma)? {
                continue;
            }
            break;
        }
        let end_span = self.expect_p(P::RBracket)?;
        if u32::from(start) > 255 {
            return Err(());
        }
        let res = match self.scratch_dst() {
            Some(d) => d,
            None => self.alloc_temp()?,
        };
        let payload = u32::from(start as u8) | (u32::from(count) << 8);
        self.emit_ext(
            ExtOp::NewArray,
            u16::from(res),
            payload,
            Span::new(span.start, end_span.end),
        );
        Ok(Ev::Temp(res))
    }

    fn count_object_keys(&self) -> usize {
        let bytes = self.lex.bytes;
        let mut i = self.cur.start as usize + 1;
        let mut depth = 0i32;
        let mut commas = 0usize;
        let mut nonempty = false;
        while let Some(&b) = bytes.get(i) {
            match b {
                b'{' | b'(' | b'[' => {
                    depth += 1;
                    nonempty = true;
                    i += 1;
                }
                b'}' if depth == 0 => break,
                b'}' | b')' | b']' => {
                    depth -= 1;
                    i += 1;
                }
                b',' if depth == 0 => {
                    commas += 1;
                    i += 1;
                }
                b' ' | b'\t' | b'\n' | b'\r' => i += 1,
                b'"' | b'\'' => {
                    nonempty = true;
                    let quote = b;
                    i += 1;
                    while let Some(&c) = bytes.get(i) {
                        if c == quote {
                            i += 1;
                            break;
                        }
                        i += if c == b'\\' { 2 } else { 1 };
                    }
                }
                _ => {
                    nonempty = true;
                    i += 1;
                }
            }
        }
        if !nonempty {
            0
        } else if bytes.get(i.saturating_sub(1)) == Some(&b',') {
            commas
        } else {
            commas + 1
        }
    }

    fn parse_prop_key(&mut self) -> R<Atom> {
        match self.cur.kind {
            Tk::Ident(atom) => {
                self.bump()?;
                Ok(atom)
            }
            Tk::Keyword(_) => {
                let text = &self.lex.src[self.cur.start as usize..self.cur.end as usize];
                let atom = self.atoms.intern(text);
                self.bump()?;
                Ok(atom)
            }
            Tk::Str => {
                let tok = self.cur;
                let units = self.decode_string_token(tok)?;
                let text = crate::names::from_units(&units);
                let atom = self.atoms.intern(&text);
                self.bump()?;
                Ok(atom)
            }
            Tk::Number(n) => {
                let text = crate::builtins::number_ops::number_to_string(n, 10);
                let atom = self.atoms.intern(&text);
                self.bump()?;
                Ok(atom)
            }
            _ => Err(()),
        }
    }

    pub(super) fn parse_object_literal(&mut self, span: Span) -> R<Ev> {
        let count = self.count_object_keys();
        // Code that starts with `{}` usually adds properties next, and without any room each
        // of those objects would need a second allocation.
        let class: u16 = if count == 0 {
            2
        } else if count <= 2 {
            1
        } else if count <= 4 {
            2
        } else {
            3
        };
        self.expect_p(P::LBrace)?;
        let res = match self.scratch_dst() {
            Some(d) => d,
            None => self.alloc_temp()?,
        };
        self.emit_abx(Opcode::NewObject, res, class << 14, span);
        let mut proto_seen = false;
        loop {
            if self.at_p(P::RBrace) {
                break;
            }
            if self.at_p(P::Ellipsis) {
                return Err(());
            }
            let prop_mark = self.temp_mark();
            let prop_span = self.cur_span();
            if self.at_p(P::LBracket) {
                self.bump()?;
                let key = self.alloc_temp()?;
                self.parse_assignment_into(key)?;
                self.expect_p(P::RBracket)?;
                self.expect_p(P::Colon)?;
                self.emit_ext(
                    ExtOp::ToPropertyKey,
                    u16::from(key),
                    u32::from(key),
                    prop_span,
                );
                let value = self.alloc_temp()?;
                let value_start = self.cur.start;
                self.parse_assignment_into(value)?;
                if self.last_closure == Some((value_start, self.cur.start)) {
                    self.apply_computed_member_name(value, key, MethodKind::Method, prop_span)?;
                    self.last_closure = None;
                    self.last_closure_chunk = None;
                }
                let payload = res as u32 | ((key as u32) << 8) | ((value as u32) << 16);
                self.emit_ext(ExtOp::DefineComputedProp, 0, payload, prop_span);
            } else {
                let shorthand = self.at_ident();
                let atom = self.parse_prop_key()?;
                if self.at_p(P::LParen) {
                    return Err(());
                }
                if self.at_p(P::Colon) {
                    self.bump()?;
                    let is_proto = self.atoms.resolve(atom) == Some("__proto__");
                    if is_proto && proto_seen {
                        return Err(());
                    }
                    proto_seen |= is_proto;
                    let simple = if matches!(
                        self.cur.kind,
                        Tk::Ident(_) | Tk::Keyword(super::lexer::Kw::This)
                    ) {
                        let next = self.peek()?;
                        matches!(next.kind, Tk::Punct(P::Comma | P::RBrace))
                    } else {
                        false
                    };
                    let value = if simple {
                        let ev = self.parse_primary()?;
                        self.value_reg(ev, prop_span)?
                    } else {
                        let value = self.alloc_temp()?;
                        let value_start = self.cur.start;
                        self.parse_assignment_into(value)?;
                        self.name_literal_closure(atom, is_proto, value_start)?;
                        value
                    };
                    if is_proto {
                        let scratch = self.alloc_temp()?;
                        let payload = u32::from(res) | (u32::from(value) << 8);
                        self.emit_ext(ExtOp::SetProto, u16::from(scratch), payload, prop_span);
                    } else {
                        self.define_literal_data(res, atom, value, prop_span)?;
                    }
                } else if !shorthand {
                    return Err(());
                } else {
                    let ev = self.identifier_ev(atom, prop_span)?;
                    let value = self.value_reg(ev, prop_span)?;
                    self.define_literal_data(res, atom, value, prop_span)?;
                }
            }
            self.free_temps(prop_mark);
            if self.eat_p(P::Comma)? {
                continue;
            }
            break;
        }
        self.expect_p(P::RBrace)?;
        Ok(Ev::Temp(res))
    }

    fn name_literal_closure(&mut self, atom: Atom, is_proto: bool, value_start: u32) -> R<()> {
        if is_proto
            || self.last_closure != Some((value_start, self.cur.start))
            || !self.name_last_closure(atom)
        {
            return Ok(());
        }
        self.last_closure = None;
        self.last_closure_chunk = None;
        Ok(())
    }

    fn apply_computed_member_name(
        &mut self,
        value_reg: u8,
        key_reg: u8,
        kind: MethodKind,
        span: Span,
    ) -> R<()> {
        let mark = self.temp_mark();
        let name_reg = self.alloc_temp()?;
        self.emit_key_name(key_reg, name_reg, kind, span)?;
        let key_atom = self.atoms.intern("name");
        let key_reg = self.alloc_temp()?;
        self.emit_atom_key_const(key_atom, key_reg, span)?;
        let attributes = DEFINE_OWN | PropertyFlags::CONFIGURABLE.0;
        let payload = u32::from(value_reg)
            | (u32::from(key_reg) << 8)
            | (u32::from(name_reg) << 16)
            | (u32::from(attributes) << 24);
        self.emit_ext(ExtOp::DefineComputedProp, 0, payload, span);
        self.free_temps(mark);
        Ok(())
    }

    fn emit_key_name(&mut self, key_reg: u8, dst: u8, kind: MethodKind, span: Span) -> R<()> {
        let mark = self.temp_mark();
        let type_str = self.alloc_temp()?;
        let sym_atom = self.atoms.intern("symbol");
        let sym_str = self.alloc_temp()?;
        let cmp = self.alloc_temp()?;
        self.emit_ext(ExtOp::TypeOf, type_str as u16, key_reg as u32, span);
        self.emit_atom_key_const(sym_atom, sym_str, span)?;
        self.emit_abc(Opcode::StrictEq, cmp, type_str, sym_str, span);
        let non_symbol = self.new_label();
        let end = self.new_label();
        self.emit_jmp_if_false_label(cmp, non_symbol, span);
        let open_atom = self.atoms.intern("[");
        let open = self.alloc_temp()?;
        self.emit_atom_key_const(open_atom, open, span)?;
        let empty_atom = self.atoms.intern("");
        let empty = self.alloc_temp()?;
        self.emit_atom_key_const(empty_atom, empty, span)?;
        let close_atom = self.atoms.intern("]");
        let close = self.alloc_temp()?;
        self.emit_atom_key_const(close_atom, close, span)?;
        let desc_atom = self.atoms.intern("description");
        let desc_key = self.alloc_temp()?;
        self.emit_atom_key_const(desc_atom, desc_key, span)?;
        let desc = self.alloc_temp()?;
        self.emit_abc(Opcode::GetElem, desc, key_reg, desc_key, span);
        let undef = self.alloc_temp()?;
        self.emit_undefined(undef, span);
        self.emit_abc(Opcode::StrictEq, cmp, desc, undef, span);
        let no_desc = self.new_label();
        let join = self.new_label();
        self.emit_jmp_if_true_label(cmp, no_desc, span);
        let bracket = self.alloc_temp()?;
        self.emit_abc(Opcode::Add, bracket, open, desc, span);
        self.emit_abc(Opcode::Add, dst, bracket, close, span);
        self.emit_jmp_label(join, span);
        self.bind_label(no_desc);
        self.emit_mov(dst, empty, span);
        self.bind_label(join);
        self.emit_jmp_label(end, span);
        self.bind_label(non_symbol);
        self.emit_mov(dst, key_reg, span);
        self.bind_label(end);
        if kind == MethodKind::Get || kind == MethodKind::Set {
            let prefix = if kind == MethodKind::Get {
                "get "
            } else {
                "set "
            };
            let prefix_atom = self.atoms.intern(prefix);
            let prefix_reg = self.alloc_temp()?;
            self.emit_atom_key_const(prefix_atom, prefix_reg, span)?;
            let out = self.alloc_temp()?;
            self.emit_abc(Opcode::Add, out, prefix_reg, dst, span);
            self.emit_mov(dst, out, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn define_literal_data(&mut self, obj: u8, atom: Atom, value: u8, span: Span) -> R<()> {
        if let Some(slot) = self.ctx_mut().literal_ic_slot(atom) {
            self.emit_abc(Opcode::DefinePropIc, obj, value, slot, span);
            return Ok(());
        }
        let idx = self.chunk_atom_idx(atom)?;
        let payload = u32::from(obj) | (u32::from(value) << 8) | (u32::from(idx) << 16);
        self.emit_ext(ExtOp::DefineDataProp, 0, payload, span);
        Ok(())
    }
}
