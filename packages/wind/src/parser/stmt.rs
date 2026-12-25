// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Statement parsing, blocks, control flow, labels, and ASI.

mod decl;

pub(crate) use decl::{FunctionMode, FunctionSpec, MethodOptions, ParamArity};

use smallvec::SmallVec;

use super::ast::{AstArena, CatchClause, ExprId, ExprKind, Range, StmtId, StmtKind, VarKind};
use super::decl_scope::{self, ScopeKind};
use super::lexer::{Kw, Punct, TokenKind, decode_string};
use super::{Parser, Token};
use crate::atom::Atom;
use crate::parser::PError as JsError;
use crate::error::Span;

/// The start, test and body of each `if` in a row of `else if`. Nearly all have only one, and
/// a vector would allocate for it.
type IfChain = SmallVec<[(u32, ExprId, StmtId); 1]>;

/// Statement position context for declaration restrictions.
#[derive(Clone, Copy)]
struct StmtPos {
    single: bool,
    allow_annex_b_fn: bool,
    allow_labelled_fn: bool,
}

impl StmtPos {
    const LIST: Self = Self {
        single: false,
        allow_annex_b_fn: false,
        allow_labelled_fn: false,
    };
    const SINGLE: Self = Self {
        single: true,
        allow_annex_b_fn: false,
        allow_labelled_fn: false,
    };
    const IF_CLAUSE: Self = Self {
        single: true,
        allow_annex_b_fn: true,
        allow_labelled_fn: false,
    };
    const LABEL_BODY: Self = Self {
        single: true,
        allow_annex_b_fn: true,
        allow_labelled_fn: true,
    };
}

