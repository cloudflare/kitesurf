// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Statement and control-flow parsing with direct bytecode emission.

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::compiler::scope::BindingKind;
use crate::error::Span;
use crate::value::ChunkId;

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

    fn is_expr_stmt_start(&self) -> bool {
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

    pub(super) fn compile_root_script(&mut self) -> R<ChunkId> {
        let name = self.atoms.intern("script");
        self.push_func(None, false, name);
        self.ctx_mut().source_span = Span::new(0, u32::MAX);
        let scope_idx = self.enter_scope(0);
        self.ctx_mut().func_scope = scope_idx;
        let atom_this = self.atom_this;
        let cur = self.cur_func;
        self.bind_new_binding(
            cur,
            scope_idx,
            atom_this,
            BindingKind::Param,
            0,
            0,
            false,
            false,
        )?;
        if matches!(self.cur.kind, Tk::Str) {
            return Err(());
        }
        let mut saw_code = false;
        while !self.at_eof() {
            if self.is_expr_stmt_start() {
                let mark = self.temp_mark();
                let dst = self.alloc_temp()?;
                let span = self.cur_span();
                self.parse_expr_to(Some(dst))?;
                self.expect_semicolon()?;
                saw_code = true;
                if self.at_eof() {
                    self.emit_abx(Opcode::Return, dst, 0, span);
                    self.free_temps(mark);
                    return self.finalize_frame();
                }
                self.free_temps(mark);
                continue;
            }
            let (_terminated, is_decl) = self.parse_statement()?;
            if saw_code && is_decl {
                return Err(());
            }
            if !is_decl {
                saw_code = true;
            }
        }
        // Only a trailing expression's completion value is tracked here; the AST compiler
        // carries it through blocks, branches and loops for the rest.
        if saw_code {
            return Err(());
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp()?;
        self.emit_undefined(dst, Span::default());
        self.emit_abx(Opcode::Return, dst, 0, Span::default());
        self.free_temps(mark);
        self.finalize_frame()
    }

    /// Parses one statement, returning `(terminates, is_declaration)`.
    pub(super) fn parse_statement(&mut self) -> R<(bool, bool)> {
        match self.cur.kind {
            Tk::Punct(P::LBrace) => {
                let terminated = self.parse_block()?;
                Ok((terminated, false))
            }
            Tk::Punct(P::Semicolon) => {
                self.bump()?;
                Ok((false, false))
            }
            Tk::Keyword(Kw::Var | Kw::Let | Kw::Const) => {
                self.parse_var_decl_no_semi()?;
                self.expect_semicolon()?;
                Ok((false, true))
            }
            Tk::Keyword(Kw::Function) => {
                self.parse_function_decl()?;
                Ok((false, true))
            }
            Tk::Keyword(Kw::Class) => {
                let span = self.cur_span();
                self.compile_class_decl(span)?;
                Ok((false, true))
            }
            Tk::Keyword(Kw::If) => self.parse_if(),
            Tk::Keyword(Kw::While) => self.parse_while(),
            Tk::Keyword(Kw::Do) => self.parse_do_while(),
            Tk::Keyword(Kw::For) => self.parse_for(),
            Tk::Keyword(Kw::Return) => self.parse_return(),
            Tk::Keyword(Kw::Throw) => self.parse_throw(),
            Tk::Keyword(Kw::Break | Kw::Continue) => {
                self.parse_break_continue()?;
                Ok((false, false))
            }
            _ => {
                if !self.is_expr_stmt_start() {
                    return Err(());
                }
                let span = self.cur_span();
                self.parse_expr_to(None)?;
                let _ = span;
                self.expect_semicolon()?;
                Ok((false, false))
            }
        }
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
            terminated = self.parse_statement()?.0;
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

    pub(super) fn parse_var_decl_no_semi(&mut self) -> R<()> {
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
            let mut local_reg: Option<u8> = None;
            let mut fresh_local = false;
            let mut pending_init: Option<Atom> = None;
            let mut const_id = 0u32;
            if kind == 0 {
                (local_reg, fresh_local) = self.resolve_var_decl(atom, span)?;
            } else {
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
                const_id = self.bind_new_binding(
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
                    let idx = self.chunk_atom_idx(atom)?;
                    self.emit_ext(ExtOp::DeclareGlobalLex, 0, u32::from(idx), span);
                } else {
                    local_reg = Some(reg);
                    fresh_local = true;
                }
                pending_init = Some(atom);
            }
            if self.at_p(P::Assign) {
                self.bump()?;
                self.parse_decl_init(kind, local_reg, fresh_local, const_id, atom, span)?;
            } else if kind == 2 {
                return Err(());
            }
            if let Some(atom) = pending_init {
                self.set_binding_init_pos(atom, self.cur.start);
            }
            if self.eat_p(P::Comma)? {
                continue;
            }
            break;
        }
        Ok(())
    }

    fn resolve_var_decl(&mut self, atom: Atom, span: Span) -> R<(Option<u8>, bool)> {
        let func_idx = self.cur_func;
        let func_scope = self.funcs[func_idx].func_scope;
        let Some(found) = self.local_binding(atom) else {
            if self.is_root_frame() {
                self.bind_new_binding(
                    func_idx,
                    func_scope,
                    atom,
                    BindingKind::Var,
                    0,
                    0,
                    false,
                    true,
                )?;
                let idx = self.chunk_atom_idx(atom)?;
                self.emit_ext(ExtOp::DeclareGlobalVar, 0, u32::from(idx), span);
                return Ok((None, false));
            }
            let reg = self.alloc_hidden_local()?;
            self.bind_new_binding(
                func_idx,
                func_scope,
                atom,
                BindingKind::Var,
                reg,
                0,
                false,
                false,
            )?;
            return Ok((Some(reg), true));
        };
        let f = &self.funcs[func_idx];
        let scope_idx = f
            .scopes
            .iter()
            .enumerate()
            .rev()
            .find(|(_, frame)| frame.bindings.iter().any(|b| b.atom == atom))
            .map_or(func_scope, |(i, _)| i);
        if scope_idx != func_scope
            || !matches!(
                found.kind,
                BindingKind::Var | BindingKind::Param | BindingKind::Function
            )
        {
            return Err(());
        }
        Ok(((!found.global).then_some(found.reg), false))
    }

    fn parse_decl_init(
        &mut self,
        kind: u8,
        local_reg: Option<u8>,
        fresh_local: bool,
        const_id: u32,
        atom: Atom,
        span: Span,
    ) -> R<()> {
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
            self.parse_assignment_into(reg)?;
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
        let mut target = 0u8;
        if root {
            self.bind_new_binding(
                parent,
                func_scope,
                name,
                BindingKind::Function,
                0,
                0,
                false,
                true,
            )?;
            let idx = self.chunk_atom_idx(name)?;
            self.emit_ext(ExtOp::DeclareGlobalVar, 0, u32::from(idx), span);
        } else {
            target = self.alloc_hidden_local()?;
            self.bind_new_binding(
                parent,
                func_scope,
                name,
                BindingKind::Function,
                target,
                0,
                false,
                false,
            )?;
        }
        let mark = self.temp_mark();
        let tmp = self.alloc_temp()?;
        let child = self.compile_function_chunk(parent, name, self.strict, 0, span)?;
        let end = self.cur_span();
        self.emit_new_closure(parent, tmp, child, Span::new(span.start, end.end))?;
        if root {
            let idx = self.chunk_atom_idx(name)?;
            self.emit_ext(ExtOp::SetGlobalIc, u16::from(tmp), u32::from(idx), span);
        } else {
            self.emit_mov(target, tmp, span);
        }
        self.free_temps(mark);
        Ok(())
    }

    fn parse_if(&mut self) -> R<(bool, bool)> {
        let span = self.cur_span();
        self.expect_kw(Kw::If)?;
        self.expect_p(P::LParen)?;
        let else_label = self.new_label();
        self.parse_branch_false(else_label)?;
        self.expect_p(P::RParen)?;
        let (cons_term, _) = self.parse_statement()?;
        if !self.at_kw(Kw::Else) {
            self.bind_label(else_label);
            return Ok((false, false));
        }
        self.bump()?;
        let end_label = self.new_label();
        self.emit_jmp_label(end_label, span);
        self.bind_label(else_label);
        let (alt_term, _) = self.parse_statement()?;
        self.bind_label(end_label);
        Ok((cons_term && alt_term, false))
    }

    fn parse_while(&mut self) -> R<(bool, bool)> {
        let span = self.cur_span();
        self.expect_kw(Kw::While)?;
        let start = self.new_label();
        let end = self.new_label();
        self.bind_label(start);
        self.expect_p(P::LParen)?;
        self.parse_branch_false(end)?;
        self.expect_p(P::RParen)?;
        self.ctx_mut().break_stack.push((None, end, start));
        let result = self.parse_statement();
        self.ctx_mut().break_stack.pop();
        result?;
        self.emit_jmp_label(start, span);
        self.bind_label(end);
        Ok((false, false))
    }

    fn parse_do_while(&mut self) -> R<(bool, bool)> {
        let span = self.cur_span();
        self.expect_kw(Kw::Do)?;
        let start = self.new_label();
        let cont = self.new_label();
        let end = self.new_label();
        self.bind_label(start);
        self.ctx_mut().break_stack.push((None, end, cont));
        let result = self.parse_statement();
        self.ctx_mut().break_stack.pop();
        result?;
        self.bind_label(cont);
        self.expect_kw(Kw::While)?;
        self.expect_p(P::LParen)?;
        self.parse_branch_false(end)?;
        self.expect_p(P::RParen)?;
        self.expect_semicolon()?;
        self.emit_jmp_label(start, span);
        self.bind_label(end);
        Ok((false, false))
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

    fn parse_for(&mut self) -> R<(bool, bool)> {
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
                self.parse_var_decl_no_semi()?;
                self.expect_p(P::Semicolon)?;
            }
            Tk::Keyword(Kw::Let | Kw::Const) => {
                let start_reg = self.ctx().locals_next as u8;
                let scope_idx = self.enter_scope(start_reg);
                lexical_scope = Some((scope_idx, start_reg));
                let _ = scope_idx;
                self.parse_var_decl_no_semi()?;
                self.expect_p(P::Semicolon)?;
            }
            _ => {
                self.parse_expr_to(None)?;
                self.expect_p(P::Semicolon)?;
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
        self.ctx_mut().break_stack.push((None, end, update_label));
        let body = self.parse_statement();
        self.ctx_mut().break_stack.pop();
        body?;
        let captured_loop = lexical_scope.is_some_and(|(scope_idx, _)| {
            let func_idx = self.cur_func;
            self.scope_captured(func_idx, scope_idx)
        });
        let after_body = self.checkpoint();
        self.restore(update_cp);
        self.bind_label(update_label);
        if captured_loop && let Some((_, start_reg)) = lexical_scope {
            self.emit_ext(ExtOp::CloseUpvals, u16::from(start_reg), 0, span);
        }
        if !self.at_p(P::RParen) {
            self.parse_expr_to(None)?;
        }
        self.expect_p(P::RParen)?;
        self.restore(after_body);
        self.emit_jmp_label(test_label, span);
        self.bind_label(end);
        if let Some((_, start_reg)) = lexical_scope {
            if captured_loop {
                self.emit_ext(ExtOp::CloseUpvals, u16::from(start_reg), 0, span);
            }
            self.exit_scope();
        }
        Ok((false, false))
    }

    fn parse_return(&mut self) -> R<(bool, bool)> {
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
            return Ok((true, false));
        }
        let simple = if matches!(self.cur.kind, Tk::Ident(_) | Tk::Keyword(Kw::This)) {
            let next = self.peek()?;
            matches!(next.kind, Tk::Eof | Tk::Punct(P::Semicolon | P::RBrace)) || next.line_before
        } else {
            false
        };
        if simple {
            let ev = self.parse_primary()?;
            let reg = self.value_reg(ev, span)?;
            self.emit_abx(Opcode::Return, reg, 0, span);
            self.expect_semicolon()?;
            return Ok((true, false));
        }
        let mark = self.temp_mark();
        let dst = self.alloc_temp()?;
        self.parse_expr_to(Some(dst))?;
        self.emit_abx(Opcode::Return, dst, 0, span);
        self.free_temps(mark);
        self.expect_semicolon()?;
        Ok((true, false))
    }

    fn parse_throw(&mut self) -> R<(bool, bool)> {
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
        Ok((true, false))
    }

    fn parse_break_continue(&mut self) -> R<()> {
        let span = self.cur_span();
        let is_continue = self.at_kw(Kw::Continue);
        self.bump()?;
        if self.at_ident() && !self.cur.line_before {
            return Err(());
        }
        let target = self
            .ctx()
            .break_stack
            .iter()
            .rev()
            .find(|(_, _, cont)| !is_continue || *cont != usize::MAX)
            .map(|(_, brk, cont)| if is_continue { *cont } else { *brk })
            .ok_or(())?;
        self.emit_jmp_label(target, span);
        self.expect_semicolon()?;
        Ok(())
    }
}
