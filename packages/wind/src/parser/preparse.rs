// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Zero-AST preparser for deferred function bodies.

use memchr::memchr;
use smallvec::SmallVec;

use super::ast::{AstArena, Range};
use super::lexer::{Kw, LexerState, Punct, TokenKind, decode_string};
use super::pattern::{BoundName, FormalParams};
use super::skip_scan::is_immediately_invoked;
use super::{FuncContext, PResult, Parser, ScopeEnter};
use crate::atom::Atom;
use crate::error::Span;

pub(crate) enum PreparseOutcome {
    Skipped {
        had_use_strict: bool,
        body_span: Span,
    },
    Fallback,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Lhs {
    Ident,
    Eval,
    Arguments,
    Member,
    Destruct,
    Other,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum BindMode {
    Var,
    Let,
    Const,
    Param,
}

struct PpState {
    vars: SmallVec<[Atom; 16]>,
    labels: SmallVec<[(Atom, bool); 4]>,
}

struct FnSave {
    strict: bool,
    ctx: FuncContext,
    allow_in: bool,
    mentions_arguments: bool,
    mentions_new_target: bool,
    has_var: bool,
}

macro_rules! pp {
    ($e:expr) => {
        if !$e? {
            return Ok(false);
        }
    };
}

/// Returns true when the token at `start` is immediately preceded by `(` (skipping whitespace).
pub(crate) fn preceded_by_lparen(source: &str, start: u32) -> bool {
    let bytes = source.as_bytes();
    let mut i = start as usize;
    while i > 0 {
        i -= 1;
        match bytes[i] {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => continue,
            b'(' => return true,
            _ => return false,
        }
    }
    false
}

/// True when `bytes[start..start + count]` are all ASCII hex digits.
#[inline]
fn hex_span(bytes: &[u8], start: usize, count: usize) -> bool {
    bytes
        .get(start..start + count)
        .is_some_and(|s| s.iter().all(u8::is_ascii_hexdigit))
}

#[inline]
fn hex_digit(b: u8) -> u32 {
    match b {
        b'0'..=b'9' => u32::from(b - b'0'),
        b'a'..=b'f' => u32::from(b - b'a' + 10),
        _ => u32::from(b - b'A' + 10),
    }
}

/// Validates string/template escapes without allocating; invalid escapes bail out.
fn valid_escapes(bytes: &[u8], strict: bool) -> bool {
    let mut i = 0;
    while let Some(rel) = memchr(b'\\', &bytes[i..]) {
        i += rel + 1;
        let Some(&b) = bytes.get(i) else { return false };
        match b {
            b'x' => {
                if !hex_span(bytes, i + 1, 2) {
                    return false;
                }
                i += 3;
            }
            b'u' => {
                if bytes.get(i + 1) == Some(&b'{') {
                    let Some(close) = bytes.get(i + 2..).and_then(|r| memchr(b'}', r)) else {
                        return false;
                    };
                    let digits = &bytes[i + 2..i + 2 + close];
                    if digits.is_empty() {
                        return false;
                    }
                    let mut cp = 0u32;
                    for &d in digits {
                        if !d.is_ascii_hexdigit() {
                            return false;
                        }
                        cp = cp.saturating_mul(16).saturating_add(hex_digit(d));
                    }
                    if cp > 0x10FFFF {
                        return false;
                    }
                    i += close + 3;
                } else {
                    if !hex_span(bytes, i + 1, 4) {
                        return false;
                    }
                    i += 5;
                }
            }
            b'0' if strict && bytes.get(i + 1).is_some_and(u8::is_ascii_digit) => return false,
            b'1'..=b'9' if strict => return false,
            b'\r' if bytes.get(i + 1) == Some(&b'\n') => i += 2,
            _ => i += 1,
        }
    }
    true
}

/// Checks if `bytes[pos..]` starts with `=>` after horizontal whitespace; `None` needs `peek()`.
#[inline]
fn ident_is_arrow(bytes: &[u8], mut pos: usize) -> Option<bool> {
    while let Some(&b) = bytes.get(pos) {
        match b {
            b' ' | b'\t' | 0x0B | 0x0C => pos += 1,
            b'\n' | b'\r' => return Some(false),
            b'=' => return Some(bytes.get(pos + 1) == Some(&b'>')),
            b'/' | 0x80..=0xFF => return None,
            _ => return Some(false),
        }
    }
    Some(false)
}

/// Checks if `bytes[pos..]` starts with `:` after whitespace; `None` needs `peek()`.
#[inline]
fn ident_followed_by_colon(bytes: &[u8], mut pos: usize) -> Option<bool> {
    while let Some(&b) = bytes.get(pos) {
        match b {
            b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C => pos += 1,
            b':' => return Some(true),
            b'/' | 0x80..=0xFF => return None,
            _ => return Some(false),
        }
    }
    Some(false)
}

/// Checks if `(` at `open` closes right before `=>` without an intervening line terminator.
fn paren_is_arrow(bytes: &[u8], open: usize) -> Option<bool> {
    let (mut pos, mut depth) = (open, 0u32);
    while let Some(&b) = bytes.get(pos) {
        match b {
            b'(' => {
                depth += 1;
                pos += 1;
            }
            b')' => {
                depth = depth.saturating_sub(1);
                pos += 1;
                if depth == 0 {
                    while let Some(&w) = bytes.get(pos) {
                        match w {
                            b' ' | b'\t' | 0x0b | 0x0c => pos += 1,
                            b'\n' | b'\r' => return Some(false),
                            b'=' => return Some(bytes.get(pos + 1) == Some(&b'>')),
                            b'/' | 0x80..=0xFF => return None,
                            _ => return Some(false),
                        }
                    }
                    return Some(false);
                }
            }
            b'"' | b'\'' => {
                pos += 1;
                while let Some(&c) = bytes.get(pos) {
                    pos += 1;
                    if c == b {
                        break;
                    }
                    if c == b'\\' {
                        pos += 1;
                    }
                }
            }
            b'`' | b'/' => return None,
            _ => pos += 1,
        }
    }
    Some(false)
}

#[inline]
fn is_assignable_lhs(lhs: Lhs, strict: bool) -> bool {
    matches!(lhs, Lhs::Ident | Lhs::Member)
        || (!strict && matches!(lhs, Lhs::Eval | Lhs::Arguments))
}

#[inline]
fn is_binary_op(kind: TokenKind, allow_in: bool) -> bool {
    match kind {
        TokenKind::Punct(
            Punct::QuestionQuestion
            | Punct::OrOr
            | Punct::AndAnd
            | Punct::BitOr
            | Punct::BitXor
            | Punct::BitAnd
            | Punct::EqEq
            | Punct::Neq
            | Punct::EqEqEq
            | Punct::NeqEq
            | Punct::Lt
            | Punct::Le
            | Punct::Gt
            | Punct::Ge
            | Punct::Shl
            | Punct::Shr
            | Punct::Ushr
            | Punct::Plus
            | Punct::Minus
            | Punct::Star
            | Punct::Slash
            | Punct::Percent
            | Punct::StarStar,
        ) => true,
        TokenKind::Keyword(Kw::Instanceof) => true,
        TokenKind::Keyword(Kw::In) => allow_in,
        _ => false,
    }
}

fn check_lex(
    atoms: &crate::atom::AtomTable,
    lex: &[BoundName],
    vars: &[Atom],
    extra: &[BoundName],
) -> PResult<()> {
    for (i, &(atom, span)) in lex.iter().enumerate() {
        if lex[..i].iter().any(|&(o, _)| o == atom)
            || extra.iter().any(|&(o, _)| o == atom)
            || vars.contains(&atom)
        {
            return Err(super::messages::redeclared(atoms, atom, span));
        }
    }
    Ok(())
}

impl Parser<'_> {
    /// Attempts zero-AST preparsing of a function body, falling back to full parsing when needed.
    pub(crate) fn parse_or_preparse_body(
        &mut self,
        start: u32,
        is_async: bool,
        is_generator: bool,
        params: &FormalParams,
        name: Option<(Atom, Span)>,
        is_arrow: bool,
    ) -> PResult<(Range, bool, Span, bool)> {
        let min = self.preparse_min_bytes;
        let rem = self
            .source
            .len()
            .saturating_sub(self.cur.span.start as usize);
        if min == 0
            || self.decode_surrogates
            || is_async
            || is_generator
            || rem < min as usize
            || preceded_by_lparen(self.source, start)
        {
            let (body, strict, span) = self.parse_function_body_block()?;
            return Ok((body, strict, span, false));
        }
        let cp = self.checkpoint();
        match self.preparse_function_body(params, name, is_arrow)? {
            PreparseOutcome::Skipped {
                had_use_strict,
                body_span,
            } if body_span.end - body_span.start >= min
                && !is_immediately_invoked(self.source, body_span.end as usize)
                && !self.has_dynamic
                && !self.has_with
                && !self.has_direct_eval
                && !self.has_private =>
            {
                Ok((Range::EMPTY, had_use_strict, body_span, true))
            }
            _ => {
                self.restore_checkpoint(cp);
                let (body, strict, span) = self.parse_function_body_block()?;
                Ok((body, strict, span, false))
            }
        }
    }

    pub(crate) fn preparse_function_body(
        &mut self,
        params: &FormalParams,
        _name: Option<(Atom, Span)>,
        _is_arrow: bool,
    ) -> PResult<PreparseOutcome> {
        if !self.at_punct(Punct::LBrace) {
            return Ok(PreparseOutcome::Fallback);
        }
        let open = self.bump()?;
        self.var_scopes.push();
        let mut pp = PpState {
            vars: SmallVec::new(),
            labels: SmallVec::new(),
        };
        let Some(had_use_strict) = self.pp_body_stmts(&mut pp, &params.names)? else {
            return Ok(PreparseOutcome::Fallback);
        };
        let close = self.expect_punct(Punct::RBrace)?;
        Ok(PreparseOutcome::Skipped {
            had_use_strict,
            body_span: Span::new(open.start, close.end),
        })
    }

    #[optimize(size)]
    fn pp_body_stmts(&mut self, pp: &mut PpState, params: &[BoundName]) -> PResult<Option<bool>> {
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
                        if !self.strict {
                            for &d in &dirs {
                                let inner = &self.source.as_bytes()
                                    [d.start as usize + 1..d.end as usize - 1];
                                if !valid_escapes(inner, true) {
                                    let _ = decode_string(
                                        &mut AstArena::new(),
                                        self.source,
                                        d,
                                        true,
                                        false,
                                    )?;
                                }
                            }
                            self.strict = true;
                            self.ctx.yield_reserved = true;
                        }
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

    fn pp_stmt(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        top: bool,
        single: bool,
    ) -> PResult<bool> {
        if self.push_depth(self.cur.span).is_err() {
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
        let ok = self.pp_expr(pp, true)?.is_some();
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
                if self.pp_expr(pp, true)?.is_none() {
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
            if self.cur.line_terminator_before || self.pp_expr(pp, true)?.is_none() {
                return Ok(false);
            }
        } else if !matches!(
            self.cur.kind,
            TokenKind::Punct(Punct::Semicolon | Punct::RBrace) | TokenKind::Eof
        ) && !self.cur.line_terminator_before
            && self.pp_expr(pp, true)?.is_none()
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
            let found = pp.labels.iter().rev().find(|&&(a, _)| a == atom);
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
        if self.pp_expr(pp, true)?.is_none() {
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
            if pp.labels.iter().any(|&(a, _)| a == atom) {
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
            let Some(l) = self.pp_expr(pp, false)? else {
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
                || (mode.is_none() && !matches!(lhs, Lhs::Ident | Lhs::Member))
            {
                self.pop_lazy_scope(scope);
                return Ok(false);
            }
            self.bump()?;
            let ok = if is_of {
                self.pp_assign(pp, true)?.is_some()
            } else {
                self.pp_expr(pp, true)?.is_some()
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
            if !self.at_punct(Punct::Semicolon) && self.pp_expr(pp, true)?.is_none() {
                self.pop_lazy_scope(scope);
                return Ok(false);
            }
            self.expect_punct(Punct::Semicolon)?;
            if !self.at_punct(Punct::RParen) && self.pp_expr(pp, true)?.is_none() {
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
                if self.pp_expr(pp, true)?.is_none() {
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
                if self.pp_assign(pp, !in_for)?.is_none() {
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
    fn pp_pat(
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
                    if !rest
                        && self.eat_punct(Punct::Assign)?
                        && self.pp_assign(pp, true)?.is_none()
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
                    if self.eat_punct(Punct::Assign)? && self.pp_assign(pp, true)?.is_none() {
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

    fn pp_prop_key(&mut self, pp: &mut PpState) -> PResult<bool> {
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
                if self.pp_assign(pp, true)?.is_none() {
                    return Ok(false);
                }
                self.expect_punct(Punct::RBracket)?;
                Ok(true)
            }
            _ => Ok(false),
        }
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_fn_decl(
        &mut self,
        pp: &mut PpState,
        lex: &mut SmallVec<[BoundName; 8]>,
        top: bool,
        is_async: bool,
    ) -> PResult<bool> {
        self.expect_kw(Kw::Function)?;
        let is_generator = self.eat_punct(Punct::Star)?;
        if !self.at_ident() {
            return Ok(false);
        }
        let (atom, span) = self.parse_binding_identifier(false)?;
        self.declare_lazy_name(atom);
        if top {
            self.has_var = true;
            pp.vars.push(atom);
        } else {
            lex.push((atom, span));
        }
        self.pp_nested_fn(
            pp,
            ScopeEnter::new(self.strict, is_async, is_generator),
            Some((atom, span)),
            false,
            false,
            0,
        )
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_fn_expr(&mut self, pp: &mut PpState, is_async: bool) -> PResult<Option<Lhs>> {
        self.expect_kw(Kw::Function)?;
        let is_generator = self.eat_punct(Punct::Star)?;
        Ok(self
            .pp_nested_fn(
                pp,
                ScopeEnter::new(self.strict, is_async, is_generator),
                None,
                true,
                false,
                0,
            )?
            .then_some(Lhs::Other))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_class(
        &mut self,
        pp: &mut PpState,
        decl_lex: Option<&mut SmallVec<[BoundName; 8]>>,
    ) -> PResult<bool> {
        self.expect_kw(Kw::Class)?;
        let saved_strict = self.strict;
        self.strict = true;
        let name = if self.at_ident() {
            let pair = self.parse_binding_identifier(false)?;
            if let Some(lex) = decl_lex {
                self.declare_lazy_name(pair.0);
                lex.push(pair);
            }
            Some(pair)
        } else if decl_lex.is_some() {
            self.strict = saved_strict;
            return Ok(false);
        } else {
            None
        };
        let scope = self.push_lazy_scope();
        if let Some((a, _)) = name {
            self.declare_lazy_name(a);
        }
        let derived = if self.eat_kw(Kw::Extends)? {
            if self.pp_postfix(pp, false)?.is_none() {
                self.pop_lazy_scope(scope);
                self.strict = saved_strict;
                return Ok(false);
            }
            true
        } else {
            false
        };
        let ok = if self.eat_punct(Punct::LBrace)? {
            self.pp_class_body(pp, derived)
        } else {
            Ok(false)
        };
        self.pop_lazy_scope(scope);
        self.strict = saved_strict;
        ok
    }

    #[optimize(size)]
    fn pp_class_body(&mut self, pp: &mut PpState, derived: bool) -> PResult<bool> {
        let mut saw_ctor = false;
        let stop = |k: TokenKind| {
            matches!(
                k,
                TokenKind::Punct(Punct::LParen | Punct::Assign | Punct::Semicolon | Punct::RBrace)
            )
        };
        while !self.at_punct(Punct::RBrace) && !self.at_eof() {
            if self.eat_punct(Punct::Semicolon)? {
                continue;
            }
            let is_static = self.at_contextual("static") && !stop(self.peek()?.kind);
            if is_static {
                self.bump()?;
                if self.at_punct(Punct::LBrace) {
                    pp!(self.pp_static_block(pp));
                    continue;
                }
            }
            if matches!(self.cur.kind, TokenKind::PrivateIdent { .. })
                || (self.at_contextual("accessor")
                    && !self.peek()?.line_terminator_before
                    && !stop(self.peek()?.kind))
            {
                return Ok(false);
            }
            let (mut is_async, mut is_gen) = (false, false);
            if self.at_async_keyword()
                && !self.peek()?.line_terminator_before
                && !stop(self.peek()?.kind)
            {
                self.bump()?;
                is_async = true;
                is_gen = self.eat_punct(Punct::Star)?;
            }
            let acc = if !is_async && !stop(self.peek()?.kind) {
                if self.at_contextual("get") {
                    self.bump()?;
                    1u8
                } else if self.at_contextual("set") {
                    self.bump()?;
                    2u8
                } else {
                    0u8
                }
            } else {
                0u8
            };
            if !is_async && acc == 0 && self.eat_punct(Punct::Star)? {
                is_gen = true;
            }
            if matches!(self.cur.kind, TokenKind::PrivateIdent { .. }) {
                return Ok(false);
            }
            let is_name_tok = matches!(
                self.cur.kind,
                TokenKind::Ident { has_escape: false } | TokenKind::String
            );
            let key_is_ctor = is_name_tok
                && matches!(
                    self.slice(self.cur.span),
                    "constructor" | "\"constructor\"" | "'constructor'"
                );
            let key_is_proto = is_static
                && is_name_tok
                && matches!(
                    self.slice(self.cur.span),
                    "prototype" | "\"prototype\"" | "'prototype'"
                );
            if key_is_proto {
                return Ok(false);
            }
            let is_ctor = !is_static && key_is_ctor;
            pp!(self.pp_prop_key(pp));
            if is_async || is_gen || acc != 0 || self.at_punct(Punct::LParen) {
                if !self.at_punct(Punct::LParen) {
                    return Ok(false);
                }
                if is_ctor {
                    if saw_ctor || acc != 0 || is_async || is_gen {
                        return Ok(false);
                    }
                    saw_ctor = true;
                }
                let enter = ScopeEnter {
                    allow_super: true,
                    allow_super_call: is_ctor && derived,
                    ..ScopeEnter::new(true, is_async, is_gen)
                };
                pp!(self.pp_nested_fn(pp, enter, None, false, false, acc));
            } else {
                if key_is_ctor {
                    return Ok(false);
                }
                if self.eat_punct(Punct::Assign)? {
                    let save = self.save_fn();
                    self.ctx.class_init = true;
                    self.ctx.in_function = true;
                    self.ctx.allow_super = true;
                    self.ctx.allow_super_call = false;
                    self.ctx.allow_await = false;
                    self.ctx.await_reserved = self.is_module;
                    self.ctx.in_generator = false;
                    self.ctx.yield_reserved = true;
                    let scope = self.push_lazy_scope();
                    self.declare_lazy_specials(false);
                    let ok = self.pp_assign(pp, true)?.is_some();
                    self.pop_lazy_scope(scope);
                    self.restore_fn(save, false);
                    if !ok {
                        return Ok(false);
                    }
                }
                self.expect_semicolon()?;
            }
        }
        self.expect_punct(Punct::RBrace)?;
        Ok(true)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_static_block(&mut self, pp: &mut PpState) -> PResult<bool> {
        let save = self.save_fn();
        let saved_labels = std::mem::take(&mut pp.labels);
        let fn_depth = self.lazy_depth;
        self.enter_lazy_scope();
        self.declare_lazy_specials(false);
        self.mentions_arguments = false;
        self.mentions_new_target = false;
        self.has_var = false;
        self.allow_in = true;
        self.ctx = FuncContext {
            in_function: true,
            class_init: true,
            allow_super: true,
            await_reserved: true,
            yield_reserved: true,
            ..FuncContext::default()
        };
        let body_depth = self.lazy_depth;
        self.push_lazy_body_scope();
        let var_start = pp.vars.len();
        self.expect_punct(Punct::LBrace)?;
        let mut lex: SmallVec<[BoundName; 8]> = SmallVec::new();
        let mut ok = true;
        while !self.at_eof() && !self.at_punct(Punct::RBrace) {
            if !self.pp_stmt(pp, &mut lex, true, false)? {
                ok = false;
                break;
            }
        }
        if ok {
            self.expect_punct(Punct::RBrace)?;
            check_lex(self.atoms, &lex, &pp.vars[var_start..], &[])?;
        }
        for &a in &pp.vars[var_start..] {
            self.declare_lazy_name(a);
        }
        pp.vars.truncate(var_start);
        pp.labels = saved_labels;
        self.pop_lazy_scope(body_depth);
        self.pop_lazy_scope(fn_depth);
        self.restore_fn(save, false);
        Ok(ok)
    }

    fn save_fn(&mut self) -> FnSave {
        FnSave {
            strict: self.strict,
            ctx: self.ctx,
            allow_in: self.allow_in,
            mentions_arguments: self.mentions_arguments,
            mentions_new_target: self.mentions_new_target,
            has_var: self.has_var,
        }
    }

    fn restore_fn(&mut self, s: FnSave, is_arrow: bool) {
        let (ma, mnt) = (self.mentions_arguments, self.mentions_new_target);
        self.strict = s.strict;
        self.ctx = s.ctx;
        self.allow_in = s.allow_in;
        self.has_var = s.has_var;
        self.mentions_arguments = s.mentions_arguments || (is_arrow && ma);
        self.mentions_new_target = s.mentions_new_target || (is_arrow && mnt);
    }

    #[optimize(size)]
    fn pp_nested_fn(
        &mut self,
        pp: &mut PpState,
        enter: ScopeEnter,
        mut own: Option<(Atom, Span)>,
        parse_expr_name: bool,
        is_arrow: bool,
        acc: u8,
    ) -> PResult<bool> {
        let save = self.save_fn();
        let saved_labels = std::mem::take(&mut pp.labels);
        let fn_depth = self.lazy_depth;
        self.enter_lazy_scope();
        if !is_arrow {
            self.declare_lazy_specials(true);
        }
        if let Some((a, _)) = own {
            self.declare_lazy_name(a);
        }
        self.mentions_arguments = false;
        self.mentions_new_target = false;
        self.has_var = false;
        self.strict = enter.strict;
        self.allow_in = true;
        self.ctx = FuncContext {
            in_function: !is_arrow || save.ctx.in_function,
            class_init: is_arrow && save.ctx.class_init,
            in_generator: false,
            allow_await: false,
            await_reserved: if is_arrow {
                enter.is_async || save.ctx.await_reserved
            } else {
                enter.is_async || self.is_module
            },
            yield_reserved: if is_arrow {
                save.ctx.yield_reserved || save.ctx.in_generator
            } else {
                enter.strict || enter.is_generator
            },
            allow_super: if is_arrow {
                save.ctx.allow_super
            } else {
                enter.allow_super
            },
            allow_super_call: if is_arrow {
                save.ctx.allow_super_call
            } else {
                enter.allow_super_call
            },
            in_arrow: is_arrow,
            allow_return: true,
            ..FuncContext::default()
        };
        if parse_expr_name && self.at_ident() {
            let pair = self.parse_binding_identifier(false)?;
            self.declare_lazy_name(pair.0);
            own = Some(pair);
        }
        let (mut pnames, mut simple, mut rest) = (SmallVec::new(), true, false);
        let mut ok = self.pp_params(pp, &mut pnames, &mut simple, &mut rest, is_arrow)?;
        if (acc == 1 && !pnames.is_empty()) || (acc == 2 && (pnames.len() != 1 || rest)) {
            ok = false;
        }
        self.ctx.in_generator = !is_arrow && enter.is_generator;
        self.ctx.allow_await = enter.is_async;
        if is_arrow {
            self.ctx.await_reserved = enter.is_async || self.is_module;
            self.ctx.yield_reserved = self.strict;
        }
        let body_depth = self.lazy_depth;
        self.push_lazy_body_scope();
        let var_start = pp.vars.len();
        let mut bok = ok;
        if bok {
            if is_arrow && !self.at_punct(Punct::LBrace) {
                bok = self.pp_assign(pp, save.allow_in)?.is_some();
            } else if self.eat_punct(Punct::LBrace)? {
                if let Some(hs) = self.pp_body_stmts(pp, &pnames)? {
                    if hs && !simple {
                        bok = false;
                    }
                    if bok {
                        self.expect_punct(Punct::RBrace)?;
                    }
                } else {
                    bok = false;
                }
            } else {
                bok = false;
            }
        }
        if bok
            && (is_arrow || self.strict || !simple)
            && self.check_duplicate_names(&pnames, self.cur.span).is_err()
        {
            bok = false;
        }
        if bok && self.strict {
            for &(a, sp) in &pnames {
                if self.check_strict_binding_name(a, sp).is_err() {
                    bok = false;
                    break;
                }
            }
            if let Some((a, sp)) = own
                && self.check_strict_binding_name(a, sp).is_err()
            {
                bok = false;
            }
        }
        for &a in &pp.vars[var_start..] {
            self.declare_lazy_name(a);
        }
        pp.vars.truncate(var_start);
        pp.labels = saved_labels;
        self.pop_lazy_scope(body_depth);
        self.pop_lazy_scope(fn_depth);
        self.restore_fn(save, is_arrow);
        Ok(bok)
    }

    #[optimize(size)]
    fn pp_params(
        &mut self,
        pp: &mut PpState,
        names: &mut SmallVec<[BoundName; 8]>,
        simple: &mut bool,
        had_rest: &mut bool,
        is_arrow: bool,
    ) -> PResult<bool> {
        if is_arrow && self.at_ident() {
            let pair = self.parse_binding_identifier(false)?;
            self.declare_lazy_name(pair.0);
            names.push(pair);
            return Ok(!self.cur.line_terminator_before && self.eat_punct(Punct::Arrow)?);
        }
        self.expect_punct(Punct::LParen)?;
        while !self.at_punct(Punct::RParen) && !self.at_eof() {
            let rest = self.eat_punct(Punct::Ellipsis)?;
            if rest {
                *had_rest = true;
            }
            if rest || !self.at_ident() {
                *simple = false;
            }
            pp!(self.pp_pat(pp, names, BindMode::Param));
            if !rest && self.eat_punct(Punct::Assign)? {
                *simple = false;
                if self.pp_assign(pp, true)?.is_none() {
                    return Ok(false);
                }
            }
            if rest || !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        self.expect_punct(Punct::RParen)?;
        Ok(!is_arrow || (!self.cur.line_terminator_before && self.eat_punct(Punct::Arrow)?))
    }

    #[inline]
    fn pp_expr(&mut self, pp: &mut PpState, allow_in: bool) -> PResult<Option<Lhs>> {
        let Some(mut lhs) = self.pp_assign(pp, allow_in)? else {
            return self.pp_expr_bail();
        };
        while self.eat_punct(Punct::Comma)? {
            if self.pp_assign(pp, allow_in)?.is_none() {
                return self.pp_expr_bail();
            }
            lhs = Lhs::Other;
        }
        Ok(Some(lhs))
    }

    #[inline]
    fn pp_assign(&mut self, pp: &mut PpState, allow_in: bool) -> PResult<Option<Lhs>> {
        if self.push_depth(self.cur.span).is_err() {
            return self.pp_expr_bail();
        }
        let res = self.pp_assign_inner(pp, allow_in);
        self.pop_depth();
        res
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn pp_expr_bail(&self) -> PResult<Option<Lhs>> {
        Ok(None)
    }

    /// Parses an arrow or yield if present; `None` means neither starts here.
    fn pp_try_arrow_or_yield(
        &mut self,
        pp: &mut PpState,
        allow_in: bool,
    ) -> PResult<Option<Option<Lhs>>> {
        if self.at_ident() {
            let arrow_ahead = match ident_is_arrow(self.lexer.bytes, self.cur.span.end as usize) {
                Some(ahead) => ahead,
                None => {
                    let next = self.peek()?;
                    matches!(next.kind, TokenKind::Punct(Punct::Arrow))
                        && !next.line_terminator_before
                }
            };
            if arrow_ahead {
                let enter = ScopeEnter {
                    is_arrow: true,
                    ..ScopeEnter::new(self.strict, false, false)
                };
                return Ok(Some(
                    self.pp_nested_fn(pp, enter, None, false, true, 0)?
                        .then_some(Lhs::Other),
                ));
            }
            if self.at_async_keyword() {
                return self.pp_try_async_arrow(pp);
            }
            if self.ctx.in_generator && self.at_contextual("yield") {
                return self.pp_yield_expr(pp, allow_in);
            }
        } else if self.at_punct(Punct::LParen) {
            match paren_is_arrow(self.lexer.bytes, self.cur.span.start as usize) {
                Some(true) => {
                    let enter = ScopeEnter {
                        is_arrow: true,
                        ..ScopeEnter::new(self.strict, false, false)
                    };
                    return Ok(Some(
                        self.pp_nested_fn(pp, enter, None, false, true, 0)?
                            .then_some(Lhs::Other),
                    ));
                }
                None => return Ok(Some(None)),
                Some(false) => {}
            }
        }
        Ok(None)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_try_async_arrow(&mut self, pp: &mut PpState) -> PResult<Option<Option<Lhs>>> {
        let next = self.peek()?;
        if next.line_terminator_before {
            return Ok(None);
        }
        if matches!(next.kind, TokenKind::Ident { .. }) {
            self.bump()?;
            let enter = ScopeEnter {
                is_arrow: true,
                ..ScopeEnter::new(self.strict, true, false)
            };
            return Ok(Some(
                self.pp_nested_fn(pp, enter, None, false, true, 0)?
                    .then_some(Lhs::Other),
            ));
        }
        if matches!(next.kind, TokenKind::Punct(Punct::LParen)) {
            match paren_is_arrow(self.lexer.bytes, next.span.start as usize) {
                Some(true) => {
                    self.bump()?;
                    let enter = ScopeEnter {
                        is_arrow: true,
                        ..ScopeEnter::new(self.strict, true, false)
                    };
                    return Ok(Some(
                        self.pp_nested_fn(pp, enter, None, false, true, 0)?
                            .then_some(Lhs::Other),
                    ));
                }
                None => return Ok(Some(None)),
                Some(false) => {}
            }
        }
        Ok(None)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_yield_expr(&mut self, pp: &mut PpState, allow_in: bool) -> PResult<Option<Option<Lhs>>> {
        self.bump()?;
        if !self.cur.line_terminator_before {
            if self.eat_punct(Punct::Star)? {
                return Ok(Some(self.pp_assign(pp, allow_in)?.map(|_| Lhs::Other)));
            }
            if self.token_starts_expression() {
                return Ok(Some(self.pp_assign(pp, allow_in)?.map(|_| Lhs::Other)));
            }
        }
        Ok(Some(Some(Lhs::Other)))
    }

    fn pp_assign_inner(&mut self, pp: &mut PpState, allow_in: bool) -> PResult<Option<Lhs>> {
        if let Some(res) = self.pp_try_arrow_or_yield(pp, allow_in)? {
            return Ok(res);
        }
        let Some(mut lhs) = self.pp_binary(pp, allow_in)? else {
            return self.pp_expr_bail();
        };
        let mut was_cond = false;
        while self.eat_punct(Punct::Question)? {
            was_cond = true;
            if self.pp_assign(pp, true)?.is_none() {
                return self.pp_expr_bail();
            }
            self.expect_punct(Punct::Colon)?;
            if let Some(res) = self.pp_try_arrow_or_yield(pp, allow_in)? {
                return Ok(res);
            }
            let Some(next) = self.pp_binary(pp, allow_in)? else {
                return self.pp_expr_bail();
            };
            lhs = next;
        }
        if matches!(
            self.cur.kind,
            TokenKind::Punct(
                Punct::Assign
                    | Punct::PlusAssign
                    | Punct::MinusAssign
                    | Punct::StarAssign
                    | Punct::SlashAssign
                    | Punct::PercentAssign
                    | Punct::StarStarAssign
                    | Punct::ShlAssign
                    | Punct::ShrAssign
                    | Punct::UshrAssign
                    | Punct::BitAndAssign
                    | Punct::BitOrAssign
                    | Punct::BitXorAssign
                    | Punct::AndAndAssign
                    | Punct::OrOrAssign
                    | Punct::NullishAssign
            )
        ) {
            if !is_assignable_lhs(lhs, self.strict) {
                return self.pp_expr_bail();
            }
            self.bump()?;
            return Ok(self.pp_assign(pp, allow_in)?.map(|_| Lhs::Other));
        }
        Ok(Some(if was_cond { Lhs::Other } else { lhs }))
    }

    #[inline]
    fn pp_binary(&mut self, pp: &mut PpState, allow_in: bool) -> PResult<Option<Lhs>> {
        let (Some(lhs), unary) = self.pp_unary(pp)? else {
            return self.pp_expr_bail();
        };
        if !is_binary_op(self.cur.kind, allow_in) {
            return Ok(Some(lhs));
        }
        self.pp_binary_rest(pp, allow_in, unary)
    }

    #[inline(never)]
    fn pp_binary_rest(
        &mut self,
        pp: &mut PpState,
        allow_in: bool,
        mut unary: bool,
    ) -> PResult<Option<Lhs>> {
        let (mut nullish, mut logic) = (false, false);
        loop {
            match self.cur.kind {
                TokenKind::Punct(Punct::StarStar) if unary => return self.pp_expr_bail(),
                TokenKind::Punct(Punct::QuestionQuestion) => {
                    if logic {
                        return self.pp_expr_bail();
                    }
                    nullish = true;
                }
                TokenKind::Punct(Punct::AndAnd | Punct::OrOr) => {
                    if nullish {
                        return self.pp_expr_bail();
                    }
                    logic = true;
                }
                _ => {}
            }
            self.bump()?;
            let (Some(_), u) = self.pp_unary(pp)? else {
                return self.pp_expr_bail();
            };
            unary = u;
            if !is_binary_op(self.cur.kind, allow_in) {
                return Ok(Some(Lhs::Other));
            }
        }
    }

    #[inline]
    fn pp_unary(&mut self, pp: &mut PpState) -> PResult<(Option<Lhs>, bool)> {
        match self.cur.kind {
            TokenKind::Punct(Punct::Plus | Punct::Minus | Punct::Tilde | Punct::Not)
            | TokenKind::Keyword(Kw::Typeof | Kw::Void) => return self.pp_unary_prefix(pp),
            TokenKind::Keyword(Kw::Delete) => return self.pp_unary_delete(pp),
            TokenKind::Punct(Punct::PlusPlus | Punct::MinusMinus) => {
                return self.pp_unary_update(pp);
            }
            _ => {}
        }
        if self.ctx.allow_await && self.at_contextual("await") {
            return self.pp_unary_prefix(pp);
        }
        let Some(lhs) = self.pp_postfix(pp, false)? else {
            return Ok((None, false));
        };
        if matches!(
            self.cur.kind,
            TokenKind::Punct(Punct::PlusPlus | Punct::MinusMinus)
        ) && !self.cur.line_terminator_before
        {
            if !is_assignable_lhs(lhs, self.strict) {
                return Ok((None, false));
            }
            self.bump()?;
            return Ok((Some(Lhs::Other), false));
        }
        Ok((Some(lhs), false))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_unary_prefix(&mut self, pp: &mut PpState) -> PResult<(Option<Lhs>, bool)> {
        self.bump()?;
        Ok((self.pp_unary(pp)?.0.map(|_| Lhs::Other), true))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_unary_delete(&mut self, pp: &mut PpState) -> PResult<(Option<Lhs>, bool)> {
        self.bump()?;
        let (Some(i), _) = self.pp_unary(pp)? else {
            return Ok((None, true));
        };
        let ok = !(self.strict && matches!(i, Lhs::Ident | Lhs::Eval | Lhs::Arguments));
        Ok((ok.then_some(Lhs::Other), true))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_unary_update(&mut self, pp: &mut PpState) -> PResult<(Option<Lhs>, bool)> {
        self.bump()?;
        let (Some(i), _) = self.pp_unary(pp)? else {
            return Ok((None, true));
        };
        Ok((
            is_assignable_lhs(i, self.strict).then_some(Lhs::Other),
            true,
        ))
    }

    fn pp_postfix(&mut self, pp: &mut PpState, in_new: bool) -> PResult<Option<Lhs>> {
        let Some(mut lhs) = self.pp_primary(pp)? else {
            return self.pp_expr_bail();
        };
        loop {
            match self.cur.kind {
                TokenKind::Punct(Punct::Dot) => {
                    self.bump()?;
                    if !matches!(
                        self.cur.kind,
                        TokenKind::Ident { .. } | TokenKind::Keyword(_)
                    ) {
                        return self.pp_expr_bail();
                    }
                    self.bump()?;
                    lhs = Lhs::Member;
                }
                TokenKind::Punct(Punct::QuestionDot) => {
                    if !self.pp_optional_chain(pp, in_new)? {
                        return self.pp_expr_bail();
                    }
                    lhs = Lhs::Other;
                }
                TokenKind::Punct(Punct::LBracket) => {
                    self.bump()?;
                    if self.pp_expr(pp, true)?.is_none() {
                        return self.pp_expr_bail();
                    }
                    self.expect_punct(Punct::RBracket)?;
                    lhs = Lhs::Member;
                }
                TokenKind::Punct(Punct::LParen) => {
                    if lhs == Lhs::Eval {
                        return self.pp_expr_bail();
                    }
                    self.bump()?;
                    if !self.pp_args(pp)? {
                        return self.pp_expr_bail();
                    }
                    lhs = Lhs::Other;
                }
                TokenKind::TemplateNoSub | TokenKind::TemplateHead => {
                    if !self.pp_template(pp, true)? {
                        return self.pp_expr_bail();
                    }
                    lhs = Lhs::Other;
                }
                _ => return Ok(Some(lhs)),
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn pp_optional_chain(&mut self, pp: &mut PpState, in_new: bool) -> PResult<bool> {
        if in_new {
            return Ok(false);
        }
        self.bump()?;
        if self.eat_punct(Punct::LBracket)? {
            if self.pp_expr(pp, true)?.is_none() {
                return Ok(false);
            }
            self.expect_punct(Punct::RBracket)?;
        } else if self.eat_punct(Punct::LParen)? {
            if !self.pp_args(pp)? {
                return Ok(false);
            }
        } else if matches!(
            self.cur.kind,
            TokenKind::Ident { .. } | TokenKind::Keyword(_)
        ) {
            self.bump()?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    #[inline]
    fn pp_args(&mut self, pp: &mut PpState) -> PResult<bool> {
        loop {
            if self.at_punct(Punct::RParen) {
                self.bump()?;
                return Ok(true);
            }
            if self.at_eof() {
                break;
            }
            let _ = self.eat_punct(Punct::Ellipsis)?;
            if self.pp_assign(pp, true)?.is_none() {
                return Ok(false);
            }
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        self.expect_punct(Punct::RParen)?;
        Ok(true)
    }

    fn pp_primary(&mut self, pp: &mut PpState) -> PResult<Option<Lhs>> {
        match self.cur.kind {
            TokenKind::Number { legacy_octal, .. } => {
                let sp = self.bump()?;
                self.reject_legacy_octal(legacy_octal, sp)?;
                Ok(Some(Lhs::Other))
            }
            TokenKind::BigInt | TokenKind::Keyword(Kw::True | Kw::False | Kw::Null) => {
                self.bump()?;
                Ok(Some(Lhs::Other))
            }
            TokenKind::String => {
                let sp = self.bump()?;
                if valid_escapes(
                    &self.source.as_bytes()[sp.start as usize + 1..sp.end as usize - 1],
                    self.strict,
                ) {
                    return Ok(Some(Lhs::Other));
                }
                self.pp_expr_bail()
            }
            TokenKind::TemplateNoSub | TokenKind::TemplateHead => {
                Ok(self.pp_template(pp, false)?.then_some(Lhs::Other))
            }
            TokenKind::Punct(Punct::Slash | Punct::SlashAssign) => self.pp_regexp(),
            TokenKind::Keyword(Kw::This) => {
                self.bump()?;
                let a = self.atoms.intern("this");
                self.note_lazy_ref(a);
                Ok(Some(Lhs::Other))
            }
            TokenKind::Keyword(Kw::Super) => self.pp_super(),
            TokenKind::Keyword(Kw::New) => self.pp_new(pp),
            TokenKind::Keyword(Kw::Function) => self.pp_fn_expr(pp, false),
            TokenKind::Keyword(Kw::Class) => Ok(self.pp_class(pp, None)?.then_some(Lhs::Other)),
            TokenKind::Ident { has_escape } => {
                if self.at_async_keyword() {
                    let next = self.peek()?;
                    if !next.line_terminator_before
                        && matches!(next.kind, TokenKind::Keyword(Kw::Function))
                    {
                        self.bump()?;
                        return self.pp_fn_expr(pp, true);
                    }
                }
                let sp = self.bump()?;
                let atom = self.intern_ident_span(sp, has_escape)?;
                self.check_identifier_reference(atom, sp, has_escape)?;
                self.note_lazy_ref(atom);
                let t = self.token_identifier_text(atom, sp, has_escape);
                Ok(Some(if t == "eval" {
                    Lhs::Eval
                } else if t == "arguments" {
                    Lhs::Arguments
                } else {
                    Lhs::Ident
                }))
            }
            TokenKind::Punct(Punct::LParen) => {
                self.bump()?;
                if self.at_punct(Punct::RParen) {
                    return self.pp_expr_bail();
                }
                let Some(inner) = self.pp_expr(pp, true)? else {
                    return self.pp_expr_bail();
                };
                self.expect_punct(Punct::RParen)?;
                Ok(Some(if inner == Lhs::Eval {
                    Lhs::Eval
                } else {
                    Lhs::Other
                }))
            }
            TokenKind::Punct(Punct::LBracket) => self.pp_array(pp),
            TokenKind::Punct(Punct::LBrace) => self.pp_object(pp),
            _ => self.pp_expr_bail(),
        }
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_regexp(&mut self) -> PResult<Option<Lhs>> {
        let pos = self.cur.span.start;
        self.lexer.restore(LexerState { pos });
        self.cur = self.lexer.lex_regexp()?;
        self.bump()?;
        Ok(Some(Lhs::Other))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_super(&mut self) -> PResult<Option<Lhs>> {
        if !self.ctx.allow_super {
            return Ok(None);
        }
        self.bump()?;
        self.mentions_super = true;
        let a = self.atoms.intern("this");
        self.note_lazy_ref(a);
        let ok = if self.at_punct(Punct::LParen) {
            self.ctx.allow_super_call
        } else {
            self.at_punct(Punct::Dot) || self.at_punct(Punct::LBracket)
        };
        Ok(ok.then_some(Lhs::Other))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_new(&mut self, pp: &mut PpState) -> PResult<Option<Lhs>> {
        self.bump()?;
        if self.eat_punct(Punct::Dot)? {
            if !self.ctx.in_function || !self.at_contextual("target") {
                return Ok(None);
            }
            self.bump()?;
            self.mentions_new_target = true;
            let a = self.atoms.intern("new.target");
            self.note_lazy_ref(a);
            return Ok(Some(Lhs::Other));
        }
        Ok(self.pp_postfix(pp, true)?.map(|_| Lhs::Other))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_array(&mut self, pp: &mut PpState) -> PResult<Option<Lhs>> {
        self.bump()?;
        while !self.at_punct(Punct::RBracket) && !self.at_eof() {
            if self.eat_punct(Punct::Comma)? {
                continue;
            }
            let _ = self.eat_punct(Punct::Ellipsis)?;
            if self.pp_assign(pp, true)?.is_none() {
                return Ok(None);
            }
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        self.expect_punct(Punct::RBracket)?;
        Ok(Some(Lhs::Destruct))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_object(&mut self, pp: &mut PpState) -> PResult<Option<Lhs>> {
        self.bump()?;
        let mut saw_proto = false;
        let stop = |k: TokenKind| {
            matches!(
                k,
                TokenKind::Punct(Punct::Colon | Punct::Comma | Punct::RBrace | Punct::LParen)
            )
        };
        while !self.at_punct(Punct::RBrace) && !self.at_eof() {
            if self.eat_punct(Punct::Ellipsis)? {
                if self.pp_assign(pp, true)?.is_none() {
                    return Ok(None);
                }
            } else {
                let (mut is_async, mut is_gen) = (false, false);
                if self.at_async_keyword()
                    && !self.peek()?.line_terminator_before
                    && !stop(self.peek()?.kind)
                {
                    self.bump()?;
                    is_async = true;
                    is_gen = self.eat_punct(Punct::Star)?;
                }
                let acc = if !is_async && !stop(self.peek()?.kind) {
                    if self.at_contextual("get") {
                        self.bump()?;
                        1u8
                    } else if self.at_contextual("set") {
                        self.bump()?;
                        2u8
                    } else {
                        0u8
                    }
                } else {
                    0u8
                };
                if !is_async && acc == 0 && self.eat_punct(Punct::Star)? {
                    is_gen = true;
                }
                let has_mod = is_async || is_gen || acc != 0;
                if !has_mod
                    && let TokenKind::Ident { has_escape } = self.cur.kind
                    && matches!(
                        self.peek()?.kind,
                        TokenKind::Punct(Punct::Comma | Punct::RBrace)
                    )
                {
                    let sp = self.bump()?;
                    let atom = self.intern_ident_span(sp, has_escape)?;
                    self.check_identifier_reference(atom, sp, has_escape)?;
                    self.note_lazy_ref(atom);
                } else {
                    let is_proto = !has_mod
                        && matches!(
                            self.slice(self.cur.span),
                            "__proto__" | "\"__proto__\"" | "'__proto__'"
                        );
                    if !self.pp_prop_key(pp)? {
                        return Ok(None);
                    }
                    if !has_mod && self.eat_punct(Punct::Colon)? {
                        if is_proto {
                            if saw_proto {
                                return Ok(None);
                            }
                            saw_proto = true;
                        }
                        if self.pp_assign(pp, true)?.is_none() {
                            return Ok(None);
                        }
                    } else if self.at_punct(Punct::LParen) {
                        let enter = ScopeEnter {
                            allow_super: true,
                            ..ScopeEnter::new(self.strict, is_async, is_gen)
                        };
                        if !self.pp_nested_fn(pp, enter, None, false, false, acc)? {
                            return Ok(None);
                        }
                    } else {
                        return Ok(None);
                    }
                }
            }
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        self.expect_punct(Punct::RBrace)?;
        Ok(Some(Lhs::Destruct))
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn pp_template(&mut self, pp: &mut PpState, tagged: bool) -> PResult<bool> {
        let no_sub = matches!(self.cur.kind, TokenKind::TemplateNoSub);
        let sp = self.bump()?;
        if !tagged
            && !valid_escapes(
                &self.source.as_bytes()[sp.start as usize..sp.end as usize],
                true,
            )
        {
            return Ok(false);
        }
        if no_sub {
            return Ok(true);
        }
        loop {
            if self.pp_expr(pp, true)?.is_none() {
                return Ok(false);
            }
            if !self.at_punct(Punct::RBrace) {
                return Ok(false);
            }
            let end = self.cur.span.end;
            let cont = self.lexer.lex_template_continuation(end as usize)?;
            self.prev_end = end;
            self.cur = cont;
            let tail = match cont.kind {
                TokenKind::TemplateTail => true,
                TokenKind::TemplateMiddle => false,
                _ => return Ok(false),
            };
            if !tagged
                && !valid_escapes(
                    &self.source.as_bytes()[cont.span.start as usize..cont.span.end as usize],
                    true,
                )
            {
                return Ok(false);
            }
            self.bump()?;
            if tail {
                return Ok(true);
            }
        }
    }
}

#[cfg(test)]
#[path = "preparse_tests.rs"]
mod tests;
