// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Unary, left-hand-side, postfix, call, and primary expression parsing.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::emit::Compiler;
use crate::compiler::scope::{BindingKind, Resolved};
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::ast::*;

use super::expr::Ev;
use super::lexer::{Kw, P, Tk};
use super::operand_scan::Operand;
use super::ops::{CV, cv_str, fold_unary};
use super::{R, SinglePass};

impl SinglePass<'_> {
    /// Returns the value and whether it is an unparenthesized unary expression, which cannot
    /// be the left operand of `**`.
    pub(super) fn parse_unary(&mut self) -> R<(Ev, bool)> {
        self.enter_depth()?;
        let result = self.parse_unary_inner();
        self.leave_depth();
        result
    }

    fn parse_unary_inner(&mut self) -> R<(Ev, bool)> {
        match self.cur.kind {
            Tk::Punct(p @ (P::Not | P::Minus | P::Plus | P::Tilde)) => {
                let span = self.cur_span();
                self.bump()?;
                let (arg, _) = self.parse_unary()?;
                if let Ev::Const(cv) = &arg
                    && let Some(folded) = fold_unary(p, cv)
                {
                    return Ok((Ev::Const(folded), true));
                }
                let reg = self.value_reg(arg, span)?;
                let res = match self.scratch_dst() {
                    Some(d) => d,
                    None => self.alloc_temp()?,
                };
                match p {
                    P::Not => self.emit_abx(Opcode::Not, res, u16::from(reg), span),
                    P::Minus => self.emit_abx(Opcode::Neg, res, u16::from(reg), span),
                    P::Plus => self.emit_ext(ExtOp::Pos, u16::from(res), u32::from(reg), span),
                    _ => self.emit_ext(ExtOp::BitNot, u16::from(res), u32::from(reg), span),
                }
                Ok((Ev::Temp(res), true))
            }
            Tk::Keyword(Kw::Typeof) => {
                let span = self.cur_span();
                self.bump()?;
                if matches!(self.cur.kind, Tk::Punct(P::LParen)) {
                    return Err(());
                }
                let (arg, _) = self.parse_unary()?;
                if let Ev::Const(cv) = &arg {
                    let text = match cv {
                        CV::Num(_) => "number",
                        CV::Bool(_) => "boolean",
                        CV::Null => "object",
                        CV::Undef => "undefined",
                        CV::Str(_) => "string",
                    };
                    return Ok((Ev::Const(cv_str(text)), true));
                }
                if let Ev::Global(atom) = arg {
                    let idx = self.chunk_atom_idx(atom)?;
                    let res = match self.scratch_dst() {
                        Some(d) => d,
                        None => self.alloc_temp()?,
                    };
                    self.emit_ext(ExtOp::TypeOfGlobal, u16::from(res), u32::from(idx), span);
                    return Ok((Ev::Temp(res), true));
                }
                let reg = self.value_reg(arg, span)?;
                let res = match self.scratch_dst() {
                    Some(d) => d,
                    None => self.alloc_temp()?,
                };
                self.emit_ext(ExtOp::TypeOf, u16::from(res), u32::from(reg), span);
                Ok((Ev::Temp(res), true))
            }
            Tk::Keyword(Kw::Void) => {
                let span = self.cur_span();
                self.bump()?;
                let (arg, _) = self.parse_unary()?;
                self.finish(arg, None, span)?;
                Ok((Ev::Const(CV::Undef), true))
            }
            Tk::Punct(p @ (P::PlusPlus | P::MinusMinus)) => {
                let span = self.cur_span();
                self.bump()?;
                let target = self.parse_lhs_chain()?;
                Ok((
                    self.emit_update(target, p == P::PlusPlus, true, span)?,
                    false,
                ))
            }
            Tk::Keyword(Kw::Delete) => Err(()),
            _ => {
                let ev = self.parse_lhs_chain()?;
                if matches!(self.cur.kind, Tk::Punct(P::PlusPlus | P::MinusMinus))
                    && !self.cur.line_before
                {
                    let span = self.cur_span();
                    let inc = matches!(self.cur.kind, Tk::Punct(P::PlusPlus));
                    self.bump()?;
                    return Ok((self.emit_update(ev, inc, false, span)?, false));
                }
                Ok((ev, false))
            }
        }
    }

    #[inline]
    fn parse_lhs_chain(&mut self) -> R<Ev> {
        let start = self.cur.start;
        let ev = self.parse_primary()?;
        self.parse_postfix(ev, true, start)
    }

    /// Parses what follows the operand `ev`, whose text begins at `start`.
    pub(super) fn parse_postfix(&mut self, mut ev: Ev, allow_calls: bool, start: u32) -> R<Ev> {
        loop {
            match self.cur.kind {
                Tk::Punct(P::Dot) => {
                    let span = Span::new(start, self.last_end);
                    self.bump()?;
                    let atom = self.member_name()?;
                    let obj = self.object_reg(ev, span)?;
                    let slot = self.ic_slot(atom);
                    let span = Span::new(start, self.last_end);
                    ev = Ev::Prop {
                        obj,
                        slot,
                        atom,
                        span,
                    };
                }
                Tk::Punct(P::LBracket) => {
                    let span = Span::new(start, self.last_end);
                    self.bump()?;
                    let captured = matches!(ev, Ev::Local { captured: true, .. });
                    let mut obj = self.object_reg(ev, span)?;
                    if !self.is_temp(obj) && self.next_may_change(obj, captured, Operand::Index) {
                        let tmp = self.alloc_temp()?;
                        self.emit_mov(tmp, obj, span);
                        obj = tmp;
                    }
                    let key = self.parse_index_key()?;
                    self.expect_p(P::RBracket)?;
                    let span = Span::new(start, self.last_end);
                    ev = Ev::Elem { obj, key, span };
                }
                Tk::Punct(P::LParen) if allow_calls => {
                    let span = Span::new(start, self.last_end);
                    ev = self.emit_call(ev, span)?;
                }
                Tk::Punct(P::QuestionDot) => return Err(()),
                _ => return Ok(ev),
            }
        }
    }

    fn member_name(&mut self) -> R<Atom> {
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
            _ => Err(()),
        }
    }

    fn is_temp(&self, reg: u8) -> bool {
        u16::from(reg) >= self.ctx().locals_next
    }

    fn object_reg(&mut self, ev: Ev, span: Span) -> R<u8> {
        self.value_reg(ev, span)
    }

    fn parse_index_key(&mut self) -> R<u8> {
        let direct = match self.cur.kind {
            Tk::Ident(_) | Tk::Keyword(Kw::This) => {
                let next = self.peek()?;
                matches!(next.kind, Tk::Punct(P::RBracket))
            }
            _ => false,
        };
        if direct {
            let ev = self.parse_primary()?;
            return self.value_reg(ev, self.cur_span());
        }
        let key = self.alloc_temp()?;
        self.parse_value_into(key)?;
        Ok(key)
    }

    pub(super) fn parse_args_window(&mut self, _start: u8) -> R<u8> {
        let mut argc = 0u8;
        self.expect_p(P::LParen)?;
        if self.at_p(P::RParen) {
            self.bump()?;
            return Ok(argc);
        }
        loop {
            if self.at_p(P::Ellipsis) {
                return Err(());
            }
            let arg = self.alloc_temp()?;
            self.parse_assignment_into(arg)?;
            argc = argc.checked_add(1).ok_or(())?;
            if self.eat_p(P::Comma)? {
                if self.at_p(P::RParen) {
                    break;
                }
                continue;
            }
            break;
        }
        self.expect_p(P::RParen)?;
        Ok(argc)
    }

    /// Removes the method read at `load` when the arguments after it only copy values or make
    /// functions. The call can then read the method itself, because nothing can replace it.
    fn drop_method_load(&mut self, load: usize) -> bool {
        let f = self.ctx_mut();
        let mut pc = load + 1;
        while let Some(&word) = f.code.get(pc) {
            pc += match decode_op(word) {
                Opcode::Mov
                | Opcode::LoadConst
                | Opcode::LoadSmi
                | Opcode::LoadPrim
                | Opcode::GetUpval => 1,
                Opcode::Ext if decode_a(word) == ExtOp::NewClosure as u8 => 2,
                _ => return false,
            };
        }
        f.code.remove(load);
        f.spans.remove(load);
        true
    }

    /// Calls `callee`, whose text is at `span`.
    pub(super) fn emit_call(&mut self, callee: Ev, span: Span) -> R<Ev> {
        match callee {
            Ev::Prop {
                obj,
                slot,
                atom,
                span: pspan,
            } => {
                let base = self.reuse_dst_window()?;
                let recv = self.alloc_temp()?;
                self.emit_mov(recv, obj, pspan);
                if slot.is_none() {
                    let mark = self.temp_mark();
                    let key = self.alloc_temp()?;
                    self.emit_atom_key_const(atom, key, pspan)?;
                    self.emit_abc(Opcode::GetElem, base, recv, key, pspan);
                    self.free_temps(mark);
                }
                let load = self.ctx().code.len();
                if let Some(slot) = slot {
                    self.emit_abc(Opcode::GetPropIc, base, recv, slot, pspan);
                }
                let argc = self.parse_args_window(recv)?;
                if let Some(slot) = slot
                    && self.drop_method_load(load)
                {
                    self.emit_abc(Opcode::CallMethodIc, base, argc, slot, span);
                } else {
                    self.emit_abc(Opcode::Call, base, argc, 0, span);
                }
                Ok(Ev::Temp(base))
            }
            Ev::Elem {
                obj,
                key,
                span: espan,
            } => {
                let base = self.alloc_temp()?;
                let recv = self.alloc_temp()?;
                self.emit_mov(recv, obj, espan);
                self.emit_abc(Opcode::GetElem, base, recv, key, espan);
                let argc = self.parse_args_window(recv)?;
                self.emit_abc(Opcode::Call, base, argc, 0, span);
                Ok(Ev::Temp(base))
            }
            other => {
                let base = self.reuse_dst_window()?;
                let this = self.alloc_temp()?;
                self.load_to(other, base, span)?;
                self.emit_undefined(this, span);
                let argc = self.parse_args_window(this)?;
                self.emit_abc(Opcode::Call, base, argc, 0, span);
                Ok(Ev::Temp(base))
            }
        }
    }

    pub(super) fn parse_primary(&mut self) -> R<Ev> {
        self.enter_depth()?;
        let result = self.parse_primary_inner();
        self.leave_depth();
        result
    }

    fn parse_primary_inner(&mut self) -> R<Ev> {
        let span = self.cur_span();
        match self.cur.kind {
            Tk::Number(n) => {
                self.bump()?;
                Ok(Ev::Const(CV::Num(n)))
            }
            Tk::Str => {
                let tok = self.cur;
                let units = self.decode_string_token(tok)?;
                self.bump()?;
                Ok(Ev::Const(CV::Str(units.into_vec().into_boxed_slice())))
            }
            Tk::Punct(P::Slash | P::SlashAssign) => {
                self.relex_regex()?;
                let tok = self.cur;
                let Tk::Regex { flags, pattern_end } = tok.kind else {
                    return Err(());
                };
                let src = self.lex.src;
                let pattern = &src[(tok.start + 1) as usize..pattern_end as usize];
                let units: Vec<u16> = pattern.encode_utf16().collect();
                if crate::builtins::regexp_cache::validate_regexp(
                    &units,
                    crate::parser::ast::RegExpFlags(flags),
                )
                .is_err()
                {
                    return Err(());
                }
                self.bump()?;
                let res = match self.scratch_dst() {
                    Some(d) => d,
                    None => self.alloc_temp()?,
                };
                self.emit_regexp(res, pattern, flags, span)?;
                Ok(Ev::Temp(res))
            }
            Tk::Keyword(Kw::True) => {
                self.bump()?;
                Ok(Ev::Const(CV::Bool(true)))
            }
            Tk::Keyword(Kw::False) => {
                self.bump()?;
                Ok(Ev::Const(CV::Bool(false)))
            }
            Tk::Keyword(Kw::Null) => {
                self.bump()?;
                Ok(Ev::Const(CV::Null))
            }
            Tk::Keyword(Kw::This) => {
                self.bump()?;
                Ok(Ev::This)
            }
            Tk::Ident(atom) => {
                self.bump()?;
                self.identifier_ev(atom, span)
            }
            Tk::Keyword(Kw::New) => self.parse_new(span),
            Tk::Keyword(Kw::Function) => self.parse_function_expr(span),
            Tk::Punct(P::LBracket) => self.parse_array_literal(span),
            Tk::Punct(P::LBrace) => self.parse_object_literal(span),
            Tk::Punct(P::LParen) => {
                self.bump()?;
                if self.at_p(P::RParen) {
                    return Err(());
                }
                let inner = self.cur.start;
                let tmp = match self.scratch_dst() {
                    Some(d) => d,
                    None => self.alloc_temp()?,
                };
                self.parse_expr_to(Some(tmp))?;
                let wraps_closure = self.last_closure == Some((inner, self.cur.start));
                self.expect_p(P::RParen)?;
                if wraps_closure {
                    self.last_closure = Some((span.start, self.cur.start));
                }
                Ok(Ev::Temp(tmp))
            }
            _ => Err(()),
        }
    }

    pub(super) fn identifier_ev(&mut self, atom: Atom, span: Span) -> R<Ev> {
        if atom == self.atom_eval || atom == self.atom_arguments {
            return Err(());
        }
        match self.resolve_name_parts(atom, span.start)? {
            (Resolved::Local { reg, kind, .. }, captured, id) => {
                if let Some(cv) = self.const_values.get(&id) {
                    return Ok(Ev::Const(cv.clone()));
                }
                if matches!(kind, BindingKind::Const | BindingKind::FunctionName) {
                    return Ok(Ev::LocalValue(reg));
                }
                Ok(Ev::Local { reg, captured })
            }
            (Resolved::Upval { index, kind, .. }, _, id) => {
                if let Some(cv) = self.const_values.get(&id) {
                    return Ok(Ev::Const(cv.clone()));
                }
                if matches!(kind, BindingKind::Const | BindingKind::FunctionName) {
                    return Ok(Ev::Temp(self.value_reg(Ev::Upval(index), span)?));
                }
                Ok(Ev::Upval(index))
            }
            (Resolved::Global, _, _) => Ok(Ev::Global(atom)),
            (Resolved::WideLocal { .. } | Resolved::Dynamic { .. }, _, _) => Err(()),
        }
    }
}

