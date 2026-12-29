// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Object literal and property-name parsing.

use alloc::string::ToString;
use alloc::vec::Vec;

use super::super::ast::{ExprId, ExprKind, MethodKind, PropAst, PropId, PropKey};
use super::super::lexer::{Punct, TokenKind};
use super::super::stmt::{MethodOptions, ParamArity};
use super::super::{ObjEarlyError, Parser};
use crate::atom::Atom;
use crate::parser::PError as JsError;
use crate::error::Span;

#[derive(Clone, Copy)]
pub(crate) struct ShorthandInfo {
    pub(crate) atom: Atom,
    pub(crate) span: Span,
    pub(crate) has_escape: bool,
}

pub(crate) struct ParsedKey {
    pub(crate) key: PropKey,
    pub(crate) shorthand: Option<ShorthandInfo>,
}

/// The modifiers found before a property or class element key.
#[derive(Clone, Copy, Default)]
pub(crate) struct MethodModifiers {
    pub(crate) is_async: bool,
    pub(crate) is_generator: bool,
    pub(crate) accessor: Option<MethodKind>,
}

impl MethodModifiers {
    pub(crate) fn has(self) -> bool {
        self.is_async || self.is_generator || self.accessor.is_some()
    }
}

pub(crate) fn method_arity(kind: MethodKind) -> ParamArity {
    match kind {
        MethodKind::Get => ParamArity::Zero,
        MethodKind::Set => ParamArity::One,
        _ => ParamArity::Any,
    }
}

pub(crate) fn is_property_key_start(kind: TokenKind, allow_private: bool) -> bool {
    match kind {
        TokenKind::Ident
        | TokenKind::IdentEsc
        | TokenKind::String
        | TokenKind::Number
        | TokenKind::NumberLegacyOctal
        | TokenKind::BigInt
        | Punct::LBracket => true,
        TokenKind::PrivateIdent | TokenKind::PrivateIdentEsc => allow_private,
        k if k.is_keyword() => true,
        _ => false,
    }
}

