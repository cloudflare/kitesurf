// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Statement and control-flow parsing with direct bytecode emission.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::scope::BindingKind;
use crate::error::Span;

use super::lexer::{Kw, Lexer, P, Tk, Token};
use super::{R, SinglePass};

impl<'a> SinglePass<'a> {
    pub(super) fn is_root_frame(&self) -> bool {
        self.ctx().parent.is_none()
    }

    fn scope_captured(&self, func_idx: usize, scope_idx: usize) -> bool {
        self.funcs
            .get(func_idx)
            .and_then(|f| f.scopes.get(scope_idx))
            .is_some_and(|frame| frame.bindings.iter().any(|b| b.captured))
    }

    pub(super) fn push_break_target(&mut self, brk: usize, cont: usize) {
        let depth = self.ctx().scopes.len();
        let f = self.ctx_mut();
        f.break_stack.push((None, brk, cont));
        f.break_depths.push(depth);
    }

    pub(super) fn pop_break_target(&mut self) {
        let f = self.ctx_mut();
        f.break_stack.pop();
        f.break_depths.pop();
    }

    /// Closes the scopes that a jump to `break_stack[target]` leaves, because it skips the ends
    /// of their blocks. The functions of all iterations would share one variable otherwise.
    fn close_exited_scopes(&mut self, target: usize, span: Span) {
        let depth = self.ctx().break_depths[target];
        let func = self.cur_func;
        let mut exited = depth..self.ctx().scopes.len();
        let Some(outermost) = exited.find(|&scope| self.scope_captured(func, scope)) else {
            return;
        };
        let start = self.ctx().scopes[outermost].start_reg;
        self.emit_ext(ExtOp::CloseUpvals, u16::from(start), 0, span);
    }

    pub(super) fn expect_semicolon(&mut self) -> R<()> {
        if self.at_p(P::Semicolon) {
            self.bump()?;
            return Ok(());
        }
        if self.at_p(P::RBrace) || self.at_eof() || self.cur.line_before {
            return Ok(());
        }
        Err(())
    }

    /// Whether the statement ends behind the current token. A line break is not enough when the
    /// next line goes on with an operator, a call or a property.
    pub(super) fn next_ends_statement(&mut self) -> R<bool> {
        let next = self.peek()?;
        Ok(match next.kind {
            Tk::Eof | Tk::Punct(P::Semicolon | P::RBrace) => true,
            Tk::Keyword(Kw::In | Kw::Instanceof) => false,
            Tk::Ident(_) | Tk::Keyword(_) | Tk::Number(_) | Tk::Str => next.line_before,
            Tk::Punct(P::PlusPlus | P::MinusMinus) => next.line_before,
            _ => false,
        })
    }

    pub(super) fn is_expr_stmt_start(&self) -> bool {
        match self.cur.kind {
            Tk::Number(_)
            | Tk::Str
            | Tk::Ident(_)
            | Tk::Punct(
                P::LParen
                | P::LBracket
                | P::Not
                | P::Tilde
                | P::Plus
                | P::Minus
                | P::PlusPlus
                | P::MinusMinus
                | P::Slash
                | P::SlashAssign,
            ) => true,
            Tk::Keyword(kw) => matches!(
                kw,
                Kw::True
                    | Kw::False
                    | Kw::Null
                    | Kw::This
                    | Kw::New
                    | Kw::Typeof
                    | Kw::Void
                    | Kw::Delete
            ),
            _ => false,
        }
    }

    /// Parses the body of an `if` or a loop, which may not run after the code before it.
    /// Returns whether it always leaves the function.
    fn parse_statement(&mut self) -> R<bool> {
        let outer = self.open_completion_list();
        let terminated = self.parse_statement_in(false)?;
        self.close_completion_list(outer);
        Ok(terminated)
    }

    /// Parses one statement of a statement list.
    pub(super) fn parse_list_statement(&mut self) -> R<bool> {
        self.parse_statement_in(true)
    }

