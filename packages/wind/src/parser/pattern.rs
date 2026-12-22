// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Binding patterns, formal parameters, and early-error validators.

mod validate;
pub(crate) use validate::validate_program;

use smallvec::SmallVec;

use super::ast::{ArrayElem, ExprId, ExprKind, ForHead, PatId, PatKind, PatProp, PropAst, Range};
use super::{Parser, Punct};
use crate::atom::Atom;
use crate::parser::PError as JsError;
use crate::error::Span;

fn is_hard_keyword_name(name: &str) -> bool {
    matches!(
        name,
        "break"
            | "case"
            | "catch"
            | "class"
            | "const"
            | "continue"
            | "debugger"
            | "default"
            | "delete"
            | "do"
            | "else"
            | "enum"
            | "export"
            | "extends"
            | "false"
            | "finally"
            | "for"
            | "function"
            | "if"
            | "import"
            | "in"
            | "instanceof"
            | "new"
            | "null"
            | "return"
            | "super"
            | "switch"
            | "this"
            | "throw"
            | "true"
            | "try"
            | "typeof"
            | "var"
            | "void"
            | "while"
            | "with"
    )
}

fn is_strict_reserved_name(name: &str) -> bool {
    let bytes = name.as_bytes();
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
    fn token_identifier_text(&self, atom: Atom, span: Span, has_escape: bool) -> &str {
        if has_escape {
            self.atom_text(atom)
        } else {
            self.slice(span)
        }
    }

    pub(crate) fn check_identifier_reference(
        &mut self,
        atom: Atom,
        span: Span,
        has_escape: bool,
    ) -> Result<(), JsError> {
        let mentions_arguments = {
            let name = self.token_identifier_text(atom, span, has_escape);
            name.len() == 9 && name == "arguments"
        };
        if mentions_arguments {
            if self.ctx.class_init {
                return Err(JsError::syntax(
                    "'arguments' is not allowed in class field initializer or static initialization block",
                    span,
                ));
            }
            self.mentions_arguments = true;
        }
        if !has_escape && !self.strict && !self.ctx.await_reserved && !self.ctx.yield_reserved {
            return Ok(());
        }
        let name = self.token_identifier_text(atom, span, has_escape);
        if has_escape && is_hard_keyword_name(name) {
            return Err(JsError::syntax("Unexpected reserved word", span));
        }
        if self.ctx.await_reserved && name == "await" {
            return Err(JsError::syntax("Unexpected reserved word 'await'", span));
        }
        if self.ctx.yield_reserved && name == "yield" {
            return Err(JsError::syntax("Unexpected reserved word 'yield'", span));
        }
        if self.strict && is_strict_reserved_name(name) {
            return Err(JsError::syntax(
                "Unexpected strict mode reserved word",
                span,
            ));
        }
        Ok(())
    }

    pub(crate) fn check_binding_identifier(
        &mut self,
        atom: Atom,
        span: Span,
        is_lexical: bool,
        has_escape: bool,
    ) -> Result<(), JsError> {
        self.check_identifier_reference(atom, span, has_escape)?;
        let name = self.token_identifier_text(atom, span, has_escape);
        if is_lexical && name == "let" {
            return Err(JsError::syntax(
                "let is disallowed as a lexically bound name",
                span,
            ));
        }
        if self.strict && (name == "eval" || name == "arguments") {
            return Err(JsError::syntax(
                "Unexpected eval or arguments in strict mode",
                span,
            ));
        }
        Ok(())
    }

    pub(crate) fn check_strict_binding_name(&self, atom: Atom, span: Span) -> Result<(), JsError> {
        let raw = self.slice(span);
        let escaped = raw.as_bytes().contains(&b'\\');
        let name = if escaped { self.atom_text(atom) } else { raw };
        if escaped && is_hard_keyword_name(name) {
            return Err(JsError::syntax("Unexpected reserved word", span));
        }
        if is_strict_reserved_name(name) || name == "eval" || name == "arguments" {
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
        let has_escape = match token.kind {
            super::lexer::TokenKind::Ident { has_escape } => has_escape,
            _ => {
                return Err(JsError::syntax("Expected identifier", token.span));
            }
        };
        self.bump()?;
        let atom = self.intern_ident_span(token.span, has_escape)?;
        self.check_binding_identifier(atom, token.span, is_lexical, has_escape)?;
        Ok((atom, token.span))
    }

    pub(crate) fn parse_binding_pattern(&mut self, is_lexical: bool) -> Result<PatId, JsError> {
        self.push_depth(self.cur.span)?;
        let res = self.parse_binding_pattern_inner(is_lexical);
        self.pop_depth();
        res
    }

    fn parse_binding_pattern_inner(&mut self, is_lexical: bool) -> Result<PatId, JsError> {
        match self.cur.kind {
            super::lexer::TokenKind::Ident { .. } => {
                let (atom, span) = self.parse_binding_identifier(is_lexical)?;
                Ok(self.arena.pat_ident(atom, span))
            }
            super::lexer::TokenKind::Punct(Punct::LBracket) => self.parse_array_binding(is_lexical),
            super::lexer::TokenKind::Punct(Punct::LBrace) => self.parse_object_binding(is_lexical),
            _ => Err(JsError::syntax(
                "Expected binding pattern or identifier",
                self.cur.span,
            )),
        }
    }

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

    fn parse_array_binding_elements(
        &mut self,
        start: u32,
        is_lexical: bool,
    ) -> Result<PatId, JsError> {
        let mut elems: SmallVec<[PatId; 8]> = SmallVec::new();
        while !self.at_punct(Punct::RBracket) {
            if self.at_punct(Punct::Comma) {
                self.bump()?;
                elems.push(PatId::NONE);
                continue;
            }
            if self.at_punct(Punct::Ellipsis) {
                let rest_start = self.bump()?.start;
                let inner = self.parse_binding_pattern(is_lexical)?;
                let end = self.arena.pat(inner).span.end;
                let rest = self
                    .arena
                    .push_pat(PatKind::Rest(inner), Span::new(rest_start, end));
                elems.push(rest);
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

    fn parse_object_binding_props(
        &mut self,
        start: u32,
        is_lexical: bool,
    ) -> Result<PatId, JsError> {
        let mut props: SmallVec<[PatProp; 4]> = SmallVec::new();
        while !self.at_punct(Punct::RBrace) {
            if self.at_punct(Punct::Ellipsis) {
                let rest_start = self.bump()?.start;
                let (atom, span) = self.parse_binding_identifier(is_lexical)?;
                let rest = self.arena.pat_ident(atom, span);
                props.push(PatProp::Rest(rest));
                let _ = rest_start;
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

    fn parse_shorthand_binding(
        &mut self,
        props: &mut SmallVec<[PatProp; 4]>,
        parsed: &super::expr::ParsedKey,
        is_lexical: bool,
    ) -> Result<(), JsError> {
        let Some(info) = parsed.shorthand else {
            return Err(JsError::syntax("Expected ':'", self.cur.span));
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

    fn parse_formal_parameters_inner(&mut self) -> Result<FormalParams, JsError> {
        let start = self.expect_punct(Punct::LParen)?.start;
        let mut params: SmallVec<[PatId; 8]> = SmallVec::new();
        let mut simple = true;
        while !self.at_punct(Punct::RParen) {
            if self.at_punct(Punct::Ellipsis) {
                let rest_start = self.bump()?.start;
                let inner = self.parse_binding_pattern(false)?;
                let end = self.arena.pat(inner).span.end;
                let rest = self
                    .arena
                    .push_pat(PatKind::Rest(inner), Span::new(rest_start, end));
                params.push(rest);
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
            let node = self.arena.pat(param);
            if let PatKind::Ident(atom) = node.kind {
                names.push((atom, node.span));
            } else {
                self.collect_bound_names(param, &mut names);
            }
        }
        Ok(FormalParams {
            range,
            names,
            simple,
            span,
        })
    }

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

    pub(crate) fn collect_bound_names(&self, pat: PatId, out: &mut SmallVec<[BoundName; 8]>) {
        if pat.is_none() {
            return;
        }
        let node = self.arena.pat(pat);
        match &node.kind {
            PatKind::Ident(atom) => out.push((*atom, node.span)),
            PatKind::Default { pat: inner, .. } | PatKind::Rest(inner) => {
                self.collect_bound_names(*inner, out);
            }
            PatKind::Array { elems } => {
                for &elem in self.arena.pat_items(*elems) {
                    self.collect_bound_names(elem, out);
                }
            }
            PatKind::Object { props } => {
                for prop in self.arena.pat_props(*props) {
                    match prop {
                        PatProp::KeyValue { value, .. } => self.collect_bound_names(*value, out),
                        PatProp::Shorthand { name, .. } => out.push((*name, node.span)),
                        PatProp::Rest(rest) => self.collect_bound_names(*rest, out),
                    }
                }
            }
        }
    }

    pub(crate) fn check_duplicate_names(
        &self,
        names: &[BoundName],
        span: Span,
    ) -> Result<(), JsError> {
        for (index, &(atom, name_span)) in names.iter().enumerate() {
            let duplicate = names[..index].iter().any(|&(other, _)| other == atom);
            if duplicate {
                let _ = self.atom_text(atom);
                let err_span = if name_span.start == name_span.end {
                    span
                } else {
                    name_span
                };
                return Err(JsError::syntax(
                    "Identifier has already been declared",
                    err_span,
                ));
            }
        }
        Ok(())
    }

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
                        "Invalid assignment target in strict mode",
                        node.span,
                    ));
                }
                Ok(())
            }
            ExprKind::Member {
                object,
                optional: false,
                ..
            } => self.check_member_target_chain(*object),
            ExprKind::Call {
                callee,
                optional: false,
                ..
            } if allow_call && !self.strict => self.check_call_target_chain(*callee),
            _ => Err(JsError::syntax("Invalid assignment target", node.span)),
        }
    }

    /// Rejects a call whose callee chain contains an unparenthesized `?.` continuation.
    fn check_call_target_chain(&self, callee: ExprId) -> Result<(), JsError> {
        let mut current = callee;
        loop {
            let node = self.arena.expr(current);
            match &node.kind {
                ExprKind::Paren { .. } => return Ok(()),
                ExprKind::Member {
                    object, optional, ..
                }
                | ExprKind::Call {
                    callee: object,
                    optional,
                    ..
                } => {
                    if *optional {
                        return Err(JsError::syntax(
                            "Invalid assignment target: optional chain",
                            node.span,
                        ));
                    }
                    current = *object;
                }
                _ => return Ok(()),
            }
        }
    }

    fn check_member_target_chain(&self, object: ExprId) -> Result<(), JsError> {
        let mut current = object;
        loop {
            let node = self.arena.expr(current);
            match &node.kind {
                ExprKind::Paren { .. } => return Ok(()),
                ExprKind::Member {
                    object: inner,
                    optional,
                    ..
                }
                | ExprKind::Call {
                    callee: inner,
                    optional,
                    ..
                } => {
                    if *optional {
                        return Err(JsError::syntax(
                            "Invalid assignment target: optional chain",
                            node.span,
                        ));
                    }
                    current = *inner;
                }
                _ => return Ok(()),
            }
        }
    }

    pub(crate) fn check_assign_target(
        &self,
        expr: ExprId,
        allow_pattern: bool,
        allow_call: bool,
    ) -> Result<(), JsError> {
        let node = self.arena.expr(expr);
        if matches!(node.kind, ExprKind::Paren { .. }) {
            return self.check_simple_assign_target(expr, allow_call);
        }
        match &node.kind {
            ExprKind::Array { elems } if allow_pattern => {
                self.check_array_target(*elems, node.span)
            }
            ExprKind::Object { props } if allow_pattern => {
                self.check_object_target(*props, node.span)
            }
            _ => self.check_simple_assign_target(expr, allow_call),
        }
    }

    fn check_array_target(&self, elems: Range, span: Span) -> Result<(), JsError> {
        let items = self.arena.array_elems(elems);
        for (index, elem) in items.iter().enumerate() {
            match elem {
                ArrayElem::Hole => {}
                ArrayElem::Expr(id) => {
                    let unwrapped = self.unwrap_parens(*id);
                    let node = self.arena.expr(unwrapped);
                    if let ExprKind::Spread { arg } = &node.kind {
                        if index + 1 != items.len() {
                            return Err(JsError::syntax(
                                "Rest element must be last element",
                                node.span,
                            ));
                        }
                        let inner = self.unwrap_parens(*arg);
                        if matches!(self.arena.expr(inner).kind, ExprKind::Assign { .. }) {
                            return Err(JsError::syntax(
                                "Invalid destructuring assignment target",
                                self.arena.expr(inner).span,
                            ));
                        }
                        if self.has_comma_before_close(self.arena.expr(*arg).span.end, span.end) {
                            return Err(JsError::syntax(
                                "Rest element must be last element",
                                node.span,
                            ));
                        }
                        self.check_assign_target(*arg, true, false)?;
                        continue;
                    }
                    self.check_assign_element(*id)?;
                }
            }
        }
        Ok(())
    }

    /// Returns true when a comma separates `from` from the closing bracket ending at `close_end`.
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

    fn check_assign_element(&self, id: ExprId) -> Result<(), JsError> {
        let unwrapped = self.unwrap_parens(id);
        let node = self.arena.expr(unwrapped);
        if let ExprKind::Assign { op, target, .. } = &node.kind {
            if *op != super::AssignOp::Assign {
                return Err(JsError::syntax(
                    "Invalid destructuring assignment target",
                    node.span,
                ));
            }
            return self.check_assign_target(*target, true, false);
        }
        self.check_assign_target(id, true, false)
    }

    fn check_object_target(&self, props: Range, span: Span) -> Result<(), JsError> {
        let items = self.arena.prop_items(props);
        for (index, &prop_id) in items.iter().enumerate() {
            let prop = &self.arena.props[prop_id.0 as usize];
            match prop {
                PropAst::Init { key, value, .. } => {
                    if matches!(key, super::PropKey::Private(_)) {
                        return Err(JsError::syntax(
                            "Invalid destructuring assignment target",
                            span,
                        ));
                    }
                    self.check_assign_element(*value)?;
                }
                PropAst::CoverInitialized { name, init } => {
                    let restricted =
                        self.atom_is(*name, "eval") || self.atom_is(*name, "arguments");
                    if self.strict && restricted {
                        return Err(JsError::syntax(
                            "Invalid assignment target in strict mode",
                            self.arena.expr(*init).span,
                        ));
                    }
                }
                PropAst::Spread { arg } => {
                    if index + 1 != items.len() {
                        return Err(JsError::syntax("Rest element must be last element", span));
                    }
                    let arg_end = self.arena.expr(*arg).span.end;
                    if self.has_comma_before_close(arg_end, span.end) {
                        return Err(JsError::syntax("Rest element must be last element", span));
                    }
                    self.check_simple_assign_target(*arg, false)?;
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

    pub(crate) fn check_delete_target(&self, expr: ExprId) -> Result<(), JsError> {
        let id = self.unwrap_parens(expr);
        let node = self.arena.expr(id);
        match &node.kind {
            ExprKind::Identifier(atom) => {
                if self.strict {
                    return Err(JsError::syntax(
                        "Delete of an unqualified identifier in strict mode",
                        node.span,
                    ));
                }
                let _ = atom;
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

    pub(crate) fn check_for_in_of_target(&self, head: &ForHead) -> Result<(), JsError> {
        match head {
            ForHead::Expr(expr) => self.check_assign_target(*expr, true, true),
            ForHead::Var(kind, decls) => {
                let items = self.arena.declarators(*decls);
                if items.len() != 1 {
                    return Err(JsError::syntax(
                        "Invalid left-hand side in for loop",
                        Span::new(0, 0),
                    ));
                }
                let _ = kind;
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
