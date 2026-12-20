// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Function, arrow, and method chunk compilation and closure creation.

use smallvec::SmallVec;

use crate::atom::Atom;
use crate::compiler::bytecode::*;
use crate::error::Span;
use crate::value::ChunkId;

use super::expr::Ev;
use super::lexer::{P, Tk};
use super::{R, SinglePass};

impl SinglePass<'_> {
    pub(super) fn parse_formal_params_simple(&mut self) -> R<()> {
        self.expect_p(P::LParen)?;
        if self.at_p(P::RParen) {
            self.bump()?;
            return Ok(());
        }
        loop {
            let (atom, _) = self.expect_ident()?;
            self.add_param(atom)?;
            if self.eat_p(P::Comma)? {
                if self.at_p(P::RParen) {
                    break;
                }
                continue;
            }
            break;
        }
        self.expect_p(P::RParen)?;
        Ok(())
    }

    pub(super) fn parse_function_body_stmts(&mut self) -> R<bool> {
        self.expect_p(P::LBrace)?;
        if matches!(self.cur.kind, Tk::Str) {
            return Err(());
        }
        let mut terminated = false;
        let mut any = false;
        while !self.at_p(P::RBrace) {
            if self.at_eof() {
                return Err(());
            }
            terminated = self.parse_statement()?.0;
            any = true;
        }
        self.expect_p(P::RBrace)?;
        Ok(any && terminated)
    }

    pub(super) fn compile_empty_constructor(
        &mut self,
        parent: usize,
        strict: bool,
        span: Span,
    ) -> R<ChunkId> {
        self.start_function(
            parent,
            strict,
            false,
            Atom::INVALID,
            ChunkFlags::CONSTRUCTOR,
            span,
        )?;
        let mark = self.temp_mark();
        let dst = self.alloc_temp()?;
        self.emit_undefined(dst, Span::default());
        self.emit_abx(Opcode::Return, dst, 0, Span::default());
        self.free_temps(mark);
        self.finish_function(parent)
    }

    pub(super) fn compile_function_chunk(
        &mut self,
        parent: usize,
        name: Atom,
        strict: bool,
        flags: u16,
        span: Span,
    ) -> R<ChunkId> {
        self.start_function(parent, strict, false, name, flags, span)?;
        self.parse_formal_params_simple()?;
        let terminated = self.parse_function_body_stmts()?;
        self.finish_block_function(parent, terminated)
    }

    pub(super) fn parse_function_expr(&mut self, span: Span) -> R<Ev> {
        self.expect_kw(super::lexer::Kw::Function)?;
        if self.at_p(P::Star) {
            return Err(());
        }
        let name = if self.at_ident() {
            self.expect_ident()?.0
        } else {
            Atom::INVALID
        };
        let parent = self.cur_func;
        let res = match self.scratch_dst() {
            Some(d) => d,
            None => self.alloc_temp()?,
        };
        let child = self.compile_function_chunk(parent, name, self.strict, 0, span)?;
        let end = self.cur_span();
        self.emit_new_closure(parent, res, child, Span::new(span.start, end.end))?;
        Ok(Ev::Temp(res))
    }

    pub(super) fn try_parse_arrow_params(&mut self) -> R<Option<SmallVec<[Atom; 8]>>> {
        let mut params = SmallVec::<[Atom; 8]>::new();
        if !self.eat_p(P::LParen)? {
            return Ok(None);
        }
        if !self.at_p(P::RParen) {
            loop {
                let Some(atom) = self.ident_atom() else {
                    return Ok(None);
                };
                self.bump()?;
                params.push(atom);
                if self.eat_p(P::Comma)? {
                    if self.at_p(P::RParen) {
                        break;
                    }
                    continue;
                }
                break;
            }
        }
        if !self.eat_p(P::RParen)? {
            return Ok(None);
        }
        Ok(Some(params))
    }

    pub(super) fn parse_arrow_with_params(
        &mut self,
        params: SmallVec<[Atom; 8]>,
        span: Span,
    ) -> R<Ev> {
        self.expect_p(P::Arrow)?;
        let parent = self.cur_func;
        let res = match self.pending_dst {
            Some(d) => d,
            None => self.alloc_temp()?,
        };
        self.start_function(parent, self.strict, true, Atom::INVALID, 0, span)?;
        for atom in params {
            self.add_param(atom)?;
        }
        if self.at_p(P::LBrace) {
            let terminated = self.parse_function_body_stmts()?;
            let end = self.cur_span();
            let child = self.finish_block_function(parent, terminated)?;
            self.emit_new_closure(parent, res, child, Span::new(span.start, end.end))?;
            return Ok(Ev::Temp(res));
        }
        let mark = self.temp_mark();
        let ret = self.alloc_temp()?;
        let prev = self.pending_dst;
        self.pending_dst = Some(ret);
        let value = self.parse_assignment();
        self.pending_dst = prev;
        let value = value?;
        let end = self.cur_span();
        match value {
            Ev::Local { reg, .. } | Ev::LocalValue(reg) => {
                self.emit_abx(Opcode::Return, reg, 0, end);
            }
            other => {
                self.finish(other, Some(ret), end)?;
                self.emit_abx(Opcode::Return, ret, 0, end);
            }
        }
        self.free_temps(mark);
        let child = self.finish_function(parent)?;
        self.emit_new_closure(parent, res, child, Span::new(span.start, end.end))?;
        Ok(Ev::Temp(res))
    }
}