impl Parser<'_> {
    pub(crate) fn parse_statement_list(
        &mut self,
        stop_at_brace: bool,
    ) -> Result<(SmallVec<[StmtId; 8]>, bool), JsError> {
        self.parse_statement_list_inner(stop_at_brace, true)
    }

    fn parse_statement_list_inner(
        &mut self,
        stop_at_brace: bool,
        allow_directives: bool,
    ) -> Result<(SmallVec<[StmtId; 8]>, bool), JsError> {
        let mut stmts: SmallVec<[StmtId; 8]> = SmallVec::new();
        let mut in_prologue = allow_directives;
        let mut directive_spans: Vec<Span> = Vec::new();
        let mut had_use_strict = false;
        loop {
            if self.at_eof() || (stop_at_brace && self.at_punct(Punct::RBrace)) {
                break;
            }
            let directive_candidate = in_prologue && self.current_is_string_token();
            let dir_span = self.cur.span;
            let raw_use_strict = directive_candidate
                && matches!(self.slice(dir_span), "\"use strict\"" | "'use strict'");
            let stmt = self.parse_statement(false)?;
            if directive_candidate && self.is_directive_stmt(stmt, dir_span) {
                directive_spans.push(dir_span);
                if raw_use_strict {
                    self.enter_strict(&directive_spans)?;
                    had_use_strict = true;
                }
            } else {
                in_prologue = false;
            }
            stmts.push(stmt);
        }
        Ok((stmts, had_use_strict))
    }

    /// Turns on strict mode and rejects earlier directives that strict code does not allow.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn enter_strict(&mut self, directives: &[Span]) -> Result<(), JsError> {
        if self.strict {
            return Ok(());
        }
        for &span in directives {
            let mut scratch = AstArena::new();
            let _ = decode_string(
                &mut scratch,
                self.source,
                span,
                true,
                self.decode_surrogates,
            )?;
        }
        self.strict = true;
        Ok(())
    }

    fn is_directive_stmt(&self, stmt: StmtId, dir_span: Span) -> bool {
        match &self.arena.stmt(stmt).kind {
            StmtKind::Expr { expr } => {
                let node = self.arena.expr(*expr);
                matches!(node.kind, ExprKind::String(_)) && node.span == dir_span
            }
            _ => false,
        }
    }

    pub(crate) fn parse_statement(&mut self, single_position: bool) -> Result<StmtId, JsError> {
        let pos = if single_position {
            StmtPos::SINGLE
        } else {
            StmtPos::LIST
        };
        self.parse_statement_pos(pos)
    }

    fn parse_statement_pos(&mut self, pos: StmtPos) -> Result<StmtId, JsError> {
        self.push_depth(self.cur.span)?;
        let res = self.parse_statement_inner(pos);
        self.pop_depth();
        let stmt = res?;
        if pos.allow_labelled_fn {
            return Ok(stmt);
        }
        let Some(function) = self.labelled_function(stmt) else {
            return Ok(stmt);
        };
        if pos.single {
            return Err(JsError::syntax(
                "Labelled function declaration is not allowed in a single-statement context",
                self.arena.stmt(stmt).span,
            ));
        }
        Ok(function)
    }

    /// The function declaration behind one or more labels. Nothing can jump to such a label.
    fn labelled_function(&self, stmt: StmtId) -> Option<StmtId> {
        let mut cur = stmt;
        while let StmtKind::Labeled { body, .. } = self.arena.stmt(cur).kind {
            cur = body;
        }
        let function = matches!(self.arena.stmt(cur).kind, StmtKind::FunctionDecl { .. });
        (cur != stmt && function).then_some(cur)
    }

    #[optimize(size)]
    fn parse_function_statement(
        &mut self,
        start: u32,
        is_async: bool,
        pos: StmtPos,
    ) -> Result<StmtId, JsError> {
        if pos.single {
            if !pos.allow_annex_b_fn || is_async {
                return Err(JsError::syntax(
                    "Function declaration cannot appear in a single-statement context",
                    self.cur.span,
                ));
            }
            if matches!(self.peek()?.kind, TokenKind::Punct(Punct::Star)) {
                return Err(JsError::syntax(
                    "Generators can only be declared at the top level or inside a block.",
                    self.cur.span,
                ));
            }
            if self.strict {
                return Err(JsError::syntax(
                    "In strict mode code, functions can only be declared at top level or inside a block",
                    self.cur.span,
                ));
            }
        }
        self.parse_function_declaration(start, is_async, pos.single)
    }

    fn parse_statement_inner(&mut self, pos: StmtPos) -> Result<StmtId, JsError> {
        let start = self.cur.span.start;
        match self.cur.kind {
            TokenKind::Punct(Punct::LBrace) => self.parse_block_statement(),
            TokenKind::Punct(Punct::Semicolon) => {
                let span = self.bump()?;
                Ok(self.arena.empty_stmt(span))
            }
            TokenKind::Keyword(Kw::Var) => self.parse_var_statement(VarKind::Var),
            TokenKind::Keyword(Kw::Const) => {
                if pos.single {
                    return Err(JsError::syntax(
                        "Lexical declaration cannot appear in a single-statement context",
                        self.cur.span,
                    ));
                }
                self.parse_var_statement(VarKind::Const)
            }
            TokenKind::Keyword(Kw::Function) => self.parse_function_statement(start, false, pos),
            TokenKind::Keyword(Kw::Class) => {
                if pos.single {
                    return Err(self.unexpected());
                }
                self.parse_class_declaration_statement()
            }
            TokenKind::Keyword(Kw::If) => self.parse_if_statement(),
            TokenKind::Keyword(Kw::For) => self.parse_for_statement(),
            TokenKind::Keyword(Kw::While) => self.parse_while_statement(),
            TokenKind::Keyword(Kw::Do) => self.parse_do_while_statement(),
            TokenKind::Keyword(Kw::Switch) => self.parse_switch_statement(),
            TokenKind::Keyword(Kw::Try) => self.parse_try_statement(),
            TokenKind::Keyword(Kw::Throw) => self.parse_throw_statement(),
            TokenKind::Keyword(Kw::Return) => self.parse_return_statement(),
            TokenKind::Keyword(Kw::Break) => self.parse_break_or_continue(true),
            TokenKind::Keyword(Kw::Continue) => self.parse_break_or_continue(false),
            TokenKind::Keyword(Kw::With) => self.parse_with_statement(),
            TokenKind::Keyword(Kw::Debugger) => {
                let span = self.bump()?;
                self.expect_semicolon()?;
                Ok(self
                    .arena
                    .push_stmt(StmtKind::Debugger, Span::new(span.start, self.prev_end)))
            }
            TokenKind::Keyword(Kw::Import) => self.parse_import_statement_or_expression(),
            TokenKind::Keyword(Kw::Export) => {
                Err(JsError::syntax("Unexpected token 'export'", self.cur.span))
            }
            TokenKind::Ident { .. } => self.parse_ident_statement(start, pos),
            _ => self.parse_expression_statement(),
        }
    }

    fn parse_ident_statement(&mut self, start: u32, pos: StmtPos) -> Result<StmtId, JsError> {
        if let Some(stmt) = self.try_parse_using_statement(pos.single)? {
            return Ok(stmt);
        }
        if self.at_contextual("let") && self.let_starts_declaration()? {
            let next = self.peek()?;
            // In a single-statement slot, a newline after `let` starts an ASI expression statement.
            let asi_expression = pos.single
                && next.line_terminator_before
                && !matches!(next.kind, TokenKind::Punct(Punct::LBracket));
            if !asi_expression {
                if pos.single {
                    return Err(JsError::syntax(
                        "Lexical declaration cannot appear in a single-statement context",
                        self.cur.span,
                    ));
                }
                return self.parse_var_statement(VarKind::Let);
            }
        }
        // Reading the second token twice is slow, and most statements have one of these next.
        // It rules out a label and an async function.
        let after = self.lexer.bytes.get(self.lexer.pos as usize);
        if matches!(after, Some(b'.' | b'(' | b'=' | b'[' | b',' | b';' | b'+')) {
            return self.parse_expression_statement();
        }
        let next = self.peek()?;
        if matches!(next.kind, TokenKind::Keyword(Kw::Function))
            && !next.line_terminator_before
            && self.at_contextual("async")
        {
            return self.parse_function_statement(start, true, pos);
        }
        if matches!(next.kind, TokenKind::Punct(Punct::Colon)) {
            return self.parse_labeled_statement(start);
        }
        self.parse_expression_statement()
    }

    #[optimize(size)]
    fn parse_import_statement_or_expression(&mut self) -> Result<StmtId, JsError> {
        let next = self.peek()?;
        if matches!(
            next.kind,
            TokenKind::Punct(Punct::LParen) | TokenKind::Punct(Punct::Dot)
        ) {
            return self.parse_expression_statement();
        }
        Err(JsError::syntax(
            "Cannot use import statement outside a module",
            self.cur.span,
        ))
    }

    fn parse_expression_statement(&mut self) -> Result<StmtId, JsError> {
        let expr = self.parse_expression()?;
        let start = self.arena.expr(expr).span.start;
        self.expect_semicolon()?;
        Ok(self.arena.stmt_expr(expr, Span::new(start, self.prev_end)))
    }

    pub(crate) fn parse_block_statement(&mut self) -> Result<StmtId, JsError> {
        self.parse_block_statement_inner(true)
    }

    /// Parses a block whose declarations the caller checks as a function scope.
    pub(crate) fn parse_block_statement_unchecked(&mut self) -> Result<StmtId, JsError> {
        self.parse_block_statement_inner(false)
    }

    fn parse_block_statement_inner(&mut self, check_scope: bool) -> Result<StmtId, JsError> {
        let start = self.expect_punct(Punct::LBrace)?.start;
        let saved_top_level = self.module_top_level;
        self.module_top_level = false;
        self.var_scopes.push();
        let scope = self.push_lazy_scope();
        let result = (|| {
            let (stmts, _) = self.parse_statement_list_inner(true, false)?;
            self.declare_lazy_block_lexicals(&stmts);
            let end = self.expect_punct(Punct::RBrace)?.end;
            if check_scope {
                decl_scope::check_scope_list(
                    &self.arena,
                    self.atoms,
                    self.var_scopes.top_mut(),
                    &stmts,
                    Range::EMPTY,
                    &[],
                    self.strict,
                    ScopeKind::Block,
                )?;
            }
            let range = self.arena.append_stmts(&stmts);
            Ok(self
                .arena
                .push_stmt(StmtKind::Block { body: range }, Span::new(start, end)))
        })();
        self.module_top_level = saved_top_level;
        if result.is_ok() {
            self.var_scopes.pop_scope();
            self.pop_lazy_scope(scope);
        }
        result
    }

    fn parse_if_statement(&mut self) -> Result<StmtId, JsError> {
        let mut start = self.expect_kw(Kw::If)?.start;
        let mut chain: IfChain = SmallVec::new();
        loop {
            self.expect_punct(Punct::LParen)?;
            let test = self.parse_expression()?;
            self.expect_punct(Punct::RParen)?;
            let consequent = self.parse_statement_pos(StmtPos::IF_CLAUSE)?;
            chain.push((start, test, consequent));
            if self.at_kw(Kw::Else) {
                self.bump()?;
                if self.at_kw(Kw::If) {
                    start = self.bump()?.start;
                    continue;
                }
                let alternate = self.parse_statement_pos(StmtPos::IF_CLAUSE)?;
                return Ok(self.build_if_chain(chain, alternate));
            }
            return Ok(self.build_if_chain(chain, StmtId::NONE));
        }
    }

    fn build_if_chain(&mut self, chain: IfChain, alternate: StmtId) -> StmtId {
        let mut acc = alternate;
        for (start, test, consequent) in chain.into_iter().rev() {
            let end = if acc.is_none() {
                self.arena.stmt(consequent).span.end
            } else {
                self.arena.stmt(acc).span.end
            };
            acc = self.arena.push_stmt(
                StmtKind::If {
                    test,
                    consequent,
                    alternate: acc,
                },
                Span::new(start, end),
            );
        }
        acc
    }

    fn parse_while_statement(&mut self) -> Result<StmtId, JsError> {
        let start = self.expect_kw(Kw::While)?.start;
        self.expect_punct(Punct::LParen)?;
        let test = self.parse_expression()?;
        self.expect_punct(Punct::RParen)?;
        let body = self.parse_loop_body()?;
        let end = self.arena.stmt(body).span.end;
        Ok(self
            .arena
            .push_stmt(StmtKind::While { test, body }, Span::new(start, end)))
    }

    #[inline(never)]
    #[optimize(size)]
    fn parse_do_while_statement(&mut self) -> Result<StmtId, JsError> {
        let start = self.expect_kw(Kw::Do)?.start;
        let body = self.parse_loop_body()?;
        self.expect_kw(Kw::While)?;
        self.expect_punct(Punct::LParen)?;
        let test = self.parse_expression()?;
        let end = self.expect_punct(Punct::RParen)?.end;
        let _ = self.eat_punct(Punct::Semicolon)?;
        Ok(self
            .arena
            .push_stmt(StmtKind::DoWhile { body, test }, Span::new(start, end)))
    }

    #[inline(always)]
    pub(crate) fn parse_loop_body(&mut self) -> Result<StmtId, JsError> {
        self.ctx.in_loop += 1;
        let body = self.parse_statement(true)?;
        self.ctx.in_loop -= 1;
        Ok(body)
    }

    #[optimize(size)]
    fn parse_switch_statement(&mut self) -> Result<StmtId, JsError> {
        let start = self.expect_kw(Kw::Switch)?.start;
        self.expect_punct(Punct::LParen)?;
        let discriminant = self.parse_expression()?;
        self.expect_punct(Punct::RParen)?;
        self.expect_punct(Punct::LBrace)?;
        self.var_scopes.push();
        let scope = self.push_lazy_scope();
        self.ctx.in_switch += 1;
        let cases = self.parse_switch_cases()?;
        self.ctx.in_switch -= 1;
        self.declare_lazy_switch_lexicals(&cases);
        self.pop_lazy_scope(scope);
        let end = self.expect_punct(Punct::RBrace)?.end;
        let mut all: SmallVec<[StmtId; 16]> = SmallVec::new();
        for case in &cases {
            all.extend_from_slice(self.arena.stmt_items(case.consequent));
        }
        let checked = decl_scope::check_scope_list(
            &self.arena,
            self.atoms,
            self.var_scopes.top_mut(),
            &all,
            Range::EMPTY,
            &[],
            self.strict,
            ScopeKind::Block,
        );
        self.var_scopes.pop_scope();
        checked?;
        let range = self.arena.append_cases(cases);
        Ok(self.arena.push_stmt(
            StmtKind::Switch {
                discriminant,
                cases: range,
            },
            Span::new(start, end),
        ))
    }

    #[optimize(size)]
    fn parse_switch_cases(&mut self) -> Result<Vec<super::ast::SwitchCase>, JsError> {
        let mut cases: Vec<super::ast::SwitchCase> = Vec::new();
        let mut has_default = false;
        while !self.at_punct(Punct::RBrace) {
            if self.at_eof() {
                return Err(self.unexpected());
            }
            let test = if self.eat_kw(Kw::Case)? {
                let expr = self.parse_expression()?;
                self.expect_punct(Punct::Colon)?;
                expr
            } else if self.at_kw(Kw::Default) {
                if has_default {
                    return Err(JsError::syntax(
                        "More than one default clause in switch statement",
                        self.cur.span,
                    ));
                }
                self.bump()?;
                self.expect_punct(Punct::Colon)?;
                has_default = true;
                ExprId::NONE
            } else {
                return Err(self.unexpected());
            };
            let mut consequent: SmallVec<[StmtId; 4]> = SmallVec::new();
            while !self.at_punct(Punct::RBrace)
                && !self.at_kw(Kw::Case)
                && !self.at_kw(Kw::Default)
                && !self.at_eof()
            {
                consequent.push(self.parse_statement(false)?);
            }
            let range = self.arena.append_stmts(&consequent);
            cases.push(super::ast::SwitchCase {
                test,
                consequent: range,
            });
        }
        Ok(cases)
    }

    #[optimize(size)]
    fn parse_try_statement(&mut self) -> Result<StmtId, JsError> {
        let start = self.expect_kw(Kw::Try)?.start;
        let block = self.parse_block_statement()?;
        let handler = self.parse_catch_clause()?;
        let finalizer = if self.eat_kw(Kw::Finally)? {
            self.parse_block_statement()?
        } else {
            StmtId::NONE
        };
        if handler.is_none() && finalizer.is_none() {
            return Err(JsError::syntax(
                "Missing catch or finally after try",
                self.cur.span,
            ));
        }
        let end = if finalizer.is_none() {
            self.arena.stmt(block).span.end
        } else {
            self.arena.stmt(finalizer).span.end
        };
        Ok(self.arena.push_stmt(
            StmtKind::Try {
                block,
                handler,
                finalizer,
            },
            Span::new(start, end),
        ))
    }

    #[optimize(size)]
    fn parse_catch_clause(&mut self) -> Result<Option<CatchClause>, JsError> {
        if !self.at_kw(Kw::Catch) {
            return Ok(None);
        }
        let catch_span = self.bump()?;
        let scope = self.push_lazy_scope();
        let param = if self.eat_punct(Punct::LParen)? {
            let pat = self.parse_binding_pattern(false)?;
            self.expect_punct(Punct::RParen)?;
            pat
        } else {
            super::ast::PatId::NONE
        };
        if !param.is_none() {
            self.declare_lazy_pattern_names(param);
        }
        self.var_scopes.push();
        let body = self.parse_block_statement()?;
        self.pop_lazy_scope(scope);
        let names = decl_scope::catch_names(&self.arena, self.atoms, param)?;
        let checked = decl_scope::check_catch_body(
            &self.arena,
            self.atoms,
            self.var_scopes.top(),
            param,
            &names,
            body,
        );
        self.var_scopes.pop_scope();
        checked?;
        let end = self.arena.stmt(body).span.end;
        Ok(Some(CatchClause {
            param,
            body,
            span: Span::new(catch_span.start, end),
        }))
    }

    #[inline(never)]
    #[optimize(size)]
    fn parse_throw_statement(&mut self) -> Result<StmtId, JsError> {
        let start = self.expect_kw(Kw::Throw)?.start;
        if self.cur.line_terminator_before {
            return Err(JsError::syntax(
                "Illegal newline after throw",
                self.cur.span,
            ));
        }
        let arg = self.parse_expression()?;
        self.expect_semicolon()?;
        Ok(self
            .arena
            .push_stmt(StmtKind::Throw { arg }, Span::new(start, self.prev_end)))
    }

    #[inline(never)]
    #[optimize(size)]
    fn parse_return_statement(&mut self) -> Result<StmtId, JsError> {
        if !self.ctx.allow_return {
            return Err(JsError::syntax("Illegal return statement", self.cur.span));
        }
        let start = self.expect_kw(Kw::Return)?.start;
        let arg = if self.cur.line_terminator_before || !self.token_starts_expression() {
            ExprId::NONE
        } else {
            self.parse_expression()?
        };
        self.expect_semicolon()?;
        Ok(self
            .arena
            .push_stmt(StmtKind::Return { arg }, Span::new(start, self.prev_end)))
    }

    #[optimize(size)]
    fn parse_break_or_continue(&mut self, is_break: bool) -> Result<StmtId, JsError> {
        let keyword = if is_break { Kw::Break } else { Kw::Continue };
        let start = self.expect_kw(keyword)?.start;
        let label = self.parse_optional_label()?;
        self.validate_jump_target(is_break, label)?;
        self.expect_semicolon()?;
        let span = Span::new(start, self.prev_end);
        if is_break {
            Ok(self.arena.push_stmt(StmtKind::Break { label }, span))
        } else {
            Ok(self.arena.push_stmt(StmtKind::Continue { label }, span))
        }
    }

    /// Parses a label identifier, rejecting one that is not a valid reference.
    #[optimize(size)]
    fn parse_label_token(&mut self) -> Result<(Atom, Span), JsError> {
        let token = self.cur;
        let has_escape = matches!(token.kind, TokenKind::Ident { has_escape: true });
        self.bump()?;
        let atom = self.intern_ident_span(token.span, has_escape)?;
        self.check_identifier_reference(atom, token.span, has_escape)?;
        Ok((atom, token.span))
    }

    fn parse_optional_label(&mut self) -> Result<Option<Atom>, JsError> {
        if self.cur.line_terminator_before || !self.at_ident() {
            return Ok(None);
        }
        Ok(Some(self.parse_label_token()?.0))
    }

    #[optimize(size)]
    fn validate_jump_target(&self, is_break: bool, label: Option<Atom>) -> Result<(), JsError> {
        if let Some(atom) = label {
            let found = self.labels.iter().rev().find(|(name, _)| *name == atom);
            let Some((_, is_iteration)) = found else {
                return Err(JsError::syntax("Undefined label", self.cur.span));
            };
            if !is_break && !is_iteration {
                return Err(JsError::syntax(
                    "Continue label must denote an iteration statement",
                    self.cur.span,
                ));
            }
            return Ok(());
        }
        if is_break {
            if self.ctx.in_loop == 0 && self.ctx.in_switch == 0 {
                return Err(JsError::syntax("Illegal break statement", self.cur.span));
            }
            return Ok(());
        }
        if self.ctx.in_loop == 0 {
            return Err(JsError::syntax(
                "Illegal continue statement: no surrounding iteration statement",
                self.cur.span,
            ));
        }
        Ok(())
    }

    #[inline(never)]
    #[optimize(size)]
    fn parse_with_statement(&mut self) -> Result<StmtId, JsError> {
        if self.strict {
            return Err(JsError::syntax(
                "Strict mode code may not include a with statement",
                self.cur.span,
            ));
        }
        self.has_with = true;
        let start = self.expect_kw(Kw::With)?.start;
        self.expect_punct(Punct::LParen)?;
        let object = self.parse_expression()?;
        self.expect_punct(Punct::RParen)?;
        let body = self.parse_statement(true)?;
        let end = self.arena.stmt(body).span.end;
        Ok(self
            .arena
            .push_stmt(StmtKind::With { object, body }, Span::new(start, end)))
    }

    #[optimize(size)]
    fn parse_labeled_statement(&mut self, start: u32) -> Result<StmtId, JsError> {
        let mut labels: Vec<(Atom, u32)> = Vec::new();
        let mut label_start = start;
        loop {
            let (atom, token_span) = self.parse_label_token()?;
            if self.label_names.contains(&atom) {
                let name = self.atom_text(atom);
                return Err(JsError::syntax(
                    format!("Label '{name}' has already been declared"),
                    token_span,
                ));
            }
            self.expect_punct(Punct::Colon)?;
            self.label_names.insert(atom);
            labels.push((atom, label_start));
            let next_is_label = matches!(self.cur.kind, TokenKind::Ident { .. })
                && matches!(self.peek()?.kind, TokenKind::Punct(Punct::Colon));
            if !next_is_label {
                break;
            }
            label_start = self.cur.span.start;
        }
        let is_iteration = self.lookahead_is_iteration_body()?;
        let label_count = labels.len();
        for &(atom, _) in &labels {
            self.labels.push((atom, is_iteration));
        }
        let res = self.parse_statement_pos(StmtPos::LABEL_BODY);
        for _ in 0..label_count {
            if let Some((atom, _)) = self.labels.pop() {
                self.label_names.remove(&atom);
            }
        }
        let body = res?;
        let mut acc = body;
        for (atom, start) in labels.into_iter().rev() {
            let end = self.arena.stmt(acc).span.end;
            acc = self.arena.push_stmt(
                StmtKind::Labeled {
                    label: atom,
                    body: acc,
                },
                Span::new(start, end),
            );
        }
        Ok(acc)
    }

    fn lookahead_is_iteration_body(&mut self) -> Result<bool, JsError> {
        let state = self.lexer.state();
        let mut token = self.cur;
        let result = self.lookahead_iteration_tokens(&mut token);
        self.lexer.restore(state);
        result
    }

    #[optimize(size)]
    fn lookahead_iteration_tokens(&mut self, token: &mut Token) -> Result<bool, JsError> {
        loop {
            match token.kind {
                TokenKind::Keyword(Kw::For | Kw::While | Kw::Do) => return Ok(true),
                TokenKind::Ident { .. } => {
                    let next = self.lexer.next_token()?;
                    if !matches!(next.kind, TokenKind::Punct(Punct::Colon)) {
                        return Ok(false);
                    }
                    *token = self.lexer.next_token()?;
                }
                _ => return Ok(false),
            }
        }
    }

    #[optimize(size)]
    pub(crate) fn let_starts_declaration(&mut self) -> Result<bool, JsError> {
        let next = self.peek()?;
        Ok(matches!(
            next.kind,
            TokenKind::Ident { .. } | TokenKind::Punct(Punct::LBracket | Punct::LBrace)
        ))
    }
}
