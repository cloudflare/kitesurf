// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Class declarations, class expressions, private names, and static blocks.

use smallvec::SmallVec;

use super::ast::{
    ClassAst, ClassElementAst, ClassId, ExprId, ExprKind, MethodKind, PropKey, Range, StmtId,
    StmtKind,
};
use super::lexer::{Kw, Punct, TokenKind};
use super::stmt::{MethodOptions, ParamArity};
use super::{Parser, ScopeEnter};
use crate::atom::Atom;
use crate::parser::PError as JsError;
use crate::error::Span;

#[derive(Clone, Copy)]
struct PrivateEntry {
    atom: Atom,
    accessor_bits: u8,
    is_static: bool,
}

fn is_property_key_start(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Ident { .. }
            | TokenKind::PrivateIdent { .. }
            | TokenKind::Keyword(_)
            | TokenKind::String
            | TokenKind::Number { .. }
            | TokenKind::BigInt
            | TokenKind::Punct(Punct::LBracket)
    )
}

impl Parser<'_> {
    pub(crate) fn parse_class_expression(&mut self) -> Result<ExprId, JsError> {
        let (class, span) = self.parse_class_after_keyword(false)?;
        Ok(self.arena.push_expr(ExprKind::Class(class), span))
    }

    pub(crate) fn parse_class_declaration_statement(&mut self) -> Result<StmtId, JsError> {
        let (class, span) = self.parse_class_after_keyword(true)?;
        Ok(self.arena.push_stmt(StmtKind::ClassDecl { class }, span))
    }

    pub(crate) fn parse_class_after_keyword(
        &mut self,
        require_name: bool,
    ) -> Result<(ClassId, Span), JsError> {
        let start = self.expect_kw(Kw::Class)?.start;
        let saved_strict = self.strict;
        self.strict = true;
        let name = self.parse_class_name(require_name)?;
        let heritage = if self.eat_kw(Kw::Extends)? {
            self.push_depth(self.cur.span)?;
            let heritage = self.parse_lhs_expression();
            self.pop_depth();
            heritage?
        } else {
            ExprId::NONE
        };
        let derived = !heritage.is_none();
        self.expect_punct(Punct::LBrace)?;
        let range = self.parse_class_elements(derived)?;
        let end = self.expect_punct(Punct::RBrace)?.end;
        self.strict = saved_strict;
        let span = Span::new(start, end);
        let id = self.arena.push_class(ClassAst {
            name: name.map(|(atom, _)| atom),
            heritage,
            elems: range,
            span,
        });
        Ok((id, span))
    }

    fn parse_class_name(&mut self, require_name: bool) -> Result<Option<(Atom, Span)>, JsError> {
        if matches!(self.cur.kind, TokenKind::Ident { .. }) {
            return Ok(Some(self.parse_binding_identifier(false)?));
        }
        if require_name {
            return Err(JsError::syntax(
                "Class declaration requires a name",
                self.cur.span,
            ));
        }
        Ok(None)
    }

    /// Not inlined, because a class in the `extends` of another one needs none of this space.
    /// Such classes nest deeper than those in methods.
    #[inline(never)]
    fn parse_class_elements(&mut self, derived: bool) -> Result<Range, JsError> {
        let mut elems: SmallVec<[ClassElementAst; 4]> = SmallVec::new();
        let mut state = ClassElementState {
            derived,
            has_constructor: false,
            private_names: SmallVec::new(),
        };
        while !self.at_punct(Punct::RBrace) && !self.at_eof() {
            if self.eat_punct(Punct::Semicolon)? {
                continue;
            }
            let elem = self.parse_class_element(&mut state)?;
            elems.push(elem);
        }
        if self.at_eof() {
            return Err(JsError::syntax("Unexpected end of input", self.cur.span));
        }
        Ok(self.arena.append_class_elems(elems))
    }

    fn parse_class_element(
        &mut self,
        state: &mut ClassElementState,
    ) -> Result<ClassElementAst, JsError> {
        let start = self.cur.span.start;
        let mut is_static = false;
        if self.at_contextual("static") {
            let next = self.peek()?;
            if matches!(next.kind, TokenKind::Punct(Punct::LBrace)) {
                return self.parse_static_block(start);
            }
            let name_only = matches!(
                next.kind,
                TokenKind::Punct(Punct::LParen | Punct::Assign | Punct::Semicolon | Punct::RBrace)
            );
            if !name_only {
                self.bump()?;
                is_static = true;
            }
        }
        let mut is_accessor_field = false;
        if self.at_contextual("accessor") {
            let next = self.peek()?;
            if !next.line_terminator_before && is_property_key_start(next.kind) {
                self.bump()?;
                is_accessor_field = true;
            }
        }
        let mut is_async = false;
        let mut is_generator = false;
        let mut accessor: Option<MethodKind> = None;
        let method_start = self.cur.span.start;
        if !is_accessor_field {
            self.parse_method_modifiers(&mut is_async, &mut is_generator, &mut accessor)?;
        }
        let key = self.parse_class_element_key()?;
        let has_modifiers = is_async || is_generator || accessor.is_some();
        if has_modifiers || self.at_punct(Punct::LParen) {
            if is_accessor_field {
                return Err(JsError::syntax(
                    "Auto-accessor cannot be a method",
                    self.cur.span,
                ));
            }
            let elem = self.finish_class_method(
                method_start,
                key,
                is_static,
                is_async,
                is_generator,
                accessor,
                state,
            )?;
            return Ok(elem);
        }
        self.finish_class_field(start, key, is_static, is_accessor_field, state)
    }

    fn parse_method_modifiers(
        &mut self,
        is_async: &mut bool,
        is_generator: &mut bool,
        accessor: &mut Option<MethodKind>,
    ) -> Result<(), JsError> {
        if self.at_contextual("async") {
            let next = self.peek()?;
            if !next.line_terminator_before
                && (is_property_key_start(next.kind)
                    || matches!(next.kind, TokenKind::Punct(Punct::Star)))
            {
                self.bump()?;
                *is_async = true;
                if self.at_punct(Punct::Star) {
                    self.bump()?;
                    *is_generator = true;
                }
            }
        }
        if !*is_async
            && !*is_generator
            && accessor.is_none()
            && (self.at_contextual("get") || self.at_contextual("set"))
        {
            let next = self.peek()?;
            if is_property_key_start(next.kind) {
                let kind = if self.at_contextual("get") {
                    MethodKind::Get
                } else {
                    MethodKind::Set
                };
                self.bump()?;
                *accessor = Some(kind);
            }
        }
        if !*is_async && !*is_generator && accessor.is_none() && self.at_punct(Punct::Star) {
            self.bump()?;
            *is_generator = true;
        }
        Ok(())
    }

    fn parse_class_element_key(&mut self) -> Result<PropKey, JsError> {
        let token = self.cur;
        if let TokenKind::PrivateIdent { has_escape } = token.kind {
            self.bump()?;
            let inner = Span::new(token.span.start + 1, token.span.end);
            let atom = if has_escape {
                self.intern_ident_span(inner, true)?
            } else {
                self.atoms.intern(self.slice(inner))
            };
            return Ok(PropKey::Private(atom));
        }
        Ok(self.parse_prop_key()?.key)
    }

    #[allow(clippy::too_many_arguments)]
    fn finish_class_method(
        &mut self,
        start: u32,
        key: PropKey,
        is_static: bool,
        is_async: bool,
        is_generator: bool,
        accessor: Option<MethodKind>,
        state: &mut ClassElementState,
    ) -> Result<ClassElementAst, JsError> {
        self.reject_private_constructor(key)?;
        if !self.at_punct(Punct::LParen) {
            return Err(JsError::syntax("Expected '('", self.cur.span));
        }
        let constructor_name = !is_static && self.key_is_name(key, "constructor");
        if constructor_name {
            if is_async || is_generator || accessor.is_some() {
                return Err(JsError::syntax(
                    "Class constructor may not be an async method or accessor",
                    self.cur.span,
                ));
            }
            if state.has_constructor {
                return Err(JsError::syntax(
                    "A class may only have one constructor",
                    self.cur.span,
                ));
            }
            state.has_constructor = true;
        }
        if is_static && self.key_is_name(key, "prototype") {
            return Err(JsError::syntax(
                "Classes may not have a static property named 'prototype'",
                self.cur.span,
            ));
        }
        let kind = if constructor_name {
            MethodKind::Constructor
        } else {
            accessor.unwrap_or(MethodKind::Method)
        };
        if let PropKey::Private(atom) = key {
            let bits = match kind {
                MethodKind::Get => 2,
                MethodKind::Set => 4,
                _ => 1,
            };
            self.record_private_name(state, atom, bits, is_static, self.cur.span)?;
        }
        let arity = match kind {
            MethodKind::Get => ParamArity::Zero,
            MethodKind::Set => ParamArity::One,
            _ => ParamArity::Any,
        };
        let allow_super_call = kind == MethodKind::Constructor && state.derived;
        let func = self.parse_method_function(MethodOptions {
            start,
            is_async,
            is_generator,
            allow_super: true,
            allow_super_call,
            strict_override: Some(true),
            arity,
        })?;
        Ok(ClassElementAst::Method {
            key,
            kind,
            is_static,
            func,
        })
    }

    fn finish_class_field(
        &mut self,
        start: u32,
        key: PropKey,
        is_static: bool,
        is_accessor: bool,
        state: &mut ClassElementState,
    ) -> Result<ClassElementAst, JsError> {
        self.reject_private_constructor(key)?;
        if self.key_is_name(key, "constructor") {
            return Err(JsError::syntax(
                "Classes may not have a field named 'constructor'",
                self.cur.span,
            ));
        }
        if is_static && self.key_is_name(key, "prototype") {
            return Err(JsError::syntax(
                "Classes may not have a static property named 'prototype'",
                self.cur.span,
            ));
        }
        if let PropKey::Private(atom) = key {
            self.record_private_name(state, atom, 1, is_static, self.cur.span)?;
        }
        let value = if self.eat_punct(Punct::Assign)? {
            let outer = self.ctx;
            self.ctx.allow_super = true;
            self.ctx.allow_super_call = false;
            self.ctx.in_function = true;
            self.ctx.class_init = true;
            self.ctx.allow_await = false;
            self.ctx.await_reserved = self.is_module;
            self.ctx.in_generator = false;
            self.ctx.yield_reserved = true;
            let value = self.with_in_allowed(|p| p.parse_assignment_expression());
            self.ctx = outer;
            value?
        } else {
            ExprId::NONE
        };
        self.finish_class_field_terminator()?;
        let _ = start;
        Ok(ClassElementAst::Field {
            key,
            value,
            is_static,
            is_accessor,
        })
    }

    fn finish_class_field_terminator(&mut self) -> Result<(), JsError> {
        if self.at_punct(Punct::Semicolon) {
            self.bump()?;
            return Ok(());
        }
        if self.at_punct(Punct::RBrace) || self.cur.line_terminator_before {
            return Ok(());
        }
        Err(JsError::syntax("Expected ';'", self.cur.span))
    }

    fn record_private_name(
        &self,
        state: &mut ClassElementState,
        atom: Atom,
        bits: u8,
        is_static: bool,
        span: Span,
    ) -> Result<(), JsError> {
        for entry in &mut state.private_names {
            if entry.atom != atom {
                continue;
            }
            let pair =
                (entry.accessor_bits == 2 && bits == 4) || (entry.accessor_bits == 4 && bits == 2);
            if pair && entry.is_static == is_static {
                entry.accessor_bits = 6;
                return Ok(());
            }
            return Err(JsError::syntax(
                "Identifier has already been declared",
                span,
            ));
        }
        state.private_names.push(PrivateEntry {
            atom,
            accessor_bits: bits,
            is_static,
        });
        Ok(())
    }

    fn parse_static_block(&mut self, start: u32) -> Result<ClassElementAst, JsError> {
        self.expect_contextual_token("static")?;
        let saved = self.enter_function_scope(ScopeEnter {
            strict: true,
            is_async: false,
            is_generator: false,
            is_arrow: false,
            allow_super: true,
            allow_super_call: false,
            allow_return: false,
        });
        self.ctx.await_reserved = true;
        self.ctx.allow_await = false;
        self.ctx.yield_reserved = true;
        self.ctx.class_init = true;
        let block = self.parse_block_statement()?;
        let body = match &self.arena.stmt(block).kind {
            StmtKind::Block { body } => *body,
            _ => super::Range::EMPTY,
        };
        let end = self.arena.stmt(block).span.end;
        let _ = self.restore_scope(saved);
        Ok(ClassElementAst::StaticBlock {
            body,
            span: Span::new(start, end),
        })
    }

    fn expect_contextual_token(&mut self, name: &str) -> Result<Span, JsError> {
        if !self.at_contextual(name) {
            return Err(JsError::syntax(
                format!("Expected '{}'", name),
                self.cur.span,
            ));
        }
        self.bump()
    }

    pub(crate) fn key_is_name(&self, key: PropKey, name: &str) -> bool {
        match key {
            PropKey::Ident(atom) => self.atom_is(atom, name),
            PropKey::String(id) => self.arena.strings.eq_ascii(id, name),
            _ => false,
        }
    }

    fn reject_private_constructor(&self, key: PropKey) -> Result<(), JsError> {
        if let PropKey::Private(atom) = key
            && self.atom_is(atom, "constructor")
        {
            return Err(JsError::syntax(
                "Classes may not have a private element named '#constructor'",
                self.cur.span,
            ));
        }
        Ok(())
    }
}

struct ClassElementState {
    derived: bool,
    has_constructor: bool,
    private_names: SmallVec<[PrivateEntry; 8]>,
}