    fn parse_statement_in(&mut self, in_list: bool) -> R<bool> {
        self.enter_depth()?;
        let result = self.parse_statement_in_body(in_list);
        self.leave_depth();
        result
    }

    fn parse_statement_in_body(&mut self, in_list: bool) -> R<bool> {
        self.reset_completion();
        match self.cur.kind {
            Tk::Punct(P::LBrace) => return self.parse_block(),
            Tk::Punct(P::Semicolon) => {
                self.bump()?;
            }
            // A lone function here is an Annex B extension that binds its name only when the
            // branch runs, and the others are errors. Neither can be hoisted.
            Tk::Keyword(Kw::Let | Kw::Const | Kw::Function) if !in_list => {
                return Err(());
            }
            Tk::Keyword(Kw::Var | Kw::Let | Kw::Const) => {
                self.parse_var_decl_no_semi(in_list)?;
                self.expect_semicolon()?;
            }
            Tk::Keyword(Kw::Function) => self.parse_function_decl()?,
            Tk::Keyword(Kw::Class) => return Err(()),
            Tk::Keyword(Kw::If) => return self.parse_if(),
            Tk::Keyword(Kw::While) => self.parse_while()?,
            Tk::Keyword(Kw::Do) => self.parse_do_while()?,
            Tk::Keyword(Kw::For) => self.parse_for(in_list)?,
            Tk::Keyword(Kw::Switch) => self.parse_switch()?,
            Tk::Keyword(Kw::Return) => {
                self.parse_return()?;
                return Ok(true);
            }
            Tk::Keyword(Kw::Throw) => {
                self.parse_throw()?;
                return Ok(true);
            }
            Tk::Keyword(Kw::Break | Kw::Continue) => self.parse_break_continue()?,
            _ => {
                if !self.is_expr_stmt_start() {
                    return Err(());
                }
                self.parse_expr_statement()?;
                self.expect_semicolon()?;
            }
        }
        Ok(false)
    }

    fn parse_block(&mut self) -> R<bool> {
        let open = self.expect_p(P::LBrace)?;
        let start_reg = self.ctx().locals_next as u8;
        let func_idx = self.cur_func;
        let scope_idx = self.enter_scope(start_reg);
        let mut terminated = false;
        let mut any = false;
        while !self.at_p(P::RBrace) {
            if self.at_eof() {
                return Err(());
            }
            terminated = self.parse_list_statement()?;
            any = true;
        }
        let close = self.expect_p(P::RBrace)?;
        if self.scope_captured(func_idx, scope_idx) {
            self.emit_ext(
                ExtOp::CloseUpvals,
                u16::from(start_reg),
                0,
                Span::new(open.start, close.end),
            );
        }
        self.exit_scope();
        Ok(any && terminated)
    }

    fn parse_var_decl_no_semi(&mut self, in_list: bool) -> R<()> {
        let kind = match self.cur.kind {
            Tk::Keyword(Kw::Var) => 0,
            Tk::Keyword(Kw::Let) => 1,
            Tk::Keyword(Kw::Const) => 2,
            _ => return Err(()),
        };
        self.bump()?;
        loop {
            let (atom, span) = self.expect_ident()?;
            if atom == self.atom_this || atom == self.atom_arguments {
                return Err(());
            }
            if kind == 0 {
                self.parse_var_binding(atom, span, in_list)?;
            } else {
                self.parse_lexical_binding(kind, atom, span)?;
            }
            if !self.eat_p(P::Comma)? {
                return Ok(());
            }
        }
    }

