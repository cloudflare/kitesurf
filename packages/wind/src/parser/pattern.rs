// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Binding patterns, formal parameters, and early-error validators.

use alloc::vec::Vec;

pub(crate) use super::decl_scope::collect_pat_names;

use super::decl_scope::{FEW_NAMES, resolve_obj_error};

use smallvec::SmallVec;

use super::ast::{ArrayElem, ExprId, ExprKind, ForHead, PatId, PatKind, PatProp, PropAst, Range};
use super::lexer::TokenKind;
use super::{Parser, Punct};
use crate::atom::Atom;
use crate::parser::PError as JsError;
use crate::error::Span;
use crate::small_map::SmallSet;

/// Hard reserved words, sorted for binary search.
const HARD_KEYWORDS: [&str; 36] = [
    "break",
    "case",
    "catch",
    "class",
    "const",
    "continue",
    "debugger",
    "default",
    "delete",
    "do",
    "else",
    "enum",
    "export",
    "extends",
    "false",
    "finally",
    "for",
    "function",
    "if",
    "import",
    "in",
    "instanceof",
    "new",
    "null",
    "return",
    "super",
    "switch",
    "this",
    "throw",
    "true",
    "try",
    "typeof",
    "var",
    "void",
    "while",
    "with",
];

fn is_hard_keyword_name(name: &str) -> bool {
    HARD_KEYWORDS.binary_search(&name).is_ok()
}

fn is_strict_reserved_name(bytes: &[u8]) -> bool {
    match bytes.len() {
        3 => bytes == b"let",
        5 => bytes == b"yield",
        6 => bytes == b"public" || bytes == b"static",
        7 => bytes == b"package" || bytes == b"private",
        9 => bytes == b"interface" || bytes == b"protected",
        10 => bytes == b"implements",
        _ => false,
    }
}

/// Builds an identifier early error off the hot path.
#[cold]
#[inline(never)]
#[optimize(size)]
fn syntax_error(message: &'static str, span: Span) -> JsError {
    JsError::syntax(message, span)
}

/// A single bound identifier with its source span.
pub(crate) type BoundName = (Atom, Span);

/// Parsed formal parameter list metadata.
pub(crate) struct FormalParams {
    pub(crate) range: Range,
    pub(crate) names: SmallVec<[BoundName; 8]>,
    pub(crate) simple: bool,
    pub(crate) span: Span,
}

