// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Variable declarations, `for` statements, functions and methods.

use alloc::vec::Vec;

use smallvec::SmallVec;

use super::super::ast::{
    ExprId, ExprKind, ForHead, ForInit, FunctionAst, FunctionKind, FnId, LazyBits, PatKind, Range,
    StmtId, StmtKind, VarDeclarator, VarKind,
};
use super::super::decl_scope::{self, ScopeKind};
use super::super::lexer::{Kw, Punct, Token, TokenKind};
use super::super::pattern::{BoundName, collect_pat_names};
use super::super::{Parser, SavedContext, ScopeEnter};
use crate::atom::Atom;
use crate::parser::PError as JsError;
use crate::parser::skip_scan::is_immediately_invoked;
use crate::error::Span;
use crate::small_map::SmallSet;

// Keeps common short `let`/`const` declarations off the heap; spills to `SmallSet`
// past eight bindings so large declaration lists stay linear.
#[inline]
fn record_lexical_atom(
    small: &mut SmallVec<[Atom; 8]>,
    large: &mut Option<SmallSet<Atom>>,
    atom: Atom,
) -> bool {
    if let Some(set) = large.as_mut() {
        return set.insert(atom);
    }
    if small.contains(&atom) {
        return false;
    }
    if small.len() < 8 {
        small.push(atom);
        return true;
    }
    record_lexical_atom_spill(small, large, atom)
}

#[cold]
#[inline(never)]
#[optimize(size)]
fn record_lexical_atom_spill(
    small: &mut SmallVec<[Atom; 8]>,
    large: &mut Option<SmallSet<Atom>>,
    atom: Atom,
) -> bool {
    let mut set: SmallSet<Atom> = SmallSet::default();
    for &prev in small.iter() {
        set.insert(prev);
    }
    let fresh = set.insert(atom);
    *large = Some(set);
    fresh
}

/// Context for parsing a function header and body.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum FunctionMode {
    Declaration,
    Expression,
    DefaultExport,
}

/// Required formal parameter arity for accessors.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum ParamArity {
    Any,
    Zero,
    One,
}

/// Method definition parsing options.
#[derive(Clone, Copy)]
pub(crate) struct MethodOptions {
    pub(crate) start: u32,
    pub(crate) is_async: bool,
    pub(crate) is_generator: bool,
    pub(crate) allow_super: bool,
    pub(crate) allow_super_call: bool,
    pub(crate) strict_override: Option<bool>,
    pub(crate) arity: ParamArity,
    pub(crate) lazy_preparse: bool,
}

/// What a finished function needs to be stored, apart from the parser state it restores.
pub(crate) struct FunctionSpec {
    pub(crate) name: Option<Atom>,
    pub(crate) params: Range,
    pub(crate) body: Range,
    pub(crate) expr_body: ExprId,
    pub(crate) strict: bool,
    pub(crate) is_async: bool,
    pub(crate) is_generator: bool,
    pub(crate) kind: FunctionKind,
    pub(crate) span: Span,
    pub(crate) lazy_allowed: bool,
    pub(crate) preparsed: bool,
    pub(crate) no_refs: bool,
}