    fn parse_lexical_binding(&mut self, kind: u8, atom: Atom, span: Span) -> R<()> {
        let func_idx = self.cur_func;
        let scope_idx = self.funcs[func_idx].scopes.len() - 1;
        if self.funcs[func_idx].scopes[scope_idx].find(atom).is_some() {
            return Err(());
        }
        let binding_kind = if kind == 2 {
            BindingKind::Const
        } else {
            BindingKind::Let
        };
        let global = self.is_script_top();
        let reg = if global {
            0
        } else {
            self.alloc_hidden_local()?
        };
        let const_id = self.bind_new_binding(
            func_idx,
            scope_idx,
            atom,
            binding_kind,
            reg,
            u32::MAX,
            false,
            global,
        )?;
        if global {
            self.hoist_lexical(atom, kind == 2, span)?;
        }
        let local_reg = (!global).then_some(reg);
        if self.at_p(P::Assign) {
            self.bump()?;
            self.parse_decl_init(kind, local_reg, !global, const_id, atom, span)?;
        } else if kind == 2 {
            return Err(());
        } else if let Some(reg) = local_reg {
            self.emit_undefined(reg, span);
        } else {
            let mark = self.temp_mark();
            let tmp = self.alloc_temp()?;
            self.emit_undefined(tmp, span);
            self.store_ident_value(atom, tmp, span)?;
            self.free_temps(mark);
        }
        self.set_binding_init_pos(atom, self.cur.start);
        Ok(())
    }

    pub(super) fn parse_decl_init(
        &mut self,
        kind: u8,
        local_reg: Option<u8>,
        fresh_local: bool,
        const_id: u32,
        atom: Atom,
        span: Span,
    ) -> R<()> {
        self.infer_name = Some(atom);
        let Some(reg) = local_reg else {
            let mark = self.temp_mark();
            let tmp = self.alloc_temp()?;
            self.parse_assignment_into(tmp)?;
            self.store_ident_value(atom, tmp, span)?;
            self.free_temps(mark);
            return Ok(());
        };
        if kind == 2 && const_id != 0 {
            if let Some(cv) = self.parse_assignment_collect(reg, fresh_local)? {
                self.const_values.insert(const_id, cv);
            }
            return Ok(());
        }
        if fresh_local {
            self.parse_assignment_into_fresh(reg)?;
        } else {
            self.parse_local_store(reg, span)?;
        }
        Ok(())
    }

    fn parse_function_decl(&mut self) -> R<()> {
        let span = self.cur_span();
        self.expect_kw(Kw::Function)?;
        if self.at_p(P::Star) || self.ctx().scopes.len() != 1 {
            return Err(());
        }
        let (name, _) = self.expect_ident()?;
        if self.local_binding(name).is_some() {
            return Err(());
        }
        let root = self.is_root_frame();
        let parent = self.cur_func;
        let func_scope = self.ctx().func_scope;
        let target = if root { 0 } else { self.alloc_hidden_local()? };
        self.bind_new_binding(
            parent,
            func_scope,
            name,
            BindingKind::Function,
            target,
            0,
            false,
            root,
        )?;
        if root {
            self.hoist_var(name, span)?;
        }
        let child = self.compile_function_chunk(parent, name, self.strict, 0, span)?;
        let end = self.cur_span();
        let closure_span = Span::new(span.start, end.end);
        if root {
            return self.hoist_function(name, child, closure_span);
        }
        let mark = self.temp_mark();
        let tmp = self.alloc_temp()?;
        self.emit_new_closure(parent, tmp, child, closure_span)?;
        self.emit_mov(target, tmp, span);
        self.free_temps(mark);
        Ok(())
    }

    fn parse_if(&mut self) -> R<bool> {
        let span = self.cur_span();
        self.expect_kw(Kw::If)?;
        self.expect_p(P::LParen)?;
        let else_label = self.new_label();
        self.parse_branch_false(else_label)?;
        self.expect_p(P::RParen)?;
        let cons_term = self.parse_statement()?;
        if !self.at_kw(Kw::Else) {
            self.bind_label(else_label);
            return Ok(false);
        }
        self.bump()?;
        let end_label = self.new_label();
        self.emit_jmp_label(end_label, span);
        self.bind_label(else_label);
        let alt_term = self.parse_statement()?;
        self.bind_label(end_label);
        Ok(cons_term && alt_term)
    }

