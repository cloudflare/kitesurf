// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Array, object, and `new` expression emission.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::error::Span;

use super::expr::Ev;
use super::lexer::{P, Tk};
use super::{R, SinglePass};

impl SinglePass<'_> {
    pub(super) fn parse_new(&mut self, span: Span) -> R<Ev> {
        self.expect_kw(super::lexer::Kw::New)?;
        let callee = self.parse_primary()?;
        let callee = self.parse_postfix(callee, false)?;
        let has_args = self.at_p(P::LParen);
        let base = self.reuse_dst_window()?;
        self.load_to(callee, base, span)?;
        if has_args {
            let before = self.ctx().temp_live;
            let argc = self.parse_args_window(base)?;
            if self.ctx().temp_live - before != u16::from(argc) {
                return Err(());
            }
            let end = Span::new(span.start, self.cur.end);
            self.emit_abc(Opcode::Construct, base, argc, 0, end);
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
                let text = String::from_utf16_lossy(&units);
                let atom = self.atoms.intern(&text);
                self.bump()?;
                Ok(atom)
            }
            Tk::Number(n) => {
                let atom = self.atoms.intern(&format!("{n}"));
                self.bump()?;
                Ok(atom)
            }
            _ => Err(()),
        }
    }

    pub(super) fn parse_object_literal(&mut self, span: Span) -> R<Ev> {
        let count = self.count_object_keys();
        let class: u16 = if count == 0 {
            0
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
                let start = self.cur.start;
                let value = self.alloc_temp()?;
                self.parse_assignment_into(value)?;
                if self.is_closure_value(start) {
                    self.emit_key_name(value, key, prop_span)?;
                }
                let payload = res as u32 | ((key as u32) << 8) | ((value as u32) << 16);
                self.emit_ext(ExtOp::DefineComputedProp, 0, payload, prop_span);
            } else {
                let atom = self.parse_prop_key()?;
                if self.at_p(P::LParen) {
                    return Err(());
                }
                if self.at_p(P::Colon) {
                    self.bump()?;
                    let start = self.cur.start;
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
                        self.parse_assignment_into(value)?;
                        value
                    };
                    if self.atoms.resolve(atom) == Some("__proto__") {
                        let scratch = self.alloc_temp()?;
                        let payload = u32::from(res) | (u32::from(value) << 8);
                        self.emit_ext(ExtOp::SetProto, u16::from(scratch), payload, prop_span);
                    } else {
                        self.name_literal_value(start, value, atom, prop_span)?;
                        self.define_literal_data(res, atom, value, prop_span)?;
                    }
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

    // Only a value that is nothing but an anonymous function takes the key as its name,
    // so the last closure must span all of it. Parentheses around one widen its span.
    fn is_closure_value(&self, start: u32) -> bool {
        self.last_closure == Some((start, self.cur.start))
    }

    fn name_literal_value(&mut self, start: u32, value: u8, atom: Atom, span: Span) -> R<()> {
        if !self.is_closure_value(start) {
            return Ok(());
        }
        let mark = self.temp_mark();
        let key = self.alloc_temp()?;
        self.emit_atom_key_const(atom, key, span)?;
        self.emit_key_name(value, key, span)?;
        self.free_temps(mark);
        Ok(())
    }

    fn emit_key_name(&mut self, value: u8, key: u8, span: Span) -> R<()> {
        let name = self.atoms.intern("name");
        let index = self.chunk_atom_idx(name)?;
        let payload = u32::from(value) | (u32::from(key) << 8) | (u32::from(index) << 16);
        self.emit_ext(ExtOp::DefineDataProp, DEFINE_KEY_NAME, payload, span);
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
