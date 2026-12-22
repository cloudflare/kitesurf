// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Variable declarations, `for` statements, functions and methods.

use smallvec::SmallVec;

use super::super::ast::{
    ExprKind, ForHead, ForInit, FunctionAst, FunctionKind, FnId, PatKind, Range, StmtId, StmtKind,
    VarDeclarator, VarKind,
};
use super::super::lexer::{Kw, Punct, Token, TokenKind};
use super::super::pattern::BoundName;
use super::super::{Parser, SavedContext, ScopeEnter};
use crate::atom::Atom;
use crate::parser::PError as JsError;
use crate::error::Span;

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
}

impl Parser<'_> {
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
        matches!(token.kind, TokenKind::Ident { has_escape: false })
            && self.slice(token.span) == name
    }

    fn using_starts_declaration(&mut self) -> Result<bool, JsError> {
        let (first, _) = self.peek_after_current()?;
        Ok(!first.line_terminator_before && matches!(first.kind, TokenKind::Ident { .. }))
    }

    fn await_using_starts_declaration(&mut self) -> Result<bool, JsError> {
        let (first, second) = self.peek_after_current()?;
        if first.line_terminator_before
            || !self.token_is_contextual(&first, "using")
            || second.line_terminator_before
        {
            return Ok(false);
        }
        Ok(matches!(second.kind, TokenKind::Ident { .. }))
    }

    fn using_starts_for_head(&mut self) -> Result<bool, JsError> {
        let (first, second) = self.peek_after_current()?;
        if first.line_terminator_before || !matches!(first.kind, TokenKind::Ident { .. }) {
            return Ok(false);
        }
        let using_of =
            self.token_is_contextual(&first, "of") && self.token_is_contextual(&second, "of");
        Ok(!using_of)
    }

    fn await_using_starts_for_head(&mut self) -> Result<bool, JsError> {
        let (first, second) = self.peek_after_current()?;
        if first.line_terminator_before
            || !self.token_is_contextual(&first, "using")
            || second.line_terminator_before
        {
            return Ok(false);
        }
        Ok(matches!(second.kind, TokenKind::Ident { .. }))
    }

    pub(crate) fn try_parse_using_statement(
        &mut self,
        single_position: bool,
    ) -> Result<Option<StmtId>, JsError> {
        let kind = if self.at_contextual("using") && self.using_starts_declaration()? {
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
        if self.ctx.in_switch > 0 {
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

    pub(crate) fn parse_var_statement(&mut self, kind: VarKind) -> Result<StmtId, JsError> {
        if kind == VarKind::Var {
            self.has_var = true;
        }
        let start = match kind {
            VarKind::Var => self.expect_kw(Kw::Var)?.start,
            VarKind::Const => self.expect_kw(Kw::Const)?.start,
            VarKind::Let => {
                if !self.at_contextual("let") {
                    return Err(JsError::syntax("Expected 'let'", self.cur.span));
                }
                self.bump()?.start
            }
            VarKind::Using => {
                if !self.at_contextual("using") {
                    return Err(JsError::syntax("Expected 'using'", self.cur.span));
                }
                self.bump()?.start
            }
            VarKind::AwaitUsing => {
                if !self.at_contextual("await") {
                    return Err(JsError::syntax("Expected 'await'", self.cur.span));
                }
                let start = self.bump()?.start;
                if !self.at_contextual("using") || self.cur.line_terminator_before {
                    return Err(JsError::syntax("Expected 'using'", self.cur.span));
                }
                self.bump()?;
                start
            }
        };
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
        let mut decls: SmallVec<[VarDeclarator; 4]> = SmallVec::new();
        let mut lexical_names: SmallVec<[BoundName; 8]> = SmallVec::new();
        loop {
            let pat = self.parse_binding_pattern(kind != VarKind::Var)?;
            if kind.is_using() && !matches!(self.arena.pat(pat).kind, PatKind::Ident(_)) {
                return Err(JsError::syntax(
                    "Using declaration requires a binding identifier",
                    self.arena.pat(pat).span,
                ));
            }
            if kind != VarKind::Var {
                let node = self.arena.pat(pat);
                if let PatKind::Ident(atom) = node.kind {
                    if lexical_names.iter().any(|&(other, _)| other == atom) {
                        return Err(JsError::syntax(
                            "Identifier has already been declared",
                            node.span,
                        ));
                    }
                    lexical_names.push((atom, node.span));
                } else {
                    let mut names: SmallVec<[BoundName; 8]> = SmallVec::new();
                    self.collect_bound_names(pat, &mut names);
                    self.record_lexical_names(&names, &mut lexical_names)?;
                }
            }
            let init = if self.eat_punct(Punct::Assign)? {
                self.parse_assignment_expression()?
            } else {
                super::super::ast::ExprId::NONE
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

    fn record_lexical_names(
        &self,
        names: &[BoundName],
        seen: &mut SmallVec<[BoundName; 8]>,
    ) -> Result<(), JsError> {
        for &(atom, span) in names {
            if seen.iter().any(|&(other, _)| other == atom) {
                return Err(JsError::syntax(
                    "Identifier has already been declared",
                    span,
                ));
            }
            seen.push((atom, span));
        }
        Ok(())
    }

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

    fn validate_for_declarations(&self, kind: VarKind, decls: Range) -> Result<(), JsError> {
        for decl in self.arena.declarators(decls) {
            if decl.init.is_none() {
                self.require_declarator_initializer(kind, decl.pat)?;
            }
        }
        Ok(())
    }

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
            "for-of loop variable declaration may not have an initializer"
        } else {
            "for-in loop variable declaration may not have an initializer"
        };
        Err(JsError::syntax(message, self.arena.pat(decl.pat).span))
    }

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
        self.expect_punct(Punct::LParen)?;
        match self.cur.kind {
            TokenKind::Punct(Punct::Semicolon) => {
                if is_await {
                    return Err(JsError::syntax(
                        "for-await can only be used with for-of loops",
                        self.cur.span,
                    ));
                }
                self.finish_for_classic(start, ForInit::None)
            }
            TokenKind::Keyword(Kw::Var | Kw::Const) => self.parse_for_var_head(start, is_await),
            TokenKind::Ident { .. } => {
                let declaration = if self.at_contextual("using") {
                    self.using_starts_for_head()?
                } else if self.at_contextual("await") {
                    self.await_using_starts_for_head()?
                } else {
                    self.at_contextual("let") && self.let_starts_declaration()?
                };
                if declaration {
                    self.parse_for_var_head(start, is_await)
                } else {
                    self.parse_for_expr_head(start, is_await)
                }
            }
            _ => self.parse_for_expr_head(start, is_await),
        }
    }

    fn parse_for_var_head(&mut self, start: u32, is_await: bool) -> Result<StmtId, JsError> {
        let kind = if self.at_kw(Kw::Var) {
            self.bump()?;
            self.has_var = true;
            VarKind::Var
        } else if self.at_kw(Kw::Const) {
            self.bump()?;
            VarKind::Const
        } else if self.at_contextual("using") {
            self.bump()?;
            VarKind::Using
        } else if self.at_contextual("await") {
            if !self.ctx.allow_await {
                return Err(JsError::syntax(
                    "await using is only allowed in async functions and modules",
                    self.cur.span,
                ));
            }
            self.bump()?;
            if !self.at_contextual("using") || self.cur.line_terminator_before {
                return Err(JsError::syntax("Expected 'using'", self.cur.span));
            }
            self.bump()?;
            VarKind::AwaitUsing
        } else if self.at_contextual("let") {
            self.bump()?;
            VarKind::Let
        } else {
            return Err(JsError::syntax("Expected 'let'", self.cur.span));
        };
        let saved_allow_in = self.allow_in;
        self.allow_in = false;
        let decls_res = self.parse_declarator_list(kind, true);
        self.allow_in = saved_allow_in;
        let decls = decls_res?;
        if self.at_kw(Kw::In) {
            if is_await {
                return Err(JsError::syntax(
                    "for-await can only be used with for-of loops",
                    self.cur.span,
                ));
            }
            if kind.is_using() {
                return Err(JsError::syntax(
                    "using declarations are not allowed in for-in loops",
                    self.cur.span,
                ));
            }
            self.bump()?;
            self.validate_for_in_of_declarators(kind, decls, false)?;
            let right = self.parse_expression()?;
            let body = self.parse_for_body()?;
            let end = self.arena.stmt(body).span.end;
            return Ok(self.arena.push_stmt(
                StmtKind::ForIn {
                    left: ForHead::Var(kind, decls),
                    right,
                    body,
                },
                Span::new(start, end),
            ));
        }
        if self.at_contextual("of") {
            self.bump()?;
            self.validate_for_in_of_declarators(kind, decls, true)?;
            let right = self.parse_assignment_expression()?;
            let body = self.parse_for_body()?;
            let end = self.arena.stmt(body).span.end;
            return Ok(self.arena.push_stmt(
                StmtKind::ForOf {
                    left: ForHead::Var(kind, decls),
                    right,
                    body,
                    is_await,
                },
                Span::new(start, end),
            ));
        }
        if is_await {
            return Err(JsError::syntax(
                "for-await can only be used with for-of loops",
                self.cur.span,
            ));
        }
        self.validate_for_declarations(kind, decls)?;
        self.finish_for_classic(start, ForInit::Var(kind, decls))
    }

    fn parse_for_expr_head(&mut self, start: u32, is_await: bool) -> Result<StmtId, JsError> {
        let saved_allow_in = self.allow_in;
        self.allow_in = false;
        let expr_res = self.parse_expression();
        self.allow_in = saved_allow_in;
        let expr = expr_res?;
        if self.at_kw(Kw::In) {
            if is_await {
                return Err(JsError::syntax(
                    "for-await can only be used with for-of loops",
                    self.cur.span,
                ));
            }
            self.bump()?;
            let left = ForHead::Expr(expr);
            self.check_for_in_of_target(&left)?;
            let right = self.parse_expression()?;
            let body = self.parse_for_body()?;
            let end = self.arena.stmt(body).span.end;
            return Ok(self
                .arena
                .push_stmt(StmtKind::ForIn { left, right, body }, Span::new(start, end)));
        }
        if self.at_contextual("of") {
            let of_span = self.cur.span;
            if !is_await
                && matches!(self.arena.expr(expr).kind, ExprKind::Identifier(_))
                && self.slice(self.arena.expr(expr).span) == "async"
            {
                return Err(JsError::syntax(
                    "The left-hand side of a for-of loop may not be 'async'",
                    of_span,
                ));
            }
            self.bump()?;
            let left = ForHead::Expr(expr);
            self.check_for_in_of_target(&left)?;
            let right = self.parse_assignment_expression()?;
            let body = self.parse_for_body()?;
            let end = self.arena.stmt(body).span.end;
            return Ok(self.arena.push_stmt(
                StmtKind::ForOf {
                    left,
                    right,
                    body,
                    is_await,
                },
                Span::new(start, end),
            ));
        }
        if is_await {
            return Err(JsError::syntax(
                "for-await can only be used with for-of loops",
                self.cur.span,
            ));
        }
        self.finish_for_classic(start, ForInit::Expr(expr))
    }

    fn parse_for_body(&mut self) -> Result<StmtId, JsError> {
        self.expect_punct(Punct::RParen)?;
        self.ctx.in_loop += 1;
        let res = self.parse_statement(true);
        self.ctx.in_loop -= 1;
        res
    }

    fn finish_for_classic(&mut self, start: u32, init: ForInit) -> Result<StmtId, JsError> {
        self.expect_punct(Punct::Semicolon)?;
        let test = if self.at_punct(Punct::Semicolon) {
            super::super::ast::ExprId::NONE
        } else {
            self.parse_expression()?
        };
        self.expect_punct(Punct::Semicolon)?;
        let update = if self.at_punct(Punct::RParen) {
            super::super::ast::ExprId::NONE
        } else {
            self.parse_expression()?
        };
        self.expect_punct(Punct::RParen)?;
        self.ctx.in_loop += 1;
        let body_res = self.parse_statement(true);
        self.ctx.in_loop -= 1;
        let body = body_res?;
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

    pub(crate) fn parse_function_declaration(
        &mut self,
        start: u32,
        is_async: bool,
        single_position: bool,
    ) -> Result<StmtId, JsError> {
        if single_position && self.strict {
            return Err(JsError::syntax(
                "In strict mode code, functions can only be declared at top level or inside a block",
                self.cur.span,
            ));
        }

        if is_async {
            if !self.at_contextual("async") {
                return Err(JsError::syntax("Expected 'async'", self.cur.span));
            }
            self.bump()?;
        }
        let (func, span) =
            self.parse_function_after_keyword(start, is_async, FunctionMode::Declaration, None)?;
        Ok(self.arena.push_stmt(StmtKind::FunctionDecl { func }, span))
    }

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
        let saved = self.enter_function_scope(ScopeEnter {
            strict,
            is_async,
            is_generator,
            is_arrow: false,
            allow_super: false,
            allow_super_call: false,
            allow_return: true,
        });
        let name = if mode == FunctionMode::Expression {
            self.parse_function_name(mode)?
        } else {
            declaration_name
        };
        let params = self.parse_formal_parameters()?;
        let (body_range, had_use_strict, body_span) = self.parse_function_body_block()?;
        let final_strict = self.strict;
        self.validate_params(&params, final_strict, false, had_use_strict)?;
        if final_strict && let Some((atom, span)) = name {
            self.check_strict_binding_name(atom, span)?;
        }
        let mentions_arguments = self.mentions_arguments;
        let mentions_new_target = self.mentions_new_target;
        let has_direct_eval = self.has_direct_eval;
        let has_var = self.has_var;
        let lazy = self.function_lazy_bits(true);
        let lazy_refs = self.restore_scope(saved);
        let span = Span::new(start, body_span.end);
        let func = self.arena.push_function(FunctionAst {
            name: name.map(|(atom, _)| atom),
            params: params.range,
            body: body_range,
            expr_body: super::super::ast::ExprId::NONE,
            strict: final_strict,
            is_async,
            is_generator,
            is_arrow: false,
            kind: match mode {
                FunctionMode::Expression => FunctionKind::Expression,
                FunctionMode::Declaration | FunctionMode::DefaultExport => {
                    FunctionKind::Declaration
                }
            },
            span,
            mentions_arguments,
            mentions_new_target,
            has_direct_eval,
            has_var,
            lazy,
            lazy_refs,
        });
        Ok((func, span))
    }

    fn check_outer_function_name(
        &self,
        atom: Atom,
        span: Span,
        outer_await_reserved: bool,
        outer_yield_reserved: bool,
    ) -> Result<(), JsError> {
        let raw = self.slice(span);
        let name = if raw.as_bytes().contains(&b'\\') {
            self.atom_text(atom)
        } else {
            raw
        };
        if outer_await_reserved && name == "await" {
            return Err(JsError::syntax("Unexpected reserved word 'await'", span));
        }
        if outer_yield_reserved && name == "yield" {
            return Err(JsError::syntax("Unexpected reserved word 'yield'", span));
        }
        Ok(())
    }

    fn parse_function_name(&mut self, mode: FunctionMode) -> Result<Option<(Atom, Span)>, JsError> {
        if matches!(self.cur.kind, TokenKind::Ident { .. }) {
            let pair = self.parse_binding_identifier(false)?;
            return Ok(Some(pair));
        }
        if mode == FunctionMode::Declaration {
            return Err(JsError::syntax(
                "Function declaration requires a name",
                self.cur.span,
            ));
        }
        Ok(None)
    }

    pub(crate) fn parse_function_body_block(&mut self) -> Result<(Range, bool, Span), JsError> {
        let open = self.expect_punct(Punct::LBrace)?;
        let (stmts, had_use_strict) = self.parse_statement_list(true)?;
        let close = self.expect_punct(Punct::RBrace)?;
        let range = self.arena.append_stmts(&stmts);
        Ok((range, had_use_strict, Span::new(open.start, close.end)))
    }

    pub(crate) fn parse_method_function(&mut self, opts: MethodOptions) -> Result<FnId, JsError> {
        let strict = opts.strict_override.unwrap_or(self.strict);
        let saved: SavedContext = self.enter_function_scope(ScopeEnter {
            strict,
            is_async: opts.is_async,
            is_generator: opts.is_generator,
            is_arrow: false,
            allow_super: opts.allow_super,
            allow_super_call: opts.allow_super_call,
            allow_return: true,
        });
        let params = self.parse_formal_parameters()?;
        self.check_param_arity(&params, opts.arity)?;
        let (body_range, had_use_strict, body_span) = self.parse_function_body_block()?;
        let final_strict = self.strict;
        self.validate_params(&params, final_strict, true, had_use_strict)?;
        let mentions_arguments = self.mentions_arguments;
        let mentions_new_target = self.mentions_new_target;
        let has_direct_eval = self.has_direct_eval;
        let has_var = self.has_var;
        let lazy = self.function_lazy_bits(false);
        let lazy_refs = self.restore_scope(saved);
        let span = Span::new(opts.start, body_span.end);
        Ok(self.arena.push_function(FunctionAst {
            name: None,
            params: params.range,
            body: body_range,
            expr_body: super::super::ast::ExprId::NONE,
            strict: final_strict,
            is_async: opts.is_async,
            is_generator: opts.is_generator,
            is_arrow: false,
            kind: FunctionKind::Method,
            span,
            mentions_arguments,
            mentions_new_target,
            has_direct_eval,
            has_var,
            lazy,
            lazy_refs,
        }))
    }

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
                        "Getter must not have any formal parameters",
                        params.span,
                    ));
                }
                Ok(())
            }
            ParamArity::One => {
                if count != 1 {
                    return Err(JsError::syntax(
                        "Setter must have exactly one formal parameter",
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