impl Parser<'_> {
    #[inline]
    pub(crate) fn token_identifier_bytes(&self, atom: Atom, span: Span, has_escape: bool) -> &[u8] {
        if has_escape {
            self.atom_text(atom).as_bytes()
        } else {
            self.span_bytes(span)
        }
    }

    /// Rejects `await` or `yield` in a context that reserves it.
    #[optimize(size)]
    pub(crate) fn check_reserved_word(
        &self,
        name: &[u8],
        span: Span,
        await_reserved: bool,
        yield_reserved: bool,
    ) -> Result<(), JsError> {
        if await_reserved && name == b"await" {
            return Err(JsError::syntax("Unexpected reserved word 'await'", span));
        }
        if yield_reserved && name == b"yield" {
            return Err(JsError::syntax("Unexpected reserved word 'yield'", span));
        }
        Ok(())
    }

    /// Rejects an identifier reference that is reserved in the current context.
    #[inline]
    pub(crate) fn check_identifier_reference(
        &mut self,
        atom: Atom,
        span: Span,
        has_escape: bool,
    ) -> Result<(), JsError> {
        if has_escape {
            return self.check_escaped_identifier_reference(atom, span);
        }
        if span.end - span.start < 3 {
            return Ok(());
        }
        let Some(&first) = self.source.as_bytes().get(span.start as usize) else {
            return Ok(());
        };
        // Only these leading bytes can start arguments, await or a strict reserved word.
        if !matches!(first, b'a' | b'y' | b'l' | b'p' | b's' | b'i') {
            return Ok(());
        }
        let name = self.span_bytes(span);
        if first == b'a' && name == b"arguments" {
            self.note_arguments_reference(span)?;
        }
        if !self.strict && !self.ctx.await_reserved && !self.ctx.yield_reserved {
            return Ok(());
        }
        if self.ctx.await_reserved && first == b'a' && name == b"await" {
            return Err(syntax_error("Unexpected reserved word 'await'", span));
        }
        if self.ctx.yield_reserved && first == b'y' && name == b"yield" {
            return Err(syntax_error("Unexpected reserved word 'yield'", span));
        }
        if self.strict && is_strict_reserved_name(name) {
            return Err(syntax_error("Unexpected strict mode reserved word", span));
        }
        Ok(())
    }

    /// Handles an identifier written with a unicode escape, which can hide any reserved name.
    #[inline(never)]
    #[optimize(size)]
    fn check_escaped_identifier_reference(
        &mut self,
        atom: Atom,
        span: Span,
    ) -> Result<(), JsError> {
        if self.atom_text(atom) == "arguments" {
            self.note_arguments_reference(span)?;
        }
        let text = self.atom_text(atom);
        if is_hard_keyword_name(text) {
            return Err(syntax_error("Unexpected reserved word", span));
        }
        let name = text.as_bytes();
        self.check_reserved_word(name, span, self.ctx.await_reserved, self.ctx.yield_reserved)?;
        if self.strict && is_strict_reserved_name(name) {
            return Err(syntax_error("Unexpected strict mode reserved word", span));
        }
        Ok(())
    }

    #[inline]
    fn note_arguments_reference(&mut self, span: Span) -> Result<(), JsError> {
        if self.ctx.class_init {
            return Err(syntax_error(
                "'arguments' is not allowed in class field initializer or static initialization block",
                span,
            ));
        }
        self.mentions_arguments = true;
        Ok(())
    }

    #[inline]
    pub(crate) fn check_binding_identifier(
        &mut self,
        atom: Atom,
        span: Span,
        is_lexical: bool,
        has_escape: bool,
    ) -> Result<(), JsError> {
        self.check_identifier_reference(atom, span, has_escape)?;
        let strict = self.strict;
        if !is_lexical && !strict {
            return Ok(());
        }
        let name = self.token_identifier_bytes(atom, span, has_escape);
        let Some(&first) = name.first() else {
            return Ok(());
        };
        if is_lexical && first == b'l' && name == b"let" {
            return Err(syntax_error(
                "let is disallowed as a lexically bound name",
                span,
            ));
        }
        if strict && matches!(first, b'a' | b'e') && (name == b"eval" || name == b"arguments") {
            return Err(syntax_error(
                "Unexpected eval or arguments in strict mode",
                span,
            ));
        }
        Ok(())
    }

    #[optimize(size)]
    pub(crate) fn check_strict_binding_name(&self, atom: Atom, span: Span) -> Result<(), JsError> {
        let escaped = self.span_bytes(span).contains(&b'\\');
        if escaped && is_hard_keyword_name(self.atom_text(atom)) {
            return Err(JsError::syntax("Unexpected reserved word", span));
        }
        let name = self.token_identifier_bytes(atom, span, escaped);
        if is_strict_reserved_name(name) || name == b"eval" || name == b"arguments" {
            return Err(JsError::syntax(
                "Unexpected strict mode reserved word",
                span,
            ));
        }
        Ok(())
    }

    pub(crate) fn parse_binding_identifier(
        &mut self,
        is_lexical: bool,
    ) -> Result<(Atom, Span), JsError> {
        let token = self.cur;
        let k @ (TokenKind::Ident | TokenKind::IdentEsc) = token.kind else {
            return Err(self.unexpected_token(token));
        };
        let has_escape = k == TokenKind::IdentEsc;
        self.bump()?;
        let atom = self.intern_ident_span(token.span, has_escape)?;
        self.check_binding_identifier(atom, token.span, is_lexical, has_escape)?;
        Ok((atom, token.span))
    }

    #[optimize(size)]
    pub(crate) fn parse_binding_pattern(&mut self, is_lexical: bool) -> Result<PatId, JsError> {
        self.push_depth(self.cur.span)?;
        let res = match self.cur.kind {
            TokenKind::Ident | TokenKind::IdentEsc => {
                match self.parse_binding_identifier(is_lexical) {
                    Ok((atom, span)) => Ok(self.arena.pat_ident(atom, span)),
                    Err(error) => Err(error),
                }
            }
            Punct::LBracket => self.parse_array_binding(is_lexical),
            Punct::LBrace => self.parse_object_binding(is_lexical),
            _ => Err(self.unexpected()),
        };
        self.pop_depth();
        res
    }

    /// Parses `...` and the binding pattern that follows it.
    #[inline(always)]
    fn parse_rest_element(&mut self, is_lexical: bool) -> Result<PatId, JsError> {
        let start = self.bump()?.start;
        let inner = self.parse_binding_pattern(is_lexical)?;
        let end = self.arena.pat(inner).span.end;
        Ok(self
            .arena
            .push_pat(PatKind::Rest(inner), Span::new(start, end)))
    }

    #[optimize(size)]
    pub(crate) fn parse_binding_element(&mut self, is_lexical: bool) -> Result<PatId, JsError> {
        let pat = self.parse_binding_pattern(is_lexical)?;
        if !self.at_punct(Punct::Assign) {
            return Ok(pat);
        }
        self.bump()?;
        let init = self.with_in_allowed(|p| p.parse_assignment_expression())?;
        let start = self.arena.pat(pat).span.start;
        let end = self.arena.expr(init).span.end;
        Ok(self
            .arena
            .push_pat(PatKind::Default { pat, init }, Span::new(start, end)))
    }

    fn parse_array_binding(&mut self, is_lexical: bool) -> Result<PatId, JsError> {
        let start = self.expect_punct(Punct::LBracket)?.start;
        self.with_in_allowed(|p| p.parse_array_binding_elements(start, is_lexical))
    }

    #[optimize(size)]
    fn parse_array_binding_elements(
        &mut self,
        start: u32,
        is_lexical: bool,
    ) -> Result<PatId, JsError> {
        let mut elems: Vec<PatId> = Vec::new();
        while !self.at_punct(Punct::RBracket) {
            if self.at_punct(Punct::Comma) {
                self.bump()?;
                elems.push(PatId::NONE);
                continue;
            }
            if self.at_punct(Punct::Ellipsis) {
                elems.push(self.parse_rest_element(is_lexical)?);
                if self.at_punct(Punct::Comma) {
                    return Err(JsError::syntax(
                        "Rest element must be last element",
                        self.cur.span,
                    ));
                }
                break;
            }
            let elem = self.parse_binding_element(is_lexical)?;
            elems.push(elem);
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        let end = self.expect_punct(Punct::RBracket)?.end;
        let range = self.arena.append_pats(&elems);
        Ok(self
            .arena
            .push_pat(PatKind::Array { elems: range }, Span::new(start, end)))
    }

    fn parse_object_binding(&mut self, is_lexical: bool) -> Result<PatId, JsError> {
        let start = self.expect_punct(Punct::LBrace)?.start;
        self.with_in_allowed(|p| p.parse_object_binding_props(start, is_lexical))
    }

    #[optimize(size)]
    fn parse_object_binding_props(
        &mut self,
        start: u32,
        is_lexical: bool,
    ) -> Result<PatId, JsError> {
        let mut props: Vec<PatProp> = Vec::new();
        while !self.at_punct(Punct::RBrace) {
            if self.at_punct(Punct::Ellipsis) {
                self.bump()?;
                let (atom, span) = self.parse_binding_identifier(is_lexical)?;
                let rest = self.arena.pat_ident(atom, span);
                props.push(PatProp::Rest(rest));
                if self.at_punct(Punct::Comma) {
                    return Err(JsError::syntax(
                        "Rest element must be last element",
                        self.cur.span,
                    ));
                }
                break;
            }
            let parsed = self.parse_prop_key()?;
            if self.eat_punct(Punct::Colon)? {
                let value = self.parse_binding_element(is_lexical)?;
                props.push(PatProp::KeyValue {
                    key: parsed.key,
                    value,
                });
            } else {
                self.parse_shorthand_binding(&mut props, &parsed, is_lexical)?;
            }
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        let end = self.expect_punct(Punct::RBrace)?.end;
        let range = self.arena.append_pat_props(props);
        Ok(self
            .arena
            .push_pat(PatKind::Object { props: range }, Span::new(start, end)))
    }

    #[optimize(size)]
    fn parse_shorthand_binding(
        &mut self,
        props: &mut Vec<PatProp>,
        parsed: &super::expr::ParsedKey,
        is_lexical: bool,
    ) -> Result<(), JsError> {
        let Some(info) = parsed.shorthand else {
            return Err(self.unexpected());
        };
        self.check_binding_identifier(info.atom, info.span, is_lexical, info.has_escape)?;
        let init = if self.eat_punct(Punct::Assign)? {
            self.with_in_allowed(|p| p.parse_assignment_expression())?
        } else {
            ExprId::NONE
        };
        props.push(PatProp::Shorthand {
            name: info.atom,
            init,
        });
        Ok(())
    }

    pub(crate) fn parse_formal_parameters(&mut self) -> Result<FormalParams, JsError> {
        let saved = self.ctx;
        self.ctx.in_generator = false;
        self.ctx.allow_await = false;
        let result = self.parse_formal_parameters_inner();
        self.ctx = saved;
        result
    }

    #[optimize(size)]
    fn parse_formal_parameters_inner(&mut self) -> Result<FormalParams, JsError> {
        let start = self.expect_punct(Punct::LParen)?.start;
        let mut params: Vec<PatId> = Vec::new();
        let mut simple = true;
        while !self.at_punct(Punct::RParen) {
            if self.at_punct(Punct::Ellipsis) {
                params.push(self.parse_rest_element(false)?);
                simple = false;
                if self.at_punct(Punct::Comma) {
                    return Err(JsError::syntax(
                        "Rest parameter must be last formal parameter",
                        self.cur.span,
                    ));
                }
                break;
            }
            let elem = self.parse_binding_element(false)?;
            if !matches!(self.arena.pat(elem).kind, PatKind::Ident(_)) {
                simple = false;
            }
            params.push(elem);
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        let end = self.expect_punct(Punct::RParen)?.end;
        let span = Span::new(start, end);
        let range = self.arena.append_pats(&params);
        let mut names: SmallVec<[BoundName; 8]> = SmallVec::new();
        for &param in &params {
            collect_pat_names(&self.arena, param, None, &mut names);
        }
        for &(atom, _) in &names {
            self.declare_lazy_param_name(atom);
        }
        Ok(FormalParams {
            range,
            names,
            simple,
            span,
        })
    }

    #[optimize(size)]
    pub(crate) fn validate_params(
        &self,
        params: &FormalParams,
        strict_final: bool,
        unique: bool,
        had_use_strict: bool,
    ) -> Result<(), JsError> {
        if had_use_strict && !params.simple {
            return Err(JsError::syntax(
                "Illegal 'use strict' directive in function with non-simple parameter list",
                params.span,
            ));
        }
        if unique || strict_final || !params.simple {
            self.check_duplicate_names(&params.names, params.span)?;
        }
        if strict_final {
            for &(atom, span) in &params.names {
                self.check_strict_binding_name(atom, span)?;
            }
        }
        Ok(())
    }

    #[optimize(size)]
    pub(crate) fn check_duplicate_names(
        &self,
        names: &[BoundName],
        span: Span,
    ) -> Result<(), JsError> {
        if names.len() > FEW_NAMES {
            return self.check_duplicate_names_large(names, span);
        }
        for (index, &(atom, name_span)) in names.iter().enumerate() {
            if names[..index].iter().any(|&(other, _)| other == atom) {
                let err_span = if name_span.start == name_span.end {
                    span
                } else {
                    name_span
                };
                return Err(JsError::syntax(
                    "Duplicate parameter name not allowed in this context",
                    err_span,
                ));
            }
        }
        Ok(())
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn check_duplicate_names_large(&self, names: &[BoundName], span: Span) -> Result<(), JsError> {
        let mut seen: SmallSet<Atom> = SmallSet::default();
        for &(atom, name_span) in names {
            if !seen.insert(atom) {
                let err_span = if name_span.start == name_span.end {
                    span
                } else {
                    name_span
                };
                return Err(JsError::syntax(
                    "Duplicate parameter name not allowed in this context",
                    err_span,
                ));
            }
        }
        Ok(())
    }

    #[optimize(size)]
    pub(crate) fn check_simple_assign_target(
        &self,
        expr: ExprId,
        allow_call: bool,
    ) -> Result<(), JsError> {
        let id = self.unwrap_parens(expr);
        let node = self.arena.expr(id);
        match &node.kind {
            ExprKind::Identifier(atom) => {
                let name = self.atom_text(*atom);
                if self.strict && (name == "eval" || name == "arguments") {
                    return Err(JsError::syntax(
                        "Unexpected eval or arguments in strict mode",
                        node.span,
                    ));
                }
                Ok(())
            }
            ExprKind::Member {
                object,
                optional: false,
                ..
            } => self.check_target_chain(*object),
            ExprKind::Call {
                callee,
                optional: false,
                ..
            } if allow_call && !self.strict => self.check_target_chain(*callee),
            _ => Err(JsError::syntax(super::messages::BAD_TARGET, node.span)),
        }
    }

    /// Rejects a target chain that contains an unparenthesized `?.` continuation.
    #[optimize(size)]
    fn check_target_chain(&self, mut current: ExprId) -> Result<(), JsError> {
        loop {
            let node = self.arena.expr(current);
            let (inner, optional) = match &node.kind {
                ExprKind::Paren { .. } => return Ok(()),
                ExprKind::Member {
                    object, optional, ..
                } => (*object, *optional),
                ExprKind::Call {
                    callee, optional, ..
                } => (*callee, *optional),
                _ => return Ok(()),
            };
            if optional {
                return Err(JsError::syntax(super::messages::BAD_TARGET, node.span));
            }
            current = inner;
        }
    }

    #[optimize(size)]
    pub(crate) fn check_assign_target(
        &mut self,
        expr: ExprId,
        allow_pattern: bool,
        allow_call: bool,
    ) -> Result<(), JsError> {
        let (span, array, object) = {
            let node = self.arena.expr(expr);
            if matches!(node.kind, ExprKind::Paren { .. }) {
                return self.check_simple_assign_target(expr, allow_call);
            }
            if allow_pattern && matches!(node.kind, ExprKind::ConstArray(_)) {
                return Err(JsError::syntax(
                    "Invalid destructuring assignment target",
                    node.span,
                ));
            }
            let (array, object) = match &node.kind {
                ExprKind::Array { elems } if allow_pattern => (Some(*elems), None),
                ExprKind::Object { props } if allow_pattern => (None, Some(*props)),
                _ => (None, None),
            };
            (node.span, array, object)
        };
        if let Some(props) = object {
            self.check_object_target(props, span)?;
            if !self.pending_obj_errors.is_empty() {
                resolve_obj_error(&mut self.pending_obj_errors, expr);
            }
            return Ok(());
        }
        if let Some(elems) = array {
            return self.check_array_target(elems, span);
        }
        self.check_simple_assign_target(expr, allow_call)
    }

    #[optimize(size)]
    fn check_array_target(&mut self, elems: Range, span: Span) -> Result<(), JsError> {
        let len = self.arena.array_elems(elems).len();
        for index in 0..len {
            let id = match self.arena.array_elems(elems)[index] {
                ArrayElem::Hole => continue,
                ArrayElem::Expr(id) => id,
            };
            let unwrapped = self.unwrap_parens(id);
            let spread = {
                let node = self.arena.expr(unwrapped);
                match &node.kind {
                    ExprKind::Spread { arg } => Some((*arg, node.span)),
                    _ => None,
                }
            };
            let Some((arg, spread_span)) = spread else {
                self.check_assign_element(id)?;
                continue;
            };
            if index + 1 != len {
                return Err(JsError::syntax(
                    "Rest element must be last element",
                    spread_span,
                ));
            }
            let inner = self.unwrap_parens(arg);
            let inner_span = self.arena.expr(inner).span;
            if matches!(self.arena.expr(inner).kind, ExprKind::Assign { .. }) {
                return Err(JsError::syntax(
                    "Invalid destructuring assignment target",
                    inner_span,
                ));
            }
            if self.has_comma_before_close(self.arena.expr(arg).span.end, span.end) {
                return Err(JsError::syntax(
                    "Rest element must be last element",
                    spread_span,
                ));
            }
            self.check_assign_target(arg, true, false)?;
        }
        Ok(())
    }

    /// Returns true when a comma separates `from` from the closing bracket ending at `close_end`.
    #[optimize(size)]
    fn has_comma_before_close(&self, from: u32, close_end: u32) -> bool {
        let bytes = self.source.as_bytes();
        let end = close_end.saturating_sub(1).min(bytes.len() as u32) as usize;
        let mut i = from as usize;
        while i < end {
            match bytes[i] {
                b' ' | b'\t' | b'\n' | b'\r' | 0x0b | 0x0c => i += 1,
                b'/' if i + 1 < end && bytes[i + 1] == b'/' => {
                    i += 2;
                    while i < end && bytes[i] != b'\n' && bytes[i] != b'\r' {
                        i += 1;
                    }
                }
                b'/' if i + 1 < end && bytes[i + 1] == b'*' => {
                    i += 2;
                    while i + 1 < end && !(bytes[i] == b'*' && bytes[i + 1] == b'/') {
                        i += 1;
                    }
                    i = (i + 2).min(end);
                }
                b',' => return true,
                byte if byte >= 0x80 => i += 1,
                _ => return false,
            }
        }
        false
    }

    #[optimize(size)]
    fn check_assign_element(&mut self, id: ExprId) -> Result<(), JsError> {
        let unwrapped = self.unwrap_parens(id);
        let assign = {
            let node = self.arena.expr(unwrapped);
            match &node.kind {
                ExprKind::Assign { op, target, .. } => Some((*op, *target, node.span)),
                _ => None,
            }
        };
        if let Some((op, target, span)) = assign {
            if op != super::AssignOp::Assign {
                return Err(JsError::syntax(
                    "Invalid destructuring assignment target",
                    span,
                ));
            }
            return self.check_assign_target(target, true, false);
        }
        self.check_assign_target(id, true, false)
    }

    #[optimize(size)]
    fn check_object_target(&mut self, props: Range, span: Span) -> Result<(), JsError> {
        let len = self.arena.prop_items(props).len();
        for index in 0..len {
            let prop_id = self.arena.prop_items(props)[index];
            let prop = &self.arena.props[prop_id.0 as usize];
            match prop {
                PropAst::Init { key, value, .. } => {
                    let (key, value) = (*key, *value);
                    if matches!(key, super::PropKey::Private(_)) {
                        return Err(JsError::syntax(
                            "Invalid destructuring assignment target",
                            span,
                        ));
                    }
                    self.check_assign_element(value)?;
                }
                PropAst::CoverInitialized { name, init } => {
                    let (name, init) = (*name, *init);
                    let restricted = self.atom_is(name, "eval") || self.atom_is(name, "arguments");
                    if self.strict && restricted {
                        return Err(JsError::syntax(
                            "Unexpected eval or arguments in strict mode",
                            self.arena.expr(init).span,
                        ));
                    }
                }
                PropAst::Spread { arg } => {
                    let arg = *arg;
                    if index + 1 != len {
                        return Err(JsError::syntax("Rest element must be last element", span));
                    }
                    let arg_end = self.arena.expr(arg).span.end;
                    if self.has_comma_before_close(arg_end, span.end) {
                        return Err(JsError::syntax("Rest element must be last element", span));
                    }
                    self.check_simple_assign_target(arg, false)?;
                }
                PropAst::Method { .. } => {
                    return Err(JsError::syntax(
                        "Invalid destructuring assignment target",
                        span,
                    ));
                }
            }
        }
        Ok(())
    }

    #[optimize(size)]
    pub(crate) fn check_delete_target(&self, expr: ExprId) -> Result<(), JsError> {
        let id = self.unwrap_parens(expr);
        let node = self.arena.expr(id);
        match &node.kind {
            ExprKind::Identifier(_) => {
                if self.strict {
                    return Err(JsError::syntax(
                        "Delete of an unqualified identifier in strict mode.",
                        node.span,
                    ));
                }
                Ok(())
            }
            ExprKind::Member {
                property: super::MemberProp::Private(_),
                ..
            } => Err(JsError::syntax(
                "Private fields can not be deleted",
                node.span,
            )),
            _ => Ok(()),
        }
    }

    pub(crate) fn unwrap_parens(&self, mut id: ExprId) -> ExprId {
        loop {
            match self.arena.expr(id).kind {
                ExprKind::Paren { inner } => id = inner,
                _ => return id,
            }
        }
    }

    #[optimize(size)]
    pub(crate) fn check_for_in_of_target(&mut self, head: &ForHead) -> Result<(), JsError> {
        match head {
            ForHead::Expr(expr) => self.check_assign_target(*expr, true, true),
            ForHead::Var(_, decls) => {
                let items = self.arena.declarators(*decls);
                if items.len() != 1 {
                    return Err(JsError::syntax(
                        "Invalid left-hand side in for loop",
                        Span::new(0, 0),
                    ));
                }
                Ok(())
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use crate::atom::AtomTable;
    use crate::parser::parse_script;

    fn parse_result(source: &str, strict: bool) -> bool {
        let mut atoms = AtomTable::new();
        parse_script(source, &mut atoms, strict).is_ok()
    }

    fn parse_ok(source: &str) {
        assert!(
            parse_result(source, false),
            "expected parse success: {source}"
        );
    }

    fn parse_err(source: &str) {
        assert!(
            !parse_result(source, false),
            "expected SyntaxError: {source}"
        );
    }

    fn parse_err_strict(source: &str) {
        assert!(
            !parse_result(source, true),
            "expected strict SyntaxError: {source}"
        );
    }

    #[test]
    fn annex_b_block_functions_and_redeclarations() {
        for source in [
            "if (true) { function f() {} }",
            "if (true) function f() {}",
            "{ function f() {} function f() {} }",
            "{ let f; { function f() {} } }",
            "let f; if (true) function f() {}",
            "let f; { function f() {} }",
            "switch (1) { case 1: function f() {} case 2: function f() {} }",
        ] {
            parse_ok(source);
        }
        for source in [
            "{ function f() {} let f; }",
            "{ function f() {} var f; }",
            "\"use strict\"; { function f() {} function f() {} }",
            "try {} catch (e) { function e() {} }",
            "switch (1) { case 1: let f; case 2: function f() {} }",
            "\"use strict\"; switch (1) { case 1: function f() {} case 2: function f() {} }",
            "switch (1) { case 1: async function f() {} case 2: function f() {} }",
        ] {
            parse_err(source);
        }
        parse_ok("\"use strict\"; { let f; { function f() {} } }");
    }

    #[test]
    fn pattern_and_parameter_early_errors() {
        for source in [
            "[...a,] = c;",
            "({ ...a, } = o);",
            "({ ...a = 1 } = o);",
            "({ ...{ a } } = o);",
            "({ ...a, b } = o);",
            "let [...a,] = b;",
            "let { ...a, } = b;",
            "function* g(a = yield) {}",
            "async function* g(a = await 1) {}",
            "async function f() { function await() {} }",
            "\"use strict\"; for (let in o) {}",
        ] {
            parse_err(source);
        }
        for source in [
            "[...{ a }] = c;",
            "({ ...a.b } = o);",
            "a\u{0062}\u{0063} = 1;",
            "async function f() { function g(await) {} }",
            "async function f() { (function await() {}) }",
        ] {
            parse_ok(source);
        }
        for source in [
            "({ eval = 0 } = o);",
            "var let = 1;",
            "var x = ({ l\\u0065t }) => {};",
            "function f(a, a) { \"use strict\"; }",
        ] {
            parse_err_strict(source);
        }
    }
}
