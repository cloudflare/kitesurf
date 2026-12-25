// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Statement-side zero-AST preparser for deferred function bodies.
//! Unsupported statement forms bail out so the caller can fall back to a full parse.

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
        let mut dirs: SmallVec<[Span; 4]> = SmallVec::new();
        let (mut in_prologue, mut had_use_strict) = (true, false);
        while !self.at_eof() && !self.at_punct(Punct::RBrace) {
            if in_prologue && matches!(self.cur.kind, TokenKind::String) {
                let next = self.peek()?;
                if matches!(
                    next.kind,
                    TokenKind::Punct(Punct::Semicolon | Punct::RBrace) | TokenKind::Eof
                ) || next.line_terminator_before
                {
                    let sp = self.bump()?;
                    let _ = self.eat_punct(Punct::Semicolon)?;
                    dirs.push(sp);
                    if matches!(self.slice(sp), "\"use strict\"" | "'use strict'") {
                        self.apply_use_strict(&dirs)?;
                        had_use_strict = true;
                    }
                    continue;
                }
            }
            in_prologue = false;
            if !self.pp_stmt(pp, &mut lex, true, false)? {
                return Ok(None);
            }
        }
        check_lex(self.atoms, &lex, &pp.vars[var_start..], params)?;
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
    ) -> PResult<bool> {
        if !self.pp_enter(pp, 1) {
            return self.pp_stmt_bail();
        }
        let res = self.pp_stmt_inner(pp, lex, top, single);
        self.pop_depth();
        res
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn pp_stmt_bail(&self) -> PResult<bool> {
        Ok(false)
    }

    fn pp_paren_expr(&mut self, pp: &mut PpState) -> PResult<bool> {
        self.expect_punct(Punct::LParen)?;
        let ok = self.pp_expr(pp, true).is_some();
        if ok {
            self.expect_punct(Punct::RParen)?;
        }
        Ok(ok)
    }

    #[optimize(size)]
    fn pp_stmt_inner(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        top: bool,
        single: bool,
    ) -> PResult<bool> {
        match self.cur.kind {
            TokenKind::Punct(Punct::Semicolon) => {
                self.bump()?;
                Ok(true)
            }
            TokenKind::Punct(Punct::LBrace) => self.pp_block(pp, &[]),
            TokenKind::Keyword(Kw::Var) => self.pp_var_stmt(pp, lex, BindMode::Var),
            TokenKind::Keyword(Kw::Const) if !single => self.pp_var_stmt(pp, lex, BindMode::Const),
            TokenKind::Keyword(Kw::Function) if !single && (top || self.strict) => {
                self.pp_fn_decl(pp, lex, top, false)
            }
            TokenKind::Keyword(Kw::Class) if !single => self.pp_class(pp, Some(lex)),
            TokenKind::Keyword(Kw::If) => self.pp_if(pp, lex),
            TokenKind::Keyword(Kw::While) => self.pp_while(pp, lex),
            TokenKind::Keyword(Kw::Do) => self.pp_do_while(pp, lex),
            TokenKind::Keyword(Kw::For) => self.pp_for(pp),
            TokenKind::Keyword(Kw::Switch) => self.pp_switch(pp),
            TokenKind::Keyword(Kw::Try) => self.pp_try(pp),
            TokenKind::Keyword(Kw::Return) if self.ctx.allow_return => {
                self.pp_return_throw(pp, false)
            }
            TokenKind::Keyword(Kw::Throw) => self.pp_return_throw(pp, true),
            TokenKind::Keyword(k @ (Kw::Break | Kw::Continue)) => {
                self.pp_break_continue(pp, k == Kw::Continue)
            }
            TokenKind::Keyword(Kw::Debugger) => {
                self.bump()?;
                self.expect_semicolon()?;
                Ok(true)
            }
            TokenKind::Keyword(
                Kw::With
                | Kw::Import
                | Kw::Export
                | Kw::Const
                | Kw::Class
                | Kw::Function
                | Kw::Return,
            ) => self.pp_stmt_bail(),
            TokenKind::Ident { .. } => self.pp_ident_stmt(pp, lex, top, single),
            _ => {
                if self.pp_expr(pp, true).is_none() {
                    return Ok(false);
                }
                self.expect_semicolon()?;
                Ok(true)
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
    ) -> PResult<bool> {
        self.bump()?;
        if mode == BindMode::Var {
            self.has_var = true;
        }
        pp!(self.pp_var_decls(pp, lex, mode, false).map(|r| r.0));
        self.expect_semicolon()?;
        Ok(true)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_if(&mut self, pp: &mut PpState, lex: &mut SmallVec<[BoundName; 8]>) -> PResult<bool> {
        loop {
            self.bump()?;
            pp!(self.pp_paren_expr(pp));
            pp!(self.pp_stmt(pp, lex, false, true));
            if !self.eat_kw(Kw::Else)? {
                break;
            }
            if !self.at_kw(Kw::If) {
                pp!(self.pp_stmt(pp, lex, false, true));
                break;
            }
        }
        Ok(true)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_while(&mut self, pp: &mut PpState, lex: &mut SmallVec<[BoundName; 8]>) -> PResult<bool> {
        self.bump()?;
        pp!(self.pp_paren_expr(pp));
        self.ctx.in_loop += 1;
        let r = self.pp_stmt(pp, lex, false, true);
        self.ctx.in_loop -= 1;
        r
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_do_while(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
    ) -> PResult<bool> {
        self.bump()?;
        self.ctx.in_loop += 1;
        let r = self.pp_stmt(pp, lex, false, true);
        self.ctx.in_loop -= 1;
        pp!(r);
        self.expect_kw(Kw::While)?;
        pp!(self.pp_paren_expr(pp));
        let _ = self.eat_punct(Punct::Semicolon)?;
        Ok(true)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_return_throw(&mut self, pp: &mut PpState, is_throw: bool) -> PResult<bool> {
        self.bump()?;
        if is_throw {
            if self.cur.line_terminator_before || self.pp_expr(pp, true).is_none() {
                return Ok(false);
            }
        } else if !matches!(
            self.cur.kind,
            TokenKind::Punct(Punct::Semicolon | Punct::RBrace) | TokenKind::Eof
        ) && !self.cur.line_terminator_before
            && self.pp_expr(pp, true).is_none()
        {
            return Ok(false);
        }
        self.expect_semicolon()?;
        Ok(true)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_break_continue(&mut self, pp: &mut PpState, cont: bool) -> PResult<bool> {
        self.bump()?;
        if !self.cur.line_terminator_before && self.at_ident() {
            let token = self.cur;
            let has_escape = matches!(token.kind, TokenKind::Ident { has_escape: true });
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
    ) -> PResult<bool> {
        if self.at_contextual("let") && self.let_starts_declaration()? {
            if single {
                return Ok(false);
            }
            return self.pp_var_stmt(pp, lex, BindMode::Let);
        }
        let colon = ident_followed_by_colon(self.lexer.bytes, self.cur.span.end as usize);
        if colon == Some(true) {
            return self.pp_labeled(pp, lex);
        }
        let contextual =
            self.at_async_keyword() || self.at_contextual("using") || self.at_contextual("await");
        if colon.is_none() || contextual {
            let next = self.peek()?;
            if matches!(next.kind, TokenKind::Punct(Punct::Colon)) {
                return self.pp_labeled(pp, lex);
            }
            if self.at_async_keyword()
                && !next.line_terminator_before
                && matches!(next.kind, TokenKind::Keyword(Kw::Function))
            {
                if single {
                    return Ok(false);
                }
                self.bump()?;
                return self.pp_fn_decl(pp, lex, top, true);
            }
            if self.at_contextual("using")
                || (self.at_contextual("await")
                    && !next.line_terminator_before
                    && matches!(next.kind, TokenKind::Ident { has_escape: false })
                    && self.slice(next.span) == "using")
            {
                return Ok(false);
            }
        }
        if self.pp_expr(pp, true).is_none() {
            return Ok(false);
        }
        self.expect_semicolon()?;
        Ok(true)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_labeled(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
    ) -> PResult<bool> {
        let label_base = pp.labels.len();
        loop {
            let token = self.cur;
            let has_escape = matches!(token.kind, TokenKind::Ident { has_escape: true });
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
            let next_is_label = matches!(self.cur.kind, TokenKind::Ident { .. })
                && matches!(self.peek()?.kind, TokenKind::Punct(Punct::Colon));
            if !next_is_label {
                break;
            }
        }
        if matches!(
            self.cur.kind,
            TokenKind::Keyword(Kw::For | Kw::While | Kw::Do)
        ) {
            for entry in &mut pp.labels[label_base..] {
                entry.1 = true;
            }
        }
        let ok = self.pp_stmt(pp, lex, false, true);
        pp.labels.truncate(label_base);
        ok
    }

    fn pp_block(&mut self, pp: &mut PpState, extra: &[BoundName]) -> PResult<bool> {
        self.expect_punct(Punct::LBrace)?;
        let scope = self.push_lazy_scope();
        let var_start = pp.vars.len();
        let mut lex: SmallVec<[BoundName; 8]> = SmallVec::new();
        while !self.at_eof() && !self.at_punct(Punct::RBrace) {
            if !self.pp_stmt(pp, &mut lex, false, false)? {
                self.pop_lazy_scope(scope);
                return Ok(false);
            }
        }
        self.expect_punct(Punct::RBrace)?;
        check_lex(self.atoms, &lex, &pp.vars[var_start..], extra)?;
        self.pop_lazy_scope(scope);
        Ok(true)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_for(&mut self, pp: &mut PpState) -> PResult<bool> {
        self.bump()?;
        let for_await = if self.at_contextual("await") {
            if !self.ctx.allow_await {
                return Ok(false);
            }
            self.bump()?;
            true
        } else {
            false
        };
        self.expect_punct(Punct::LParen)?;
        let scope = self.push_lazy_scope();
        let mut hlex: SmallVec<[BoundName; 8]> = SmallVec::new();
        let mode = if self.eat_kw(Kw::Var)? {
            self.has_var = true;
            Some(BindMode::Var)
        } else if self.eat_kw(Kw::Const)? {
            Some(BindMode::Const)
        } else if self.at_contextual("let") && self.let_starts_declaration()? {
            self.bump()?;
            Some(BindMode::Let)
        } else {
            None
        };
        let (mut count, mut init, mut lhs) = (0u32, false, Lhs::Other);
        let head_start = self.cur.span;
        if let Some(m) = mode {
            let (ok, c, hi) = self.pp_var_decls(pp, &mut hlex, m, true)?;
            if !ok {
                self.pop_lazy_scope(scope);
                return Ok(false);
            }
            count = c;
            init = hi;
        } else if !self.at_punct(Punct::Semicolon) {
            let Some(l) = self.pp_expr(pp, false) else {
                self.pop_lazy_scope(scope);
                return Ok(false);
            };
            lhs = l;
        }
        let (is_in, is_of) = (self.at_kw(Kw::In), self.at_contextual("of"));
        if for_await && !is_of {
            self.pop_lazy_scope(scope);
            return Ok(false);
        }
        if is_in || is_of {
            let bad_async_of =
                is_of && mode.is_none() && lhs == Lhs::Ident && self.slice(head_start) == "async";
            if bad_async_of
                || (mode.is_some() && (count != 1 || init))
                || (mode.is_none()
                    && !(is_assignable_lhs(lhs, self.strict) || lhs == Lhs::Destruct))
            {
                self.pop_lazy_scope(scope);
                return Ok(false);
            }
            self.bump()?;
            let ok = if is_of {
                self.pp_assign(pp, true).is_some()
            } else {
                self.pp_expr(pp, true).is_some()
            };
            if !ok {
                self.pop_lazy_scope(scope);
                return Ok(false);
            }
        } else {
            if mode == Some(BindMode::Const) && !init {
                self.pop_lazy_scope(scope);
                return Ok(false);
            }
            self.expect_punct(Punct::Semicolon)?;
            if !self.at_punct(Punct::Semicolon) && self.pp_expr(pp, true).is_none() {
                self.pop_lazy_scope(scope);
                return Ok(false);
            }
            self.expect_punct(Punct::Semicolon)?;
            if !self.at_punct(Punct::RParen) && self.pp_expr(pp, true).is_none() {
                self.pop_lazy_scope(scope);
                return Ok(false);
            }
        }
        self.expect_punct(Punct::RParen)?;
        let var_start = pp.vars.len();
        self.ctx.in_loop += 1;
        let ok = self.pp_stmt(pp, &mut SmallVec::new(), false, true);
        self.ctx.in_loop -= 1;
        if !ok? {
            self.pop_lazy_scope(scope);
            return Ok(false);
        }
        check_lex(self.atoms, &hlex, &pp.vars[var_start..], &[])?;
        self.pop_lazy_scope(scope);
        Ok(true)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_switch(&mut self, pp: &mut PpState) -> PResult<bool> {
        self.bump()?;
        pp!(self.pp_paren_expr(pp));
        self.expect_punct(Punct::LBrace)?;
        let scope = self.push_lazy_scope();
        let var_start = pp.vars.len();
        let (mut lex, mut saw_def, mut ok) = (SmallVec::new(), false, true);
        self.ctx.in_switch += 1;
        while !self.at_eof() && !self.at_punct(Punct::RBrace) {
            if self.eat_kw(Kw::Case)? {
                if self.pp_expr(pp, true).is_none() {
                    ok = false;
                    break;
                }
                self.expect_punct(Punct::Colon)?;
            } else if self.eat_kw(Kw::Default)? {
                if saw_def {
                    ok = false;
                    break;
                }
                saw_def = true;
                self.expect_punct(Punct::Colon)?;
            } else if !self.pp_stmt(pp, &mut lex, false, false)? {
                ok = false;
                break;
            }
        }
        self.ctx.in_switch -= 1;
        if ok {
            self.expect_punct(Punct::RBrace)?;
            check_lex(self.atoms, &lex, &pp.vars[var_start..], &[])?;
        }
        self.pop_lazy_scope(scope);
        Ok(ok)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_try(&mut self, pp: &mut PpState) -> PResult<bool> {
        self.bump()?;
        pp!(self.pp_block(pp, &[]));
        let mut tail = false;
        if self.eat_kw(Kw::Catch)? {
            tail = true;
            let scope = self.push_lazy_scope();
            let mut param: SmallVec<[BoundName; 1]> = SmallVec::new();
            if self.eat_punct(Punct::LParen)? {
                if !self.at_ident() {
                    self.pop_lazy_scope(scope);
                    return Ok(false);
                }
                let pair = self.parse_binding_identifier(false)?;
                self.declare_lazy_name(pair.0);
                param.push(pair);
                self.expect_punct(Punct::RParen)?;
            }
            let ok = self.pp_block(pp, &param);
            self.pop_lazy_scope(scope);
            pp!(ok);
        }
        if self.eat_kw(Kw::Finally)? {
            tail = true;
            pp!(self.pp_block(pp, &[]));
        }
        Ok(tail)
    }

    fn pp_var_decls(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        mode: BindMode,
        in_for: bool,
    ) -> PResult<(bool, u32, bool)> {
        let (mut count, mut init) = (0u32, false);
        loop {
            count += 1;
            let is_pat = !self.at_ident();
            if !self.pp_pat(pp, lex, mode)? {
                return Ok((false, count, init));
            }
            if self.eat_punct(Punct::Assign)? {
                init = true;
                if self.pp_assign(pp, !in_for).is_none() {
                    return Ok((false, count, init));
                }
            } else if (is_pat || mode == BindMode::Const)
                && !(in_for && (self.at_kw(Kw::In) || self.at_contextual("of")))
            {
                return Ok((false, count, init));
            }
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        Ok((true, count, init))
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

    #[inline(always)]
    fn pp_pat_body(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        mode: BindMode,
    ) -> PResult<bool> {
        match self.cur.kind {
            TokenKind::Ident { .. } => {
                let (atom, span) =
                    self.parse_binding_identifier(matches!(mode, BindMode::Let | BindMode::Const))?;
                if mode == BindMode::Var {
                    self.declare_lazy_var(atom);
                    pp.vars.push(atom);
                } else {
                    self.declare_lazy_name(atom);
                    lex.push((atom, span));
                }
                Ok(true)
            }
            TokenKind::Punct(Punct::LBracket) => {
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
            TokenKind::Punct(Punct::LBrace) => {
                self.bump()?;
                while !self.at_punct(Punct::RBrace) && !self.at_eof() {
                    if self.eat_punct(Punct::Ellipsis)? {
                        pp!(self.pp_pat(pp, lex, mode));
                        break;
                    }
                    if self.at_ident()
                        && !matches!(self.peek()?.kind, TokenKind::Punct(Punct::Colon))
                    {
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
            TokenKind::Ident { .. } | TokenKind::Keyword(_) | TokenKind::BigInt => {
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
            TokenKind::Number { legacy_octal, .. } => {
                let s = self.bump()?;
                self.reject_legacy_octal(legacy_octal, s)?;
                Ok(true)
            }
            TokenKind::Punct(Punct::LBracket) => {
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
