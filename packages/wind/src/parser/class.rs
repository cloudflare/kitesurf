// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Class declarations, class expressions, private names, and static blocks.

use alloc::format;
use alloc::vec::Vec;

use super::ast::{
    ClassAst, ClassElementAst, ClassId, ExprId, ExprKind, MethodKind, PropKey, Range, StmtId,
    StmtKind,
};
use super::decl_scope::{self, ScopeKind};
use super::expr::{MethodModifiers, is_property_key_start, method_arity};
use super::lexer::{Kw, Punct, TokenKind};
use super::stmt::MethodOptions;
use super::{Parser, ScopeEnter};
use crate::atom::Atom;
use crate::parser::PError as JsError;
use crate::error::Span;
use crate::small_map::SmallMap;

#[derive(Clone, Copy)]
struct PrivateEntry {
    accessor_bits: u8,
    is_static: bool,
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

    #[optimize(size)]
    pub(crate) fn parse_class_after_keyword(
        &mut self,
        require_name: bool,
    ) -> Result<(ClassId, Span), JsError> {
        let start = self.expect_kw(Kw::Class)?.start;
        let saved_strict = self.strict;
        self.strict = true;
        let name = if matches!(self.cur.kind, TokenKind::Ident | TokenKind::IdentEsc) {
            Some(self.parse_binding_identifier(false)?)
        } else if require_name {
            return Err(self.unexpected());
        } else {
            None
        };
        let scope = self.push_lazy_scope();
        if let Some((atom, _)) = &name {
            self.declare_lazy_name(*atom);
        }
        let heritage = if self.eat_kw(Kw::Extends)? {
            self.push_depth(self.cur.span)?;
            let heritage = self.parse_lhs_expression();
            self.pop_depth();
            heritage?
        } else {
            ExprId::NONE
        };
        let derived = !heritage.is_none();
        let priv_mark = self.private_uses.len();
        self.expect_punct(Punct::LBrace)?;
        let elems = self.parse_class_elements(derived, priv_mark)?;
        let end = self.expect_punct(Punct::RBrace)?.end;
        self.pop_lazy_scope(scope);
        self.strict = saved_strict;
        let range = self.arena.append_class_elems(elems);
        let span = Span::new(start, end);
        let id = self.arena.push_class(ClassAst {
            name: name.map(|(atom, _)| atom),
            heritage,
            elems: range,
            span,
        });
        Ok((id, span))
    }

    #[optimize(size)]
    fn parse_class_elements(
        &mut self,
        derived: bool,
        priv_mark: usize,
    ) -> Result<Vec<ClassElementAst>, JsError> {
        let mut elems: Vec<ClassElementAst> = Vec::new();
        let mut state = ClassElementState {
            derived,
            ..ClassElementState::default()
        };
        while !self.at_punct(Punct::RBrace) && !self.at_eof() {
            if self.eat_punct(Punct::Semicolon)? {
                continue;
            }
            let elem = self.parse_class_element(&mut state)?;
            elems.push(elem);
        }
        if self.at_eof() {
            return Err(self.unexpected());
        }
        let mut write = priv_mark;
        for read in priv_mark..self.private_uses.len() {
            let entry = self.private_uses[read];
            if !state.private_names.contains_key(&entry.0) {
                self.private_uses[write] = entry;
                write += 1;
            }
        }
        self.private_uses.truncate(write);
        Ok(elems)
    }

    #[optimize(size)]
    fn parse_class_element(
        &mut self,
        state: &mut ClassElementState,
    ) -> Result<ClassElementAst, JsError> {
        let start = self.cur.span.start;
        let mut is_static = false;
        if self.at_contextual("static") {
            let next = self.peek()?;
            if matches!(next.kind, Punct::LBrace) {
                return self.parse_static_block(start);
            }
            let name_only = matches!(
                next.kind,
                Punct::LParen | Punct::Assign | Punct::Semicolon | Punct::RBrace
            );
            if !name_only {
                self.bump()?;
                is_static = true;
            }
        }
        let mut is_accessor_field = false;
        if self.at_contextual("accessor") {
            let next = self.peek()?;
            if !next.line_terminator_before && is_property_key_start(next.kind, true) {
                self.bump()?;
                is_accessor_field = true;
            }
        }
        let method_start = self.cur.span.start;
        let modifiers = if is_accessor_field {
            MethodModifiers::default()
        } else {
            self.parse_method_modifiers(true)?
        };
        let key = self.parse_class_element_key()?;
        if modifiers.has() || self.at_punct(Punct::LParen) {
            if is_accessor_field {
                return Err(JsError::syntax(
                    "Auto-accessor cannot be a method",
                    self.cur.span,
                ));
            }
            return self.finish_class_method(method_start, key, is_static, modifiers, state);
        }
        self.finish_class_field(key, is_static, is_accessor_field, state)
    }

    #[optimize(size)]
    fn parse_class_element_key(&mut self) -> Result<PropKey, JsError> {
        let token = self.cur;
        if let k @ (TokenKind::PrivateIdent | TokenKind::PrivateIdentEsc) = token.kind {
            let has_escape = k == TokenKind::PrivateIdentEsc;
            self.bump()?;
            return Ok(PropKey::Private(
                self.intern_private_name(token, has_escape)?,
            ));
        }
        Ok(self.parse_prop_key()?.key)
    }

