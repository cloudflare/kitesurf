// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Object literal and property-name parsing.

use smallvec::SmallVec;

use super::super::ast::{ExprId, ExprKind, MethodKind, PropAst, PropId, PropKey};
use super::super::lexer::{Punct, TokenKind};
use super::super::stmt::{MethodOptions, ParamArity};
use super::super::Parser;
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

fn is_property_key_start(kind: TokenKind) -> bool {
    matches!(
        kind,
        TokenKind::Ident { .. }
            | TokenKind::Keyword(_)
            | TokenKind::String
            | TokenKind::Number { .. }
            | TokenKind::BigInt
            | TokenKind::Punct(Punct::LBracket)
    )
}

impl Parser<'_> {
    pub(crate) fn parse_prop_key(&mut self) -> Result<ParsedKey, JsError> {
        let token = self.cur;
        match token.kind {
            TokenKind::Punct(Punct::LBracket) => {
                self.bump()?;
                let inner = self.with_in_allowed(|p| p.parse_assignment_expression())?;
                let _ = self.expect_punct(Punct::RBracket)?;
                Ok(ParsedKey {
                    key: PropKey::Computed(inner),
                    shorthand: None,
                })
            }
            TokenKind::String => {
                let (id, _) = self.parse_string_token()?;
                Ok(ParsedKey {
                    key: PropKey::String(id),
                    shorthand: None,
                })
            }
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
                Ok(ParsedKey {
                    key: PropKey::String(self.arena.intern_str(&name)),
                    shorthand: None,
                })
            }
            TokenKind::Number {
                value,
                legacy_octal,
            } => {
                if legacy_octal && self.strict {
                    return Err(JsError::syntax(
                        "Legacy octal literals are not allowed in strict mode",
                        token.span,
                    ));
                }
                self.bump()?;
                Ok(ParsedKey {
                    key: PropKey::Number(value),
                    shorthand: None,
                })
            }
            TokenKind::Ident { has_escape } => {
                self.bump()?;
                let atom = self.intern_ident_span(token.span, has_escape)?;
                Ok(ParsedKey {
                    key: PropKey::Ident(atom),
                    shorthand: Some(ShorthandInfo {
                        atom,
                        span: token.span,
                        has_escape,
                    }),
                })
            }
            TokenKind::Keyword(_) => {
                self.bump()?;
                let atom = self.atoms.intern(self.slice(token.span));
                Ok(ParsedKey {
                    key: PropKey::Ident(atom),
                    shorthand: None,
                })
            }
            _ => Err(JsError::syntax("Expected property name", token.span)),
        }
    }

    pub(crate) fn parse_object_literal(&mut self) -> Result<ExprId, JsError> {
        let start = self.expect_punct(Punct::LBrace)?.start;
        self.with_in_allowed(|p| p.parse_object_properties(start))
    }

    fn parse_object_properties(&mut self, start: u32) -> Result<ExprId, JsError> {
        let mut props: SmallVec<[PropId; 8]> = SmallVec::new();
        let mut has_proto = false;
        while !self.at_punct(Punct::RBrace) {
            let prop = self.parse_object_property(&mut has_proto)?;
            props.push(prop);
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        let end = self.expect_punct(Punct::RBrace)?.end;
        let range = self.arena.append_props(&props);
        Ok(self
            .arena
            .push_expr(ExprKind::Object { props: range }, Span::new(start, end)))
    }

    fn parse_object_property(&mut self, has_proto: &mut bool) -> Result<PropId, JsError> {
        let prop_start = self.cur.span.start;
        if self.at_punct(Punct::Ellipsis) {
            self.bump()?;
            let arg = self.parse_assignment_expression()?;
            return Ok(self.arena.push_prop(PropAst::Spread { arg }));
        }
        let mut is_async = false;
        let mut is_generator = false;
        let mut accessor: Option<MethodKind> = None;
        if self.at_contextual("async") {
            let next = self.peek()?;
            if !next.line_terminator_before
                && (is_property_key_start(next.kind)
                    || matches!(next.kind, TokenKind::Punct(Punct::Star)))
            {
                self.bump()?;
                is_async = true;
                if self.at_punct(Punct::Star) {
                    self.bump()?;
                    is_generator = true;
                }
            }
        }
        if !is_async
            && !is_generator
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
                accessor = Some(kind);
            }
        }
        if !is_async && !is_generator && accessor.is_none() && self.at_punct(Punct::Star) {
            self.bump()?;
            is_generator = true;
        }
        let parsed = self.parse_prop_key()?;
        let has_modifiers = is_async || is_generator || accessor.is_some();
        if has_modifiers || self.at_punct(Punct::LParen) {
            if !self.at_punct(Punct::LParen) {
                return Err(JsError::syntax("Expected '('", self.cur.span));
            }
            let kind = accessor.unwrap_or(MethodKind::Method);
            let arity = match kind {
                MethodKind::Get => ParamArity::Zero,
                MethodKind::Set => ParamArity::One,
                _ => ParamArity::Any,
            };
            let func = self.parse_method_function(MethodOptions {
                start: prop_start,
                is_async,
                is_generator,
                allow_super: true,
                allow_super_call: false,
                strict_override: None,
                arity,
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
            self.check_duplicate_proto(parsed.key, has_proto)?;
            return Ok(self.arena.push_prop(PropAst::Init {
                key: parsed.key,
                value,
                shorthand: false,
            }));
        }
        let Some(info) = parsed.shorthand else {
            return Err(JsError::syntax("Expected ':'", self.cur.span));
        };
        self.check_identifier_reference(info.atom, info.span, info.has_escape)?;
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

    fn check_duplicate_proto(&mut self, key: PropKey, has_proto: &mut bool) -> Result<(), JsError> {
        let is_proto = match key {
            PropKey::Ident(atom) => self.atom_is(atom, "__proto__"),
            PropKey::String(id) => self.arena.strings.eq_ascii(id, "__proto__"),
            PropKey::Number(_) | PropKey::Computed(_) | PropKey::Private(_) => false,
        };
        if !is_proto {
            return Ok(());
        }
        if *has_proto {
            return Err(JsError::syntax(
                "Duplicate __proto__ fields are not allowed in object literals",
                self.prev_end_span(),
            ));
        }
        *has_proto = true;
        Ok(())
    }

    fn prev_end_span(&self) -> Span {
        Span::new(self.prev_end, self.prev_end)
    }
}