    fn parse_while(&mut self) -> R<()> {
        let span = self.cur_span();
        self.expect_kw(Kw::While)?;
        let start = self.new_label();
        let end = self.new_label();
        self.bind_label(start);
        self.expect_p(P::LParen)?;
        self.parse_branch_false(end)?;
        self.expect_p(P::RParen)?;
        self.push_break_target(end, start);
        let result = self.parse_statement();
        self.pop_break_target();
        result?;
        self.emit_jmp_label(start, span);
        self.bind_label(end);
        Ok(())
    }

    fn parse_do_while(&mut self) -> R<()> {
        let span = self.cur_span();
        self.expect_kw(Kw::Do)?;
        let start = self.new_label();
        let cont = self.new_label();
        let end = self.new_label();
        self.bind_label(start);
        self.push_break_target(end, cont);
        let result = self.parse_statement();
        self.pop_break_target();
        result?;
        self.bind_label(cont);
        self.expect_kw(Kw::While)?;
        self.expect_p(P::LParen)?;
        self.parse_branch_false(end)?;
        self.expect_p(P::RParen)?;
        self.expect_semicolon()?;
        self.emit_jmp_label(start, span);
        self.bind_label(end);
        Ok(())
    }

    fn scan_after_for_header(&mut self) -> R<(Lexer<'a>, Token, Option<Token>)> {
        let (mut lx, first, first_peeked) = self.checkpoint();
        let mut cur = first;
        let mut pk = first_peeked;
        let mut depth = 0i32;
        loop {
            match cur.kind {
                Tk::Eof => return Err(()),
                Tk::Punct(P::Slash | P::SlashAssign) => return Err(()),
                Tk::Punct(P::LParen) => depth += 1,
                Tk::Punct(P::RParen) => {
                    if depth == 0 {
                        let next = match pk.take() {
                            Some(tok) => tok,
                            None => {
                                let cache = &mut self.ident_cache;
                                lx.lex(self.atoms, cache)?
                            }
                        };
                        return Ok((lx, next, None));
                    }
                    depth -= 1;
                }
                _ => {}
            }
            cur = match pk.take() {
                Some(tok) => tok,
                None => {
                    let cache = &mut self.ident_cache;
                    lx.lex(self.atoms, cache)?
                }
            };
        }
    }

    fn parse_for(&mut self, in_list: bool) -> R<()> {
        let span = self.cur_span();
        self.expect_kw(Kw::For)?;
        if self.at_kw(Kw::Await) {
            return Err(());
        }
        self.expect_p(P::LParen)?;
        let mut lexical_scope: Option<(usize, u8)> = None;
        match self.cur.kind {
            Tk::Punct(P::Semicolon) => {
                self.bump()?;
            }
            Tk::Keyword(Kw::Var) => {
                self.parse_var_decl_no_semi(in_list)?;
                self.expect_p(P::Semicolon)?;
            }
            Tk::Keyword(Kw::Let | Kw::Const) => {
                let start_reg = self.ctx().locals_next as u8;
                let scope_idx = self.enter_scope(start_reg);
                lexical_scope = Some((scope_idx, start_reg));
                let _ = scope_idx;
                self.parse_var_decl_no_semi(in_list)?;
                self.expect_p(P::Semicolon)?;
            }
            _ => {
                self.parse_expr_to(None)?;
                self.expect_p(P::Semicolon)?;
            }
        }
        if let Some((scope_idx, start_reg)) = lexical_scope {
            let func_idx = self.cur_func;
            if self.scope_captured(func_idx, scope_idx) {
                self.emit_ext(ExtOp::CloseUpvals, u16::from(start_reg), 0, span);
            }
        }
        let test_label = self.new_label();
        let update_label = self.new_label();
        let end = self.new_label();
        self.bind_label(test_label);
        if !self.at_p(P::Semicolon) {
            self.parse_branch_false(end)?;
        }
        self.expect_p(P::Semicolon)?;
        let update_cp = self.checkpoint();
        let after_header = self.scan_after_for_header()?;
        self.restore(after_header);
        self.push_break_target(end, update_label);
        let body = self.parse_statement();
        self.pop_break_target();
        body?;
        let captured_loop = lexical_scope.is_some_and(|(scope_idx, _)| {
            let func_idx = self.cur_func;
            self.scope_captured(func_idx, scope_idx)
        });
        let after_body = self.checkpoint();
        self.restore(update_cp);
        self.bind_label(update_label);
        let mut update_closed = false;
        if captured_loop && let Some((_, start_reg)) = lexical_scope {
            self.emit_ext(ExtOp::CloseUpvals, u16::from(start_reg), 0, span);
            update_closed = true;
        }
        let update_start = self.ctx().code.len();
        if !self.at_p(P::RParen) {
            self.parse_expr_to(None)?;
        }
        self.expect_p(P::RParen)?;
        if !update_closed && let Some((scope_idx, start_reg)) = lexical_scope {
            let func_idx = self.cur_func;
            if self.scope_captured(func_idx, scope_idx) {
                let header =
                    encode_abx(Opcode::Ext, ExtOp::CloseUpvals as u8, u16::from(start_reg));
                let f = &mut self.funcs[self.cur_func];
                f.insert_word(update_start, 0, span);
                f.insert_word(update_start, header, span);
                f.labels[update_label] = Some(update_start);
            }
        }
        self.restore(after_body);
        self.emit_jmp_label(test_label, span);
        self.bind_label(end);
        if let Some((scope_idx, start_reg)) = lexical_scope {
            let func_idx = self.cur_func;
            if self.scope_captured(func_idx, scope_idx) {
                self.emit_ext(ExtOp::CloseUpvals, u16::from(start_reg), 0, span);
            }
            self.exit_scope();
        }
        Ok(())
    }