    #[optimize(size)]
    fn finish_class_method(
        &mut self,
        start: u32,
        key: PropKey,
        is_static: bool,
        modifiers: MethodModifiers,
        state: &mut ClassElementState,
    ) -> Result<ClassElementAst, JsError> {
        let MethodModifiers {
            is_async,
            is_generator,
            accessor,
        } = modifiers;
        self.reject_private_constructor(key)?;
        if !self.at_punct(Punct::LParen) {
            return Err(self.unexpected());
        }
        let constructor_name = !is_static && self.key_is_name(key, "constructor");
        if constructor_name {
            if is_async || is_generator || accessor.is_some() {
                return Err(JsError::syntax(
                    "Class constructor may not be an accessor",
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
        let arity = method_arity(kind);
        let allow_super_call = kind == MethodKind::Constructor && state.derived;
        let func = self.parse_method_function(MethodOptions {
            start,
            is_async,
            is_generator,
            allow_super: true,
            allow_super_call,
            strict_override: Some(true),
            arity,
            lazy_preparse: !matches!(
                key,
                PropKey::Computed(_) | PropKey::Private(_) | PropKey::Number(_)
            ),
        })?;
        Ok(ClassElementAst::Method {
            key,
            kind,
            is_static,
            func,
        })
    }

    #[optimize(size)]
    fn finish_class_field(
        &mut self,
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
            let saved_top_level_code = self.top_level_code;
            self.top_level_code = false;
            self.ctx.allow_super = true;
            self.ctx.allow_super_call = false;
            self.ctx.in_function = true;
            self.ctx.class_init = true;
            self.ctx.allow_await = false;
            self.ctx.await_reserved = self.is_module;
            self.ctx.in_generator = false;
            self.ctx.yield_reserved = true;
            let scope = self.push_lazy_scope();
            self.declare_lazy_specials(false);
            let value = self.with_in_allowed(|p| p.parse_assignment_expression());
            self.top_level_code = saved_top_level_code;
            self.pop_lazy_scope(scope);
            self.ctx = outer;
            value?
        } else {
            ExprId::NONE
        };
        self.finish_class_field_terminator()?;
        Ok(ClassElementAst::Field {
            key,
            value,
            is_static,
            is_accessor,
        })
    }

    #[optimize(size)]
    fn finish_class_field_terminator(&mut self) -> Result<(), JsError> {
        if self.at_punct(Punct::Semicolon) {
            self.bump()?;
            return Ok(());
        }
        if self.at_punct(Punct::RBrace) || self.cur.line_terminator_before {
            return Ok(());
        }
        Err(self.unexpected())
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn record_private_name(
        &self,
        state: &mut ClassElementState,
        atom: Atom,
        bits: u8,
        is_static: bool,
        span: Span,
    ) -> Result<(), JsError> {
        if let Some(entry) = state.private_names.get_mut(&atom) {
            let pair =
                (entry.accessor_bits == 2 && bits == 4) || (entry.accessor_bits == 4 && bits == 2);
            if pair && entry.is_static == is_static {
                entry.accessor_bits = 6;
                return Ok(());
            }
            let name = self.atom_text(atom).trim_start_matches('#');
            return Err(JsError::syntax(
                format!("Identifier '#{name}' has already been declared"),
                span,
            ));
        }
        state.private_names.insert(
            atom,
            PrivateEntry {
                accessor_bits: bits,
                is_static,
            },
        );
        Ok(())
    }

    #[optimize(size)]
    fn parse_static_block(&mut self, start: u32) -> Result<ClassElementAst, JsError> {
        self.bump()?;
        let saved = self.enter_function_scope(ScopeEnter {
            allow_super: true,
            allow_return: false,
            bind_arguments: false,
            ..ScopeEnter::new(true, false, false)
        });
        self.push_lazy_body_scope();
        self.ctx.await_reserved = true;
        self.ctx.allow_await = false;
        self.ctx.yield_reserved = true;
        self.ctx.class_init = true;
        self.var_scopes.push();
        let block = self.parse_block_statement_unchecked()?;
        let body = match &self.arena.stmt(block).kind {
            StmtKind::Block { body } => *body,
            _ => Range::EMPTY,
        };
        let end = self.arena.stmt(block).span.end;
        let checked = decl_scope::check_scope_list(
            &self.arena,
            self.atoms,
            self.var_scopes.top_mut(),
            self.arena.stmt_items(body),
            Range::EMPTY,
            &[],
            true,
            ScopeKind::TopLevel,
        );
        self.var_scopes.pop_boundary();
        checked?;
        self.restore_scope(saved, body, false, None);
        Ok(ClassElementAst::StaticBlock {
            body,
            span: Span::new(start, end),
        })
    }

    pub(crate) fn key_is_name(&self, key: PropKey, name: &str) -> bool {
        match key {
            PropKey::Ident(atom) => self.atom_is(atom, name),
            PropKey::String(id) => self.arena.strings.eq_ascii(id, name),
            _ => false,
        }
    }

    #[optimize(size)]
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

#[derive(Default)]
struct ClassElementState {
    derived: bool,
    has_constructor: bool,
    private_names: SmallMap<Atom, PrivateEntry>,
}