impl<'a> Compiler<'a> {
    pub(crate) fn emit_template_ast(
        &mut self,
        dst: u8,
        parts: Range,
        span: Span,
    ) -> Result<(), JsError> {
        let count = parts.len;
        if count == 0 {
            return self.emit_string_units(dst, &[], span);
        }
        let used = usize::from(self.ctx().locals_next + self.ctx().temp_live);
        if !self.window_allowed(count as usize)
            || used + count as usize + 32 > usize::from(crate::compiler::emit::MAX_LOCAL_REG)
        {
            return self.emit_template(dst, parts, span);
        }
        let (arena, strings) = (self.arena, self.strings);
        let mark = self.temp_mark();
        let start = self.alloc_temps(count as u16, span)?;
        let items = arena.template_parts(parts);
        let last_effect = self.last_template_effect(items);
        for (index, part) in items.iter().enumerate() {
            let target = start + index as u8;
            match part {
                TemplatePart::Quasi(quasi) => {
                    let id = quasi.cooked.unwrap_or(quasi.raw);
                    self.emit_string_units(target, strings.units(id), span)?;
                }
                TemplatePart::Expr(expr) => {
                    self.compile_expr_to(*expr, target)?;
                    if last_effect.is_some_and(|last| index < last) && !self.is_primitive(*expr) {
                        self.emit_template_primitive(target, span);
                    }
                }
            }
        }
        let payload = u32::from(start) | (u32::from(count as u8) << 8);
        self.emit_ext(ExtOp::TemplateConcat, u16::from(dst), payload, span);
        self.free_temps(mark);
        Ok(())
    }

    pub(crate) fn emit_update_discard_maybe(
        &mut self,
        op: UpdateOp,
        arg: ExprId,
        span: Span,
    ) -> Result<bool, JsError> {
        if let Some(reg) = self.writable_local(arg)? {
            let imm = match op {
                UpdateOp::Increment => 1,
                UpdateOp::Decrement => -1,
            };
            self.emit_abci(Opcode::UpdateNumeric, reg, reg, imm, span);
            return Ok(true);
        }
        Ok(false)
    }
}