impl Parser<'_> {
    /// Finishes a function and reports a scope error found in it or in an arrow body inside it.
    fn finish_function_checked(
        &mut self,
        spec: FunctionSpec,
        saved: SavedContext,
    ) -> Result<FnId, JsError> {
        let func = self.finish_function(spec, saved);
        match self.take_pending_scope_error() {
            Some(error) => Err(error),
            None => Ok(func),
        }
    }

    pub(crate) fn finish_function(&mut self, spec: FunctionSpec, saved: SavedContext) -> FnId {
        let mentions_arguments = self.mentions_arguments;
        let mentions_new_target = self.mentions_new_target;
        let mentions_super = self.mentions_super;
        let has_direct_eval = self.has_direct_eval;
        let has_var = self.has_var;
        let mut lazy = self.function_lazy_bits(spec.lazy_allowed);
        if spec.preparsed {
            lazy.set(LazyBits::PREPARSED);
            if spec.no_refs {
                lazy.set(LazyBits::NO_REFS);
            }
        } else {
            if self.skip_lazy_refs {
                lazy.set(LazyBits::NO_REFS);
            }
            // Look ahead past grouping so member and sequence callees are marked immediate too.
            if matches!(spec.kind, FunctionKind::Expression | FunctionKind::Arrow)
                && is_immediately_invoked(self.source, spec.span.end as usize)
            {
                lazy.set(LazyBits::IMMEDIATE);
            }
            if spec.expr_body.is_none() {
                let stmts = self.arena.stmt_items(spec.body);
                if let Err(error) = decl_scope::check_scope_list(
                    &self.arena,
                    self.atoms,
                    self.var_scopes.top_mut(),
                    stmts,
                    spec.params,
                    &[],
                    spec.strict,
                    ScopeKind::TopLevel,
                ) {
                    self.record_scope_error(error);
                }
                self.var_scopes.pop_boundary();
            }
        }
        let free_refs = self.restore_scope(saved, spec.body, !spec.strict, spec.name);
        self.arena.push_function(FunctionAst {
            name: spec.name,
            params: spec.params,
            body: spec.body,
            expr_body: spec.expr_body,
            strict: spec.strict,
            is_async: spec.is_async,
            is_generator: spec.is_generator,
            is_arrow: spec.kind == FunctionKind::Arrow,
            kind: spec.kind,
            span: spec.span,
            mentions_arguments,
            mentions_new_target,
            mentions_super,
            has_direct_eval,
            has_var,
            lazy,
            free_refs,
        })
    }

    fn peek_after_current(&mut self) -> Result<(Token, Token), JsError> {
        let state = self.lexer.state();
        let outcome = match self.lexer.next_token() {
            Ok(first) => self.lexer.next_token().map(|second| (first, second)),
            Err(error) => Err(error),
        };
        self.lexer.restore(state);
        outcome
    }

    fn token_is_contextual(&self, token: &Token, name: &str) -> bool {
        matches!(token.kind, TokenKind::Ident) && self.span_bytes(token.span) == name.as_bytes()
    }

    /// Reports whether `using` starts a declaration here; in a `for` head, `using of`
    /// starts a declaration only when `=` follows `of` (otherwise `of` is the loop keyword).
    #[optimize(size)]
    pub(crate) fn using_starts_declaration(&mut self, for_head: bool) -> Result<bool, JsError> {
        let (first, second) = self.peek_after_current()?;
        if first.line_terminator_before
            || !matches!(first.kind, TokenKind::Ident | TokenKind::IdentEsc)
        {
            return Ok(false);
        }
        if !for_head {
            return Ok(true);
        }
        if self.token_is_contextual(&first, "of") {
            return Ok(matches!(second.kind, Punct::Assign));
        }
        Ok(true)
    }

    /// Whether an `await using` declaration starts here.
    #[optimize(size)]
    pub(crate) fn await_using_starts_declaration(&mut self) -> Result<bool, JsError> {
        let (first, second) = self.peek_after_current()?;
        if first.line_terminator_before
            || !self.token_is_contextual(&first, "using")
            || second.line_terminator_before
        {
            return Ok(false);
        }
        Ok(matches!(
            second.kind,
            TokenKind::Ident | TokenKind::IdentEsc
        ))
    }

    #[optimize(size)]
    pub(crate) fn try_parse_using_statement(
        &mut self,
        single_position: bool,
        in_case_clause: bool,
    ) -> Result<Option<StmtId>, JsError> {
        let kind = if self.at_contextual("using") && self.using_starts_declaration(false)? {
            VarKind::Using
        } else if self.at_contextual("await") && self.await_using_starts_declaration()? {
            VarKind::AwaitUsing
        } else {
            return Ok(None);
        };
        if single_position {
            return Err(JsError::syntax(
                "Lexical declaration cannot appear in a single-statement context",
                self.cur.span,
            ));
        }
        if kind.is_await_using() && !self.ctx.allow_await {
            return Err(JsError::syntax(
                "await using is only allowed in async functions and modules",
                self.cur.span,
            ));
        }
        if kind.is_await_using() && self.is_module && self.top_level_code {
            self.has_top_level_await = true;
        }
        if in_case_clause {
            return Err(JsError::syntax(
                "Lexical declaration cannot appear in a case clause",
                self.cur.span,
            ));
        }
        if !self.is_module && self.module_top_level {
            return Err(JsError::syntax(
                "using declarations are not allowed at the top level of a script",
                self.cur.span,
            ));
        }
        Ok(Some(self.parse_var_statement(kind)?))
    }

    /// Consumes the keyword of a declaration of `kind` and returns where it starts.
    fn parse_var_keyword(&mut self, kind: VarKind) -> Result<u32, JsError> {
        let start = match kind {
            VarKind::Var => self.expect_kw(Kw::Var)?.start,
            VarKind::Const => self.expect_kw(Kw::Const)?.start,
            VarKind::Let => {
                if !self.at_contextual("let") {
                    return Err(self.unexpected());
                }
                self.bump()?.start
            }
            VarKind::Using => {
                if !self.at_contextual("using") {
                    return Err(self.unexpected());
                }
                self.bump()?.start
            }
            VarKind::AwaitUsing => {
                if !self.at_contextual("await") {
                    return Err(self.unexpected());
                }
                let start = self.bump()?.start;
                if !self.at_contextual("using") || self.cur.line_terminator_before {
                    return Err(self.unexpected());
                }
                self.bump()?;
                start
            }
        };
        Ok(start)
    }

    pub(crate) fn parse_var_statement(&mut self, kind: VarKind) -> Result<StmtId, JsError> {
        if kind == VarKind::Var {
            self.has_var = true;
        }
        let start = self.parse_var_keyword(kind)?;
        let decls = self.parse_declarator_list(kind, false)?;
        self.expect_semicolon()?;
        Ok(self.arena.push_stmt(
            StmtKind::VarDecl { kind, decls },
            Span::new(start, self.prev_end),
        ))
    }

    pub(crate) fn parse_declarator_list(
        &mut self,
        kind: VarKind,
        in_for_head: bool,
    ) -> Result<Range, JsError> {
        let mut decls: Vec<VarDeclarator> = Vec::new();
        let mut lexical_small: SmallVec<[Atom; 8]> = SmallVec::new();
        let mut lexical_large: Option<SmallSet<Atom>> = None;
        loop {
            let pat = self.parse_binding_pattern(kind != VarKind::Var)?;
            if kind.is_using() && !matches!(self.arena.pat(pat).kind, PatKind::Ident(_)) {
                return Err(JsError::syntax(
                    "Using declaration requires a binding identifier",
                    self.arena.pat(pat).span,
                ));
            }
            if kind != VarKind::Var {
                self.record_lexical_pat(pat, &mut lexical_small, &mut lexical_large)?;
            } else {
                if self.lazy_depth > 0 {
                    self.declare_lazy_pattern_var(pat);
                }
                self.var_scopes.record_pattern(&self.arena, pat);
            }
            let init = if self.eat_punct(Punct::Assign)? {
                self.parse_assignment_expression()?
            } else {
                ExprId::NONE
            };
            if init.is_none() && !in_for_head {
                self.require_declarator_initializer(kind, pat)?;
            }
            decls.push(VarDeclarator { pat, init });
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        Ok(self.arena.append_declarators(decls))
    }

    fn record_lexical_pat(
        &self,
        pat: super::super::ast::PatId,
        small: &mut SmallVec<[Atom; 8]>,
        large: &mut Option<SmallSet<Atom>>,
    ) -> Result<(), JsError> {
        let node = self.arena.pat(pat);
        if let PatKind::Ident(atom) = node.kind {
            if !record_lexical_atom(small, large, atom) {
                return Err(self.redeclared(atom, node.span));
            }
            return Ok(());
        }
        let mut names: SmallVec<[BoundName; 8]> = SmallVec::new();
        collect_pat_names(&self.arena, pat, None, &mut names);
        for &(atom, span) in &names {
            if !record_lexical_atom(small, large, atom) {
                return Err(self.redeclared(atom, span));
            }
        }
        Ok(())
    }

    #[optimize(size)]
    fn require_declarator_initializer(
        &self,
        kind: VarKind,
        pat: super::super::ast::PatId,
    ) -> Result<(), JsError> {
        let is_ident = matches!(self.arena.pat(pat).kind, PatKind::Ident(_));
        if kind == VarKind::Const || kind.is_using() {
            return Err(JsError::syntax(
                "Missing initializer in const declaration",
                self.arena.pat(pat).span,
            ));
        }
        if !is_ident {
            return Err(JsError::syntax(
                "Missing initializer in destructuring declaration",
                self.arena.pat(pat).span,
            ));
        }
        Ok(())
    }

    #[optimize(size)]
    fn validate_for_in_of_declarators(
        &self,
        kind: VarKind,
        decls: Range,
        is_for_of: bool,
    ) -> Result<(), JsError> {
        let items = self.arena.declarators(decls);
        if items.len() != 1 {
            return Err(JsError::syntax(
                "Invalid left-hand side in for-loop",
                self.cur.span,
            ));
        }
        let Some(decl) = items.first() else {
            return Ok(());
        };
        if decl.init.is_none() {
            return Ok(());
        }
        let is_annex_b = !is_for_of
            && kind == VarKind::Var
            && !self.strict
            && matches!(self.arena.pat(decl.pat).kind, PatKind::Ident(_));
        if is_annex_b {
            return Ok(());
        }
        let message = if is_for_of {
            "for-of loop variable declaration may not have an initializer."
        } else {
            "for-in loop variable declaration may not have an initializer."
        };
        Err(JsError::syntax(message, self.arena.pat(decl.pat).span))
    }

    #[inline(never)]
    #[optimize(size)]
    pub(crate) fn parse_for_statement(&mut self) -> Result<StmtId, JsError> {
        let start = self.expect_kw(Kw::For)?.start;
        let is_await = if self.at_contextual("await") {
            if !self.ctx.allow_await {
                return Err(JsError::syntax(
                    "for-await is only allowed in async functions and modules",
                    self.cur.span,
                ));
            }
            self.bump()?;
            true
        } else {
            false
        };
        if is_await && self.is_module && self.top_level_code {
            self.has_top_level_await = true;
        }
        self.expect_punct(Punct::LParen)?;
        let scope = self.push_lazy_scope();
        let result = match self.cur.kind {
            Punct::Semicolon => {
                if is_await {
                    return Err(JsError::syntax(
                        "for-await can only be used with for-of loops",
                        self.cur.span,
                    ));
                }
                self.finish_for_classic(start, ForInit::None)
            }
            Kw::Var | Kw::Const => self.parse_for_head(start, is_await, true),
            TokenKind::Ident | TokenKind::IdentEsc => {
                let declaration = if self.at_contextual("using") {
                    self.using_starts_declaration(true)?
                } else if self.at_contextual("await") {
                    self.await_using_starts_declaration()?
                } else {
                    self.at_contextual("let") && self.let_starts_declaration()?
                };
                self.parse_for_head(start, is_await, declaration)
            }
            _ => self.parse_for_head(start, is_await, false),
        };
        let stmt = result?;
        self.declare_lazy_for_lexicals(stmt);
        self.pop_lazy_scope(scope);
        Ok(stmt)
    }

    /// Reads the keyword that starts a `for` head declaration.
    #[optimize(size)]
    fn for_var_kind(&mut self) -> Result<VarKind, JsError> {
        let kind = if self.at_kw(Kw::Var) {
            VarKind::Var
        } else if self.at_kw(Kw::Const) {
            VarKind::Const
        } else if self.at_contextual("using") {
            VarKind::Using
        } else if self.at_contextual("await") {
            VarKind::AwaitUsing
        } else if self.at_contextual("let") {
            VarKind::Let
        } else {
            return Err(self.unexpected());
        };
        if kind == VarKind::AwaitUsing && !self.ctx.allow_await {
            return Err(JsError::syntax(
                "await using is only allowed in async functions and modules",
                self.cur.span,
            ));
        }
        if kind == VarKind::AwaitUsing && self.is_module && self.top_level_code {
            self.has_top_level_await = true;
        }
        if kind == VarKind::Var {
            self.has_var = true;
        }
        self.parse_var_keyword(kind)?;
        Ok(kind)
    }

    /// Parses a `for` head, which is a declaration or an expression, and finishes the statement.
    #[optimize(size)]
    fn parse_for_head(
        &mut self,
        start: u32,
        is_await: bool,
        declaration: bool,
    ) -> Result<StmtId, JsError> {
        let left = if declaration {
            let kind = self.for_var_kind()?;
            let decls = self.with_in_disallowed(|p| p.parse_declarator_list(kind, true))?;
            ForHead::Var(kind, decls)
        } else {
            let expr = self.with_in_disallowed(|p| p.parse_expression())?;
            ForHead::Expr(expr)
        };
        let is_in = self.at_kw(Kw::In);
        let is_of = self.at_contextual("of");
        if !is_in && !is_of {
            if is_await {
                return Err(JsError::syntax(
                    "for-await can only be used with for-of loops",
                    self.cur.span,
                ));
            }
            return match left {
                ForHead::Var(kind, decls) => {
                    for decl in self.arena.declarators(decls) {
                        if decl.init.is_none() {
                            self.require_declarator_initializer(kind, decl.pat)?;
                        }
                    }
                    self.finish_for_classic(start, ForInit::Var(kind, decls))
                }
                ForHead::Expr(expr) => self.finish_for_classic(start, ForInit::Expr(expr)),
            };
        }
        if is_in {
            if is_await {
                return Err(JsError::syntax(
                    "for-await can only be used with for-of loops",
                    self.cur.span,
                ));
            }
            if let ForHead::Var(kind, _) = &left
                && kind.is_using()
            {
                return Err(JsError::syntax(
                    "using declarations are not allowed in for-in loops",
                    self.cur.span,
                ));
            }
        } else if let ForHead::Expr(expr) = &left
            && !is_await
            && matches!(self.arena.expr(*expr).kind, ExprKind::Identifier(_))
            && self.span_bytes(self.arena.expr(*expr).span) == b"async"
        {
            return Err(JsError::syntax(
                "The left-hand side of a for-of loop may not be 'async'",
                self.cur.span,
            ));
        }
        self.bump()?;
        match &left {
            ForHead::Var(kind, decls) => {
                self.validate_for_in_of_declarators(*kind, *decls, is_of)?;
            }
            ForHead::Expr(_) => self.check_for_in_of_target(&left)?,
        }
        let right = if is_of {
            self.parse_assignment_expression()?
        } else {
            self.parse_expression()?
        };
        self.var_scopes.push();
        let body = self.parse_for_body()?;
        let checked = match &left {
            ForHead::Var(kind, decls) => decl_scope::check_head_conflicts(
                &self.arena,
                self.atoms,
                self.var_scopes.top(),
                *kind,
                *decls,
                body,
            ),
            ForHead::Expr(_) => Ok(()),
        };
        self.var_scopes.pop_scope();
        checked?;
        let end = self.arena.stmt(body).span.end;
        let span = Span::new(start, end);
        let kind = if is_of {
            StmtKind::ForOf {
                left,
                right,
                body,
                is_await,
            }
        } else {
            StmtKind::ForIn { left, right, body }
        };
        Ok(self.arena.push_stmt(kind, span))
    }

    fn parse_for_body(&mut self) -> Result<StmtId, JsError> {
        self.expect_punct(Punct::RParen)?;
        self.parse_loop_body()
    }

    #[optimize(size)]
    fn finish_for_classic(&mut self, start: u32, init: ForInit) -> Result<StmtId, JsError> {
        self.expect_punct(Punct::Semicolon)?;
        let test = if self.at_punct(Punct::Semicolon) {
            ExprId::NONE
        } else {
            self.parse_expression()?
        };
        self.expect_punct(Punct::Semicolon)?;
        let update = if self.at_punct(Punct::RParen) {
            ExprId::NONE
        } else {
            self.parse_expression()?
        };
        self.expect_punct(Punct::RParen)?;
        self.var_scopes.push();
        let body = self.parse_loop_body()?;
        let checked = match &init {
            ForInit::Var(kind, decls) => decl_scope::check_head_conflicts(
                &self.arena,
                self.atoms,
                self.var_scopes.top(),
                *kind,
                *decls,
                body,
            ),
            _ => Ok(()),
        };
        self.var_scopes.pop_scope();
        checked?;
        let end = self.arena.stmt(body).span.end;
        Ok(self.arena.push_stmt(
            StmtKind::For {
                init,
                test,
                update,
                body,
            },
            Span::new(start, end),
        ))
    }

    /// `single_position` is checked by the statement parser, which rejects a strict function
    /// in a single-statement slot before calling this.
    pub(crate) fn parse_function_declaration(
        &mut self,
        start: u32,
        is_async: bool,
        _single_position: bool,
    ) -> Result<StmtId, JsError> {
        if is_async {
            if !self.at_contextual("async") {
                return Err(self.unexpected());
            }
            self.bump()?;
        }
        let (func, span) =
            self.parse_function_after_keyword(start, is_async, FunctionMode::Declaration, None)?;
        if self.lazy_depth > 0 {
            let name = self.arena.functions[func.0 as usize].name;
            self.note_lazy_function_decl(name);
        }
        Ok(self.arena.push_stmt(StmtKind::FunctionDecl { func }, span))
    }

    #[optimize(size)]
    pub(crate) fn parse_function_after_keyword(
        &mut self,
        start: u32,
        is_async: bool,
        mode: FunctionMode,
        strict_override: Option<bool>,
    ) -> Result<(FnId, Span), JsError> {
        if mode != FunctionMode::Expression {
            self.has_var = true;
        }
        self.expect_kw(Kw::Function)?;
        let is_generator = self.eat_punct(Punct::Star)?;
        let strict = strict_override.unwrap_or(self.strict);
        let outer_await_reserved = self.ctx.await_reserved;
        let outer_yield_reserved = self.ctx.yield_reserved || self.ctx.in_generator;
        let declaration_name = if mode != FunctionMode::Expression {
            let name = self.parse_function_name(mode)?;
            if let Some((atom, span)) = name {
                self.check_outer_function_name(
                    atom,
                    span,
                    outer_await_reserved,
                    outer_yield_reserved,
                )?;
            }
            name
        } else {
            None
        };
        let saved = self.enter_function_scope(ScopeEnter::new(strict, is_async, is_generator));
        let name = if mode == FunctionMode::Expression {
            self.parse_function_name(mode)?
        } else {
            declaration_name
        };
        let params = self.parse_formal_parameters()?;
        self.push_lazy_body_scope();
        let (body_range, had_use_strict, body_span, preparsed, no_refs) =
            if self.preparse_min_bytes != 0 {
                self.parse_or_preparse_body(start, &params, name, mode == FunctionMode::Expression)?
            } else {
                let (body, strict, span) = self.parse_function_body_block()?;
                (body, strict, span, false, false)
            };
        let final_strict = self.strict;
        self.validate_params(&params, final_strict, false, had_use_strict)?;
        if final_strict && let Some((atom, span)) = name {
            self.check_strict_binding_name(atom, span)?;
        }
        let span = Span::new(start, body_span.end);
        let kind = match mode {
            FunctionMode::Expression => FunctionKind::Expression,
            FunctionMode::Declaration | FunctionMode::DefaultExport => FunctionKind::Declaration,
        };
        let func = self.finish_function_checked(
            FunctionSpec {
                name: name.map(|(atom, _)| atom),
                params: params.range,
                body: body_range,
                expr_body: ExprId::NONE,
                strict: final_strict,
                is_async,
                is_generator,
                kind,
                span,
                lazy_allowed: true,
                preparsed,
                no_refs,
            },
            saved,
        )?;
        Ok((func, span))
    }

    #[optimize(size)]
    fn check_outer_function_name(
        &self,
        atom: Atom,
        span: Span,
        outer_await_reserved: bool,
        outer_yield_reserved: bool,
    ) -> Result<(), JsError> {
        let escaped = self.span_bytes(span).contains(&b'\\');
        let name = self.token_identifier_bytes(atom, span, escaped);
        self.check_reserved_word(name, span, outer_await_reserved, outer_yield_reserved)
    }

    #[optimize(size)]
    fn parse_function_name(&mut self, mode: FunctionMode) -> Result<Option<(Atom, Span)>, JsError> {
        if matches!(self.cur.kind, TokenKind::Ident | TokenKind::IdentEsc) {
            let pair = self.parse_binding_identifier(false)?;
            return Ok(Some(pair));
        }
        if mode == FunctionMode::Declaration {
            return Err(JsError::syntax(
                "Function statements require a function name",
                self.cur.span,
            ));
        }
        Ok(None)
    }

    pub(crate) fn parse_function_body_block(&mut self) -> Result<(Range, bool, Span), JsError> {
        let open = self.expect_punct(Punct::LBrace)?;
        self.var_scopes.push();
        let (stmts, had_use_strict) = self.parse_statement_list(true)?;
        let close = self.expect_punct(Punct::RBrace)?;
        let range = self.arena.append_stmts(&stmts);
        Ok((range, had_use_strict, Span::new(open.start, close.end)))
    }

    #[optimize(size)]
    pub(crate) fn parse_method_function(&mut self, opts: MethodOptions) -> Result<FnId, JsError> {
        let strict = opts.strict_override.unwrap_or(self.strict);
        let saved: SavedContext = self.enter_function_scope(ScopeEnter {
            allow_super: opts.allow_super,
            allow_super_call: opts.allow_super_call,
            ..ScopeEnter::new(strict, opts.is_async, opts.is_generator)
        });
        let params = self.parse_formal_parameters()?;
        self.check_param_arity(&params, opts.arity)?;
        self.push_lazy_body_scope();
        let header_ok = self
            .source
            .get(opts.start as usize..self.cur.span.start as usize)
            .and_then(crate::compiler::lazy::method_params_offset)
            .is_some_and(|offset| offset > 0);
        let (body_range, had_use_strict, body_span, preparsed, no_refs) =
            if self.preparse_min_bytes != 0 && opts.lazy_preparse && header_ok {
                self.parse_or_preparse_body(opts.start, &params, None, false)?
            } else {
                let (body, strict, span) = self.parse_function_body_block()?;
                (body, strict, span, false, false)
            };
        let final_strict = self.strict;
        self.validate_params(&params, final_strict, true, had_use_strict)?;
        let span = Span::new(opts.start, body_span.end);
        let func = self.finish_function_checked(
            FunctionSpec {
                name: None,
                params: params.range,
                body: body_range,
                expr_body: ExprId::NONE,
                strict: final_strict,
                is_async: opts.is_async,
                is_generator: opts.is_generator,
                kind: FunctionKind::Method,
                span,
                lazy_allowed: header_ok,
                preparsed,
                no_refs,
            },
            saved,
        )?;
        Ok(func)
    }

    #[optimize(size)]
    fn check_param_arity(
        &self,
        params: &super::super::pattern::FormalParams,
        arity: ParamArity,
    ) -> Result<(), JsError> {
        let count = params.range.len;
        match arity {
            ParamArity::Any => Ok(()),
            ParamArity::Zero => {
                if count != 0 {
                    return Err(JsError::syntax(
                        "Getter must not have any formal parameters.",
                        params.span,
                    ));
                }
                Ok(())
            }
            ParamArity::One => {
                if count != 1 {
                    return Err(JsError::syntax(
                        "Setter must have exactly one formal parameter.",
                        params.span,
                    ));
                }
                let Some(&first) = self.arena.pat_items(params.range).first() else {
                    return Ok(());
                };
                if matches!(self.arena.pat(first).kind, PatKind::Rest(_)) {
                    return Err(JsError::syntax(
                        "Setter cannot use rest parameter",
                        self.arena.pat(first).span,
                    ));
                }
                Ok(())
            }
        }
    }
}