impl Parser<'_> {
    fn is_webpack_module_key(&self, key: &PropKey) -> bool {
        match key {
            PropKey::Number(_) => true,
            PropKey::String(id) => {
                self.arena.strings.starts_with_ascii(*id, b"./")
                    || self.arena.strings.starts_with_ascii(*id, b"../")
            }
            _ => false,
        }
    }

    /// Parses the `async`, `get`, `set` and `*` modifiers before a method or field key.
    #[optimize(size)]
    pub(crate) fn parse_method_modifiers(
        &mut self,
        allow_private: bool,
    ) -> Result<MethodModifiers, JsError> {
        let mut modifiers = MethodModifiers::default();
        if self.at_contextual("async") {
            let next = self.peek()?;
            if !next.line_terminator_before
                && (is_property_key_start(next.kind, allow_private)
                    || matches!(next.kind, Punct::Star))
            {
                self.bump()?;
                modifiers.is_async = true;
                if self.at_punct(Punct::Star) {
                    self.bump()?;
                    modifiers.is_generator = true;
                }
            }
        }
        if !modifiers.has() && (self.at_contextual("get") || self.at_contextual("set")) {
            let next = self.peek()?;
            if is_property_key_start(next.kind, allow_private) {
                let kind = if self.at_contextual("get") {
                    MethodKind::Get
                } else {
                    MethodKind::Set
                };
                self.bump()?;
                modifiers.accessor = Some(kind);
            }
        }
        if !modifiers.has() && self.at_punct(Punct::Star) {
            self.bump()?;
            modifiers.is_generator = true;
        }
        Ok(modifiers)
    }

    pub(crate) fn parse_prop_key(&mut self) -> Result<ParsedKey, JsError> {
        let token = self.cur;
        let mut shorthand = None;
        let key = match token.kind {
            Punct::LBracket => {
                self.bump()?;
                let inner = self.with_in_allowed(|p| p.parse_assignment_expression())?;
                let _ = self.expect_punct(Punct::RBracket)?;
                PropKey::Computed(inner)
            }
            TokenKind::String => PropKey::String(self.parse_string_token()?.0),
            TokenKind::BigInt => {
                let span = self.bump()?;
                let digits = self.slice(span).trim_end_matches('n').replace('_', "");
                // Decimal tokens are already canonical. Convert only prefixed literals,
                // without rounding their values through the Number representation.
                let name = if digits.starts_with('0') && digits.len() > 1 {
                    crate::builtins::bigint_ops::from_str_ecma(&digits)
                        .ok_or_else(|| JsError::syntax("Invalid BigInt literal", span))?
                        .to_string()
                } else {
                    digits
                };
                PropKey::String(self.arena.intern_str(&name)?)
            }
            k @ (TokenKind::Number | TokenKind::NumberLegacyOctal) => {
                let legacy_octal = k == TokenKind::NumberLegacyOctal;
                let value = self.lexer.number_value;
                self.reject_legacy_octal(legacy_octal, token.span)?;
                self.bump()?;
                PropKey::Number(value)
            }
            k @ (TokenKind::Ident | TokenKind::IdentEsc) => {
                let has_escape = k == TokenKind::IdentEsc;
                self.bump()?;
                let atom = self.intern_ident_span(token.span, has_escape)?;
                shorthand = Some(ShorthandInfo {
                    atom,
                    span: token.span,
                    has_escape,
                });
                PropKey::Ident(atom)
            }
            k if k.is_keyword() => {
                self.bump()?;
                PropKey::Ident(self.intern_plain_ident(token.span))
            }
            _ => return Err(self.unexpected_token(token)),
        };
        Ok(ParsedKey { key, shorthand })
    }

    pub(crate) fn parse_object_literal(&mut self) -> Result<ExprId, JsError> {
        let start = self.expect_punct(Punct::LBrace)?.start;
        self.with_in_allowed(|p| p.parse_object_properties(start))
    }

    fn parse_object_properties(&mut self, start: u32) -> Result<ExprId, JsError> {
        let mut props: Vec<PropId> = Vec::new();
        let mut has_proto = false;
        let mut early: Option<ObjEarlyError> = None;
        while !self.at_punct(Punct::RBrace) {
            let prop = self.parse_object_property()?;
            props.push(prop);
            let error = match &self.arena.props[prop.0 as usize] {
                PropAst::CoverInitialized { .. } => {
                    Some(ObjEarlyError::CoverInit(Span::new(start, start)))
                }
                PropAst::Init {
                    key: PropKey::String(id),
                    ..
                } if self.arena.strings.eq_ascii(*id, "__proto__") => {
                    if has_proto {
                        Some(ObjEarlyError::DupProto(Span::new(start, start)))
                    } else {
                        has_proto = true;
                        None
                    }
                }
                _ => None,
            };
            early = early.or(error);
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        let end = self.expect_punct(Punct::RBrace)?.end;
        let range = self.arena.append_props(&props);
        let span = Span::new(start, end);
        let id = self
            .arena
            .push_expr(ExprKind::Object { props: range }, span);
        if let Some(error) = early {
            let error = match error {
                ObjEarlyError::CoverInit(_) => ObjEarlyError::CoverInit(span),
                ObjEarlyError::DupProto(_) => ObjEarlyError::DupProto(span),
            };
            self.pending_obj_errors.push((id, error));
        }
        Ok(id)
    }

    fn parse_object_property(&mut self) -> Result<PropId, JsError> {
        let prop_start = self.cur.span.start;
        if self.at_punct(Punct::Ellipsis) {
            self.bump()?;
            let arg = self.parse_assignment_expression()?;
            return Ok(self.arena.push_prop(PropAst::Spread { arg }));
        }
        let modifiers = self.parse_method_modifiers(false)?;
        let parsed = self.parse_prop_key()?;
        if modifiers.has() || self.at_punct(Punct::LParen) {
            if !self.at_punct(Punct::LParen) {
                return Err(self.unexpected());
            }
            let kind = modifiers.accessor.unwrap_or(MethodKind::Method);
            let func = self.parse_method_function(MethodOptions {
                start: prop_start,
                is_async: modifiers.is_async,
                is_generator: modifiers.is_generator,
                allow_super: true,
                allow_super_call: false,
                strict_override: None,
                arity: method_arity(kind),
                lazy_preparse: !matches!(parsed.key, PropKey::Computed(_))
                    && !self.is_webpack_module_key(&parsed.key),
            })?;
            return Ok(self.arena.push_prop(PropAst::Method {
                key: parsed.key,
                kind,
                func,
            }));
        }
        if self.at_punct(Punct::Colon) {
            self.bump()?;
            let value = self.parse_assignment_expression()?;
            if self.is_webpack_module_key(&parsed.key) {
                self.mark_immediate_function(value);
            }
            let key = self.normalize_proto_key(parsed.key)?;
            return Ok(self.arena.push_prop(PropAst::Init {
                key,
                value,
                shorthand: false,
            }));
        }
        let Some(info) = parsed.shorthand else {
            return Err(self.unexpected());
        };
        self.check_identifier_reference(info.atom, info.span, info.has_escape)?;
        self.note_lazy_ref(info.atom);
        if self.at_punct(Punct::Assign) {
            self.bump()?;
            let init = self.parse_assignment_expression()?;
            return Ok(self.arena.push_prop(PropAst::CoverInitialized {
                name: info.atom,
                init,
            }));
        }
        let value = self.arena.expr_ident(info.atom, info.span);
        Ok(self.arena.push_prop(PropAst::Init {
            key: PropKey::Ident(info.atom),
            value,
            shorthand: true,
        }))
    }

    #[optimize(size)]
    fn normalize_proto_key(&mut self, key: PropKey) -> Result<PropKey, JsError> {
        if let PropKey::Ident(atom) = key
            && self.atom_is(atom, "__proto__")
        {
            return Ok(PropKey::String(self.arena.intern_str("__proto__")?));
        }
        Ok(key)
    }
}
