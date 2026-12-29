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
                {
                    let sp = self.bump()?;
                    let _ = self.eat_punct(Punct::Semicolon)?;
                    dirs.push(sp);
                        self.apply_use_strict(&dirs)?;
                        had_use_strict = true;
                    }
                    continue;
                }
            }
            in_prologue = false;
                return Ok(None);
            }
        }
        check_lex(self.atoms, &lex, &pp.vars[var_start..], params)?;
        Ok(Some(had_use_strict))
    }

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
        }
        let res = self.pp_stmt_inner(pp, lex, top, single);
        self.pop_depth();
        res
    }

        }
    }

    #[optimize(size)]
    fn pp_stmt_inner(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        top: bool,
        single: bool,
        match self.cur.kind {
            }
            _ => {
                }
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
        if mode == BindMode::Var {
            self.has_var = true;
        }
    }

    #[inline(never)]
    #[optimize(size)]
        loop {
                break;
            }
            if !self.at_kw(Kw::If) {
                break;
            }
        }
    }

    #[inline(never)]
    #[optimize(size)]
        self.ctx.in_loop += 1;
        let r = self.pp_stmt(pp, lex, false, true);
        self.ctx.in_loop -= 1;
        r
    }

    #[inline(never)]
    #[optimize(size)]
        self.ctx.in_loop += 1;
        let r = self.pp_stmt(pp, lex, false, true);
        self.ctx.in_loop -= 1;
    }

    #[inline(never)]
    #[optimize(size)]
        if is_throw {
            }
        } else if !matches!(
            self.cur.kind,
        ) && !self.cur.line_terminator_before
        {
        }
    }

    #[inline(never)]
    #[optimize(size)]
        self.bump()?;
        if !self.cur.line_terminator_before && self.at_ident() {
            let token = self.cur;
            self.bump()?;
            let atom = self.intern_ident_span(token.span, has_escape)?;
            self.check_identifier_reference(atom, token.span, has_escape)?;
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
            }
        }
        if colon == Some(true) {
            return self.pp_labeled(pp, lex);
        }
        let contextual =
            self.at_async_keyword() || self.at_contextual("using") || self.at_contextual("await");
        if colon.is_none() || contextual {
                return self.pp_labeled(pp, lex);
            }
            if self.at_async_keyword()
                && !next.line_terminator_before
            {
                if single {
                }
                return self.pp_fn_decl(pp, lex, top, true);
            }
            if self.at_contextual("using")
                || (self.at_contextual("await")
                    && !next.line_terminator_before
            {
            }
        }
        }
    }

    #[inline(never)]
    #[optimize(size)]
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
    ) -> PResult<bool> {
        let label_base = pp.labels.len();
        loop {
            let token = self.cur;
            self.bump()?;
            let atom = self.intern_ident_span(token.span, has_escape)?;
            self.check_identifier_reference(atom, token.span, has_escape)?;
                pp.labels.truncate(label_base);
                let name = self.atom_text(atom);
                return Err(super::PError::syntax(
                    format!("Label '{name}' has already been declared"),
                    token.span,
                ));
            }
            self.expect_punct(Punct::Colon)?;
            pp.labels.push((atom, false));
            if !next_is_label {
                break;
            }
        }
            for entry in &mut pp.labels[label_base..] {
                entry.1 = true;
            }
        }
        let ok = self.pp_stmt(pp, lex, false, true);
        pp.labels.truncate(label_base);
    }

        let var_start = pp.vars.len();
        let mut lex: SmallVec<[BoundName; 8]> = SmallVec::new();
        while !self.at_eof() && !self.at_punct(Punct::RBrace) {
            }
        }
    }

    #[inline(never)]
    #[optimize(size)]
        let for_await = if self.at_contextual("await") {
            if !self.ctx.allow_await {
            }
            true
        } else {
            false
        };
        let mut hlex: SmallVec<[BoundName; 8]> = SmallVec::new();
            self.has_var = true;
            Some(BindMode::Var)
            Some(BindMode::Const)
        } else {
            None
        };
        let (mut count, mut init, mut lhs) = (0u32, false, Lhs::Other);
        let head_start = self.cur.span;
        if let Some(m) = mode {
            if !ok {
            }
            count = c;
            init = hi;
        } else if !self.at_punct(Punct::Semicolon) {
            };
            lhs = l;
        }
        let (is_in, is_of) = (self.at_kw(Kw::In), self.at_contextual("of"));
        if for_await && !is_of {
        }
        if is_in || is_of {
            if bad_async_of
                || (mode.is_some() && (count != 1 || init))
            {
            }
            let ok = if is_of {
            } else {
            };
            if !ok {
            }
        } else {
            if mode == Some(BindMode::Const) && !init {
            }
            }
            }
        }
        let var_start = pp.vars.len();
        self.ctx.in_loop += 1;
        let ok = self.pp_stmt(pp, &mut SmallVec::new(), false, true);
        self.ctx.in_loop -= 1;
        }
    }

    #[inline(never)]
    #[optimize(size)]
        let var_start = pp.vars.len();
        let (mut lex, mut saw_def, mut ok) = (SmallVec::new(), false, true);
        self.ctx.in_switch += 1;
        while !self.at_eof() && !self.at_punct(Punct::RBrace) {
                    ok = false;
                    break;
                }
                if saw_def {
                    ok = false;
                    break;
                }
                saw_def = true;
                ok = false;
                break;
            }
        }
        self.ctx.in_switch -= 1;
        if ok {
        }
    }

    #[inline(never)]
    #[optimize(size)]
        let mut tail = false;
            tail = true;
                if !self.at_ident() {
                }
                param.push(pair);
            }
        }
            tail = true;
        }
    }

    fn pp_var_decls(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        mode: BindMode,
        in_for: bool,
        let (mut count, mut init) = (0u32, false);
        loop {
            count += 1;
            let is_pat = !self.at_ident();
            }
                init = true;
                }
            } else if (is_pat || mode == BindMode::Const)
                && !(in_for && (self.at_kw(Kw::In) || self.at_contextual("of")))
            {
            }
                break;
            }
        }
    }

    #[optimize(size)]
    pub(super) fn pp_pat(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        mode: BindMode,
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

    ) -> PResult<bool> {
        match self.cur.kind {
            TokenKind::Ident | TokenKind::IdentEsc => self.pp_bind_ident(pp, lex, mode),
                self.bump()?;
                while !self.at_punct(Punct::RBracket) && !self.at_eof() {
                    if self.eat_punct(Punct::Comma)? {
                        continue;
                    }
                    let rest = self.eat_punct(Punct::Ellipsis)?;
                    pp!(self.pp_pat(pp, lex, mode));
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
                self.bump()?;
                while !self.at_punct(Punct::RBrace) && !self.at_eof() {
                    if self.eat_punct(Punct::Ellipsis)? {
                        self.pp_bind_ident(pp, lex, mode)?;
                        break;
                    }
                        pp!(self.pp_pat(pp, lex, mode));
                    } else {
                        pp!(self.pp_prop_key(pp));
                        self.expect_punct(Punct::Colon)?;
                        pp!(self.pp_pat(pp, lex, mode));
                    }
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
                let s = self.bump()?;
                self.reject_legacy_octal(legacy_octal, s)?;
                Ok(true)
            }
                self.bump()?;
                    return Ok(false);
                }
                self.expect_punct(Punct::RBracket)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }
}
