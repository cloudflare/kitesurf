// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Statement-side zero-AST preparser for deferred function bodies.
//! Unsupported statement forms bail out so the caller can fall back to a full parse.

use alloc::format;
use alloc::vec::Vec;

use smallvec::SmallVec;

use super::super::ast::AstArena;
use super::super::lexer::{Kw, Punct, TokenKind, decode_string};
use super::super::pattern::BoundName;
use super::super::{PResult, Parser};
use super::{
    BindMode, Lhs, PpState, check_lex, ident_followed_by_colon, is_assignable_lhs, valid_escapes,
};
use crate::error::Span;

impl Parser<'_> {
    #[optimize(size)]
    pub(super) fn pp_body_stmts(
        &mut self,
        pp: &mut PpState,
        params: &[BoundName],
    ) -> PResult<Option<bool>> {
        let var_start = pp.vars.len();
        let mut lex: SmallVec<[BoundName; 8]> = SmallVec::new();
        let mut dirs: Vec<Span> = Vec::new();
        let (mut in_prologue, mut had_use_strict) = (true, false);
        while !self.at_eof() && !self.at_punct(Punct::RBrace) {
            if in_prologue && matches!(self.cur.kind, TokenKind::String) {
                let next = self.peek()?;
                if matches!(next.kind, Punct::Semicolon | Punct::RBrace | TokenKind::Eof)
                    || next.line_terminator_before
                {
                    let sp = self.bump()?;
                    let _ = self.eat_punct(Punct::Semicolon)?;
                    dirs.push(sp);
                    if matches!(self.span_bytes(sp), b"\"use strict\"" | b"'use strict'") {
                        self.apply_use_strict(&dirs)?;
                        had_use_strict = true;
                    }
                    continue;
                }
            }
            in_prologue = false;
            if !self.pp_stmt(pp, &mut lex, true, false) {
                return Ok(None);
            }
        }
        check_lex(self.atoms, &lex, &pp.vars[var_start..], params)?;
        if self.lazy_depth != 0 {
            for &(atom, _) in &lex {
                self.declare_lazy_name(atom);
            }
        }
        Ok(Some(had_use_strict))
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn apply_use_strict(&mut self, dirs: &[Span]) -> PResult<()> {
        if !self.strict {
            for &d in dirs {
                let inner = &self.source.as_bytes()[d.start as usize + 1..d.end as usize - 1];
                if !valid_escapes(inner, true) {
                    let _ = decode_string(&mut AstArena::new(), self.source, d, true, false)?;
                }
            }
            self.strict = true;
            self.ctx.yield_reserved = true;
        }
        Ok(())
    }

    pub(super) fn pp_stmt(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        top: bool,
        single: bool,
    ) -> bool {
        if !self.pp_enter(pp, 1) {
            return false;
        }
        let res = self.pp_stmt_inner(pp, lex, top, single);
        self.pop_depth();
        res
    }

    fn pp_paren_expr(&mut self, pp: &mut PpState) -> bool {
        if !self.pp_expect_punct(pp, Punct::LParen) {
            return false;
        }
        let ok = self.pp_expr(pp, true).is_some();
        if ok && !self.pp_expect_punct(pp, Punct::RParen) {
            return false;
        }
        ok
    }

    #[optimize(size)]
    fn pp_stmt_inner(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        top: bool,
        single: bool,
    ) -> bool {
        match self.cur.kind {
            Punct::Semicolon => self.pp_bump(pp),
            Punct::LBrace => self.pp_block(pp, &[]),
            Kw::Var => self.pp_var_stmt(pp, lex, BindMode::Var),
            Kw::Const if !single => self.pp_var_stmt(pp, lex, BindMode::Const),
            Kw::Function if !single && (top || self.strict) => self.pp_fn_decl(pp, lex, top, false),
            Kw::Class if !single => self.pp_class(pp, Some(lex)),
            Kw::If => self.pp_if(pp, lex),
            Kw::While => self.pp_while(pp, lex),
            Kw::Do => self.pp_do_while(pp, lex),
            Kw::For => self.pp_for(pp),
            Kw::Switch => self.pp_switch(pp),
            Kw::Try => self.pp_try(pp),
            Kw::Return if self.ctx.allow_return => self.pp_return_throw(pp, false),
            Kw::Throw => self.pp_return_throw(pp, true),
            k @ (Kw::Break | Kw::Continue) => self.pp_break_continue(pp, k == Kw::Continue),
            Kw::Debugger => {
                if !self.pp_bump(pp) {
                    return false;
                }
                self.pp_expect_semicolon(pp)
            }
            Kw::With
            | Kw::Import
            | Kw::Export
            | Kw::Const
            | Kw::Class
            | Kw::Function
            | Kw::Return => false,
            TokenKind::Ident | TokenKind::IdentEsc => self.pp_ident_stmt(pp, lex, top, single),
            _ => {
                if self.pp_expr(pp, true).is_none() {
                    return false;
                }
                self.pp_expect_semicolon(pp)
            }
        }
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_var_stmt(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        mode: BindMode,
    ) -> bool {
        if !self.pp_bump(pp) {
            return false;
        }
        if mode == BindMode::Var {
            self.has_var = true;
        }
        if !self.pp_var_decls(pp, lex, mode, false).0 {
            return false;
        }
        self.pp_expect_semicolon(pp)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_if(&mut self, pp: &mut PpState, lex: &mut SmallVec<[BoundName; 8]>) -> bool {
        loop {
            if !self.pp_bump(pp) {
                return false;
            }
            if !self.pp_paren_expr(pp) {
                return false;
            }
            if !self.pp_stmt(pp, lex, false, true) {
                return false;
            }
            if !self.at_kw(Kw::Else) {
                break;
            }
            if !self.pp_bump(pp) {
                return false;
            }
            if !self.at_kw(Kw::If) {
                if !self.pp_stmt(pp, lex, false, true) {
                    return false;
                }
                break;
            }
        }
        true
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_while(&mut self, pp: &mut PpState, lex: &mut SmallVec<[BoundName; 8]>) -> bool {
        if !self.pp_bump(pp) {
            return false;
        }
        if !self.pp_paren_expr(pp) {
            return false;
        }
        self.ctx.in_loop += 1;
        let r = self.pp_stmt(pp, lex, false, true);
        self.ctx.in_loop -= 1;
        r
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_do_while(&mut self, pp: &mut PpState, lex: &mut SmallVec<[BoundName; 8]>) -> bool {
        if !self.pp_bump(pp) {
            return false;
        }
        self.ctx.in_loop += 1;
        let r = self.pp_stmt(pp, lex, false, true);
        self.ctx.in_loop -= 1;
        if !r {
            return false;
        }
        if !self.at_kw(Kw::While) || !self.pp_bump(pp) {
            return false;
        }
        if !self.pp_paren_expr(pp) {
            return false;
        }
        if self.at_punct(Punct::Semicolon) {
            return self.pp_bump(pp);
        }
        true
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_return_throw(&mut self, pp: &mut PpState, is_throw: bool) -> bool {
        if !self.pp_bump(pp) {
            return false;
        }
        if is_throw {
            if self.cur.line_terminator_before || self.pp_expr(pp, true).is_none() {
                return false;
            }
        } else if !matches!(
            self.cur.kind,
            Punct::Semicolon | Punct::RBrace | TokenKind::Eof
        ) && !self.cur.line_terminator_before
            && self.pp_expr(pp, true).is_none()
        {
            return false;
        }
        self.pp_expect_semicolon(pp)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_break_continue(&mut self, pp: &mut PpState, cont: bool) -> bool {
        match self.pp_break_continue_inner(pp, cont) {
            Ok(ok) => ok,
            Err(err) => pp.fail_false(err),
        }
    }

    #[optimize(size)]
    fn pp_break_continue_inner(&mut self, pp: &mut PpState, cont: bool) -> PResult<bool> {
        self.bump()?;
        if !self.cur.line_terminator_before && self.at_ident() {
            let token = self.cur;
            let has_escape = matches!(token.kind, TokenKind::IdentEsc);
            self.bump()?;
            let atom = self.intern_ident_span(token.span, has_escape)?;
            self.check_identifier_reference(atom, token.span, has_escape)?;
            let found = pp.labels[pp.label_base..]
                .iter()
                .rev()
                .find(|&&(a, _)| a == atom);
            let Some(&(_, is_iteration)) = found else {
                return Err(super::PError::syntax("Undefined label", self.cur.span));
            };
            if cont && !is_iteration {
                return Err(super::PError::syntax(
                    "Continue label must denote an iteration statement",
                    self.cur.span,
                ));
            }
        } else if (cont && self.ctx.in_loop == 0)
            || (!cont && self.ctx.in_loop == 0 && self.ctx.in_switch == 0)
        {
            return Ok(false);
        }
        self.expect_semicolon()?;
        Ok(true)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_ident_stmt(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        top: bool,
        single: bool,
    ) -> bool {
        if self.at_contextual("let") {
            let starts = match self.let_starts_declaration() {
                Ok(starts) => starts,
                Err(err) => return pp.fail_false(err),
            };
            if starts {
                if single {
                    return false;
                }
                return self.pp_var_stmt(pp, lex, BindMode::Let);
            }
        }
        let colon = ident_followed_by_colon(self.source.as_bytes(), self.cur.span.end as usize);
        if colon == Some(true) {
            return self.pp_labeled(pp, lex);
        }
        let contextual =
            self.at_async_keyword() || self.at_contextual("using") || self.at_contextual("await");
        if colon.is_none() || contextual {
            let next = match self.peek() {
                Ok(next) => next,
                Err(err) => return pp.fail_false(err),
            };
            if matches!(next.kind, Punct::Colon) {
                return self.pp_labeled(pp, lex);
            }
            if self.at_async_keyword()
                && !next.line_terminator_before
                && matches!(next.kind, Kw::Function)
            {
                if single {
                    return false;
                }
                if !self.pp_bump(pp) {
                    return false;
                }
                return self.pp_fn_decl(pp, lex, top, true);
            }
            if self.at_contextual("using")
                || (self.at_contextual("await")
                    && !next.line_terminator_before
                    && matches!(next.kind, TokenKind::Ident)
                    && self.span_bytes(next.span) == b"using")
            {
                return false;
            }
        }
        if self.pp_expr(pp, true).is_none() {
            return false;
        }
        self.pp_expect_semicolon(pp)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_labeled(&mut self, pp: &mut PpState, lex: &mut SmallVec<[BoundName; 8]>) -> bool {
        match self.pp_labeled_inner(pp, lex) {
            Ok(ok) => ok,
            Err(err) => pp.fail_false(err),
        }
    }

    #[optimize(size)]
    fn pp_labeled_inner(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
    ) -> PResult<bool> {
        let label_base = pp.labels.len();
        loop {
            let token = self.cur;
            let has_escape = matches!(token.kind, TokenKind::IdentEsc);
            self.bump()?;
            let atom = self.intern_ident_span(token.span, has_escape)?;
            self.check_identifier_reference(atom, token.span, has_escape)?;
            if pp.labels[pp.label_base..].iter().any(|&(a, _)| a == atom) {
                pp.labels.truncate(label_base);
                let name = self.atom_text(atom);
                return Err(super::PError::syntax(
                    format!("Label '{name}' has already been declared"),
                    token.span,
                ));
            }
            self.expect_punct(Punct::Colon)?;
            pp.labels.push((atom, false));
            let next_is_label = matches!(self.cur.kind, TokenKind::Ident | TokenKind::IdentEsc)
                && matches!(self.peek()?.kind, Punct::Colon);
            if !next_is_label {
                break;
            }
        }
        if matches!(self.cur.kind, Kw::For | Kw::While | Kw::Do) {
            for entry in &mut pp.labels[label_base..] {
                entry.1 = true;
            }
        }
        let ok = self.pp_stmt(pp, lex, false, true);
        pp.labels.truncate(label_base);
        Ok(ok)
    }

    fn pp_block(&mut self, pp: &mut PpState, extra: &[BoundName]) -> bool {
        if !self.pp_expect_punct(pp, Punct::LBrace) {
            return false;
        }
        let refs_mark = self.lazy_refs_len();
        let var_start = pp.vars.len();
        let mut lex: SmallVec<[BoundName; 8]> = SmallVec::new();
        while !self.at_eof() && !self.at_punct(Punct::RBrace) {
            if !self.pp_stmt(pp, &mut lex, false, false) {
                return false;
            }
        }
        if !self.pp_expect_punct(pp, Punct::RBrace) {
            return false;
        }
        if let Err(err) = check_lex(self.atoms, &lex, &pp.vars[var_start..], extra) {
            return pp.fail_false(err);
        }
        if !lex.is_empty() {
            self.filter_block_lazy_refs(refs_mark, &lex);
        }
        true
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_for(&mut self, pp: &mut PpState) -> bool {
        if !self.pp_bump(pp) {
            return false;
        }
        let for_await = if self.at_contextual("await") {
            if !self.ctx.allow_await {
                return false;
            }
            if !self.pp_bump(pp) {
                return false;
            }
            true
        } else {
            false
        };
        if !self.pp_expect_punct(pp, Punct::LParen) {
            return false;
        }
        let refs_mark = self.lazy_refs_len();
        let mut hlex: SmallVec<[BoundName; 8]> = SmallVec::new();
        // Defer `using` and `await using` loop heads to the full parser so their contextual
        // grammar rules and early errors stay in one place, matching `pp_ident_stmt`.
        let mode = if self.at_kw(Kw::Var) {
            if !self.pp_bump(pp) {
                return false;
            }
            self.has_var = true;
            Some(BindMode::Var)
        } else if self.at_kw(Kw::Const) {
            if !self.pp_bump(pp) {
                return false;
            }
            Some(BindMode::Const)
        } else if self.at_contextual("let") {
            let starts = match self.let_starts_declaration() {
                Ok(starts) => starts,
                Err(err) => return pp.fail_false(err),
            };
            if starts {
                if !self.pp_bump(pp) {
                    return false;
                }
                Some(BindMode::Let)
            } else {
                None
            }
        } else if self.at_contextual("using") {
            match self.using_starts_declaration(true) {
                Ok(true) => return false,
                Ok(false) => None,
                Err(err) => return pp.fail_false(err),
            }
        } else if self.at_contextual("await") {
            match self.await_using_starts_declaration() {
                Ok(true) => return false,
                Ok(false) => None,
                Err(err) => return pp.fail_false(err),
            }
        } else {
            None
        };
        let (mut count, mut init, mut lhs) = (0u32, false, Lhs::Other);
        let head_start = self.cur.span;
        if let Some(m) = mode {
            let (ok, c, hi) = self.pp_var_decls(pp, &mut hlex, m, true);
            if !ok {
                return false;
            }
            count = c;
            init = hi;
        } else if !self.at_punct(Punct::Semicolon) {
            let Some(l) = self.pp_expr(pp, false) else {
                return false;
            };
            lhs = l;
        }
        let (is_in, is_of) = (self.at_kw(Kw::In), self.at_contextual("of"));
        if for_await && !is_of {
            return false;
        }
        if is_in || is_of {
            let bad_async_of = is_of
                && mode.is_none()
                && lhs == Lhs::Ident
                && self.span_bytes(head_start) == b"async";
            if bad_async_of
                || (mode.is_some() && (count != 1 || init))
                || (mode.is_none()
                    && !(is_assignable_lhs(lhs, self.strict) || lhs == Lhs::Destruct))
            {
                return false;
            }
            if !self.pp_bump(pp) {
                return false;
            }
            let ok = if is_of {
                self.pp_assign(pp, true).is_some()
            } else {
                self.pp_expr(pp, true).is_some()
            };
            if !ok {
                return false;
            }
        } else {
            if mode == Some(BindMode::Const) && !init {
                return false;
            }
            if !self.pp_expect_punct(pp, Punct::Semicolon) {
                return false;
            }
            if !self.at_punct(Punct::Semicolon) && self.pp_expr(pp, true).is_none() {
                return false;
            }
            if !self.pp_expect_punct(pp, Punct::Semicolon) {
                return false;
            }
            if !self.at_punct(Punct::RParen) && self.pp_expr(pp, true).is_none() {
                return false;
            }
        }
        if !self.pp_expect_punct(pp, Punct::RParen) {
            return false;
        }
        let var_start = pp.vars.len();
        self.ctx.in_loop += 1;
        let ok = self.pp_stmt(pp, &mut SmallVec::new(), false, true);
        self.ctx.in_loop -= 1;
        if !ok {
            return false;
        }
        if let Err(err) = check_lex(self.atoms, &hlex, &pp.vars[var_start..], &[]) {
            return pp.fail_false(err);
        }
        if !hlex.is_empty() {
            self.filter_block_lazy_refs(refs_mark, &hlex);
        }
        true
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_switch(&mut self, pp: &mut PpState) -> bool {
        if !self.pp_bump(pp) {
            return false;
        }
        if !self.pp_paren_expr(pp) {
            return false;
        }
        if !self.pp_expect_punct(pp, Punct::LBrace) {
            return false;
        }
        let refs_mark = self.lazy_refs_len();
        let var_start = pp.vars.len();
        let (mut lex, mut saw_def, mut ok) = (SmallVec::new(), false, true);
        self.ctx.in_switch += 1;
        while !self.at_eof() && !self.at_punct(Punct::RBrace) {
            if self.at_kw(Kw::Case) {
                if !self.pp_bump(pp) {
                    ok = false;
                    break;
                }
                if self.pp_expr(pp, true).is_none() {
                    ok = false;
                    break;
                }
                if !self.pp_expect_punct(pp, Punct::Colon) {
                    ok = false;
                    break;
                }
            } else if self.at_kw(Kw::Default) {
                if !self.pp_bump(pp) {
                    ok = false;
                    break;
                }
                if saw_def {
                    ok = false;
                    break;
                }
                saw_def = true;
                if !self.pp_expect_punct(pp, Punct::Colon) {
                    ok = false;
                    break;
                }
            } else if !self.pp_stmt(pp, &mut lex, false, false) {
                ok = false;
                break;
            }
        }
        self.ctx.in_switch -= 1;
        if ok {
            if !self.pp_expect_punct(pp, Punct::RBrace) {
                return false;
            }
            if let Err(err) = check_lex(self.atoms, &lex, &pp.vars[var_start..], &[]) {
                return pp.fail_false(err);
            }
            if !lex.is_empty() {
                self.filter_block_lazy_refs(refs_mark, &lex);
            }
        }
        ok
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_try(&mut self, pp: &mut PpState) -> bool {
        if !self.pp_bump(pp) {
            return false;
        }
        if !self.pp_block(pp, &[]) {
            return false;
        }
        let mut tail = false;
        if self.at_kw(Kw::Catch) {
            if !self.pp_bump(pp) {
                return false;
            }
            tail = true;
            let refs_mark = self.lazy_refs_len();
            let mut param: SmallVec<[BoundName; 1]> = SmallVec::new();
            if self.at_punct(Punct::LParen) {
                if !self.pp_bump(pp) {
                    return false;
                }
                if !self.at_ident() {
                    return false;
                }
                let pair = match self.parse_binding_identifier(false) {
                    Ok(pair) => pair,
                    Err(err) => return pp.fail_false(err),
                };
                param.push(pair);
                if !self.pp_expect_punct(pp, Punct::RParen) {
                    return false;
                }
            }
            if !self.pp_block(pp, &param) {
                return false;
            }
            if !param.is_empty() {
                self.filter_block_lazy_refs(refs_mark, &param);
            }
        }
        if self.at_kw(Kw::Finally) {
            if !self.pp_bump(pp) {
                return false;
            }
            tail = true;
            if !self.pp_block(pp, &[]) {
                return false;
            }
        }
        tail
    }

    fn pp_var_decls(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        mode: BindMode,
        in_for: bool,
    ) -> (bool, u32, bool) {
        let (mut count, mut init) = (0u32, false);
        loop {
            count += 1;
            let is_pat = !self.at_ident();
            match self.pp_pat(pp, lex, mode) {
                Ok(true) => {}
                Ok(false) => return (false, count, init),
                Err(err) => {
                    pp.fail_false(err);
                    return (false, count, init);
                }
            }
            if self.at_punct(Punct::Assign) {
                if !self.pp_bump(pp) {
                    return (false, count, init);
                }
                init = true;
                if self.pp_assign(pp, !in_for).is_none() {
                    return (false, count, init);
                }
            } else if (is_pat || mode == BindMode::Const)
                && !(in_for && (self.at_kw(Kw::In) || self.at_contextual("of")))
            {
                return (false, count, init);
            }
            if !self.at_punct(Punct::Comma) {
                break;
            }
            if !self.pp_bump(pp) {
                return (false, count, init);
            }
        }
        (true, count, init)
    }

    #[optimize(size)]
    pub(super) fn pp_pat(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        mode: BindMode,
    ) -> PResult<bool> {
        if !self.pp_enter(pp, 1) {
            return Ok(false);
        }
        let res = self.pp_pat_body(pp, lex, mode);
        self.pop_depth();
        res
    }

    fn pp_bind_ident(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        mode: BindMode,
    ) -> PResult<bool> {
        let (atom, span) =
            self.parse_binding_identifier(matches!(mode, BindMode::Let | BindMode::Const))?;
        if mode == BindMode::Var {
            self.declare_lazy_var(atom);
            pp.vars.push(atom);
        } else {
            if mode == BindMode::Param {
                self.declare_lazy_name(atom);
            }
            lex.push((atom, span));
        }
        Ok(true)
    }

    #[inline(always)]
    fn pp_pat_body(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        mode: BindMode,
    ) -> PResult<bool> {
        match self.cur.kind {
            TokenKind::Ident | TokenKind::IdentEsc => self.pp_bind_ident(pp, lex, mode),
            Punct::LBracket => {
                self.bump()?;
                while !self.at_punct(Punct::RBracket) && !self.at_eof() {
                    if self.eat_punct(Punct::Comma)? {
                        continue;
                    }
                    let rest = self.eat_punct(Punct::Ellipsis)?;
                    pp!(self.pp_pat(pp, lex, mode));
                    if !rest && self.eat_punct(Punct::Assign)? && self.pp_assign(pp, true).is_none()
                    {
                        return Ok(false);
                    }
                    if rest || !self.eat_punct(Punct::Comma)? {
                        break;
                    }
                }
                self.expect_punct(Punct::RBracket)?;
                Ok(true)
            }
            Punct::LBrace => {
                self.bump()?;
                while !self.at_punct(Punct::RBrace) && !self.at_eof() {
                    if self.eat_punct(Punct::Ellipsis)? {
                        self.pp_bind_ident(pp, lex, mode)?;
                        break;
                    }
                    if self.at_ident() && !matches!(self.peek()?.kind, Punct::Colon) {
                        pp!(self.pp_pat(pp, lex, mode));
                    } else {
                        pp!(self.pp_prop_key(pp));
                        self.expect_punct(Punct::Colon)?;
                        pp!(self.pp_pat(pp, lex, mode));
                    }
                    if self.eat_punct(Punct::Assign)? && self.pp_assign(pp, true).is_none() {
                        return Ok(false);
                    }
                    if !self.eat_punct(Punct::Comma)? {
                        break;
                    }
                }
                self.expect_punct(Punct::RBrace)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    pub(super) fn pp_prop_key(&mut self, pp: &mut PpState) -> PResult<bool> {
        match self.cur.kind {
            TokenKind::BigInt => {
                self.bump()?;
                Ok(true)
            }
            k if k.is_ident_or_keyword() => {
                self.bump()?;
                Ok(true)
            }
            TokenKind::String => {
                let s = self.bump()?;
                Ok(valid_escapes(
                    &self.source.as_bytes()[s.start as usize + 1..s.end as usize - 1],
                    self.strict,
                ))
            }
            k @ (TokenKind::Number | TokenKind::NumberLegacyOctal) => {
                let legacy_octal = k == TokenKind::NumberLegacyOctal;
                let s = self.bump()?;
                self.reject_legacy_octal(legacy_octal, s)?;
                Ok(true)
            }
            Punct::LBracket => {
                self.bump()?;
                if self.pp_assign(pp, true).is_none() {
                    return Ok(false);
                }
                self.expect_punct(Punct::RBracket)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