    fn parse_return(&mut self) -> R<()> {
        let span = self.cur_span();
        self.expect_kw(Kw::Return)?;
        if self.ctx().parent.is_none() {
            return Err(());
        }
        if matches!(self.cur.kind, Tk::Punct(P::Semicolon | P::RBrace))
            || self.at_eof()
            || self.cur.line_before
        {
            let mark = self.temp_mark();
            let dst = self.alloc_temp()?;
            self.emit_undefined(dst, span);
            self.emit_abx(Opcode::Return, dst, 0, span);
            self.free_temps(mark);
            self.expect_semicolon()?;
            return Ok(());
        }
        let simple = matches!(self.cur.kind, Tk::Ident(_) | Tk::Keyword(Kw::This))
            && self.next_ends_statement()?;
        if simple {
            let ev = self.parse_primary()?;
            let reg = self.value_reg(ev, span)?;
            self.emit_abx(Opcode::Return, reg, 0, span);
            self.expect_semicolon()?;
            return Ok(());
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp()?;
        self.parse_expr_to(Some(dst))?;
        self.emit_abx(Opcode::Return, dst, 0, span);
        self.free_temps(mark);
        self.expect_semicolon()?;
        Ok(())
    }

    fn parse_throw(&mut self) -> R<()> {
        let span = self.cur_span();
        self.expect_kw(Kw::Throw)?;
        if self.cur.line_before {
            return Err(());
        }
        let mark = self.temp_mark();
        let tmp = self.alloc_temp()?;
        self.parse_expr_to(Some(tmp))?;
        self.emit_ext(ExtOp::Throw, u16::from(tmp), 0, span);
        self.free_temps(mark);
        self.expect_semicolon()?;
        Ok(())
    }

    fn parse_break_continue(&mut self) -> R<()> {
        let span = self.cur_span();
        let is_continue = self.at_kw(Kw::Continue);
        self.bump()?;
        if self.at_ident() && !self.cur.line_before {
            return Err(());
        }
        let index = self
            .ctx()
            .break_stack
            .iter()
            .rposition(|&(_, _, cont)| !is_continue || cont != usize::MAX)
            .ok_or(())?;
        let (_, end, cont) = self.ctx().break_stack[index];
        self.escape_completion(index);
        self.close_exited_scopes(index, span);
        self.emit_jmp_label(if is_continue { cont } else { end }, span);
        self.expect_semicolon()?;
        Ok(())
    }
}
