// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Binding patterns, formal parameters, and early-error validators.

mod validate;
pub(crate) use validate::validate_program;

use smallvec::SmallVec;

use super::ast::{
    ArrayElem, ExprId, ExprKind, ForHead, PatId, PatKind, PatProp, PropAst, Range, StmtId,
    StmtKind, VarKind,
};
use super::{Parser, Punct};
use crate::atom::Atom;
use crate::error::{JsError, Span};

const STRICT_RESERVED: [&str; 8] = [
    "implements",
    "interface",
    "package",
    "private",
    "protected",
    "public",
    "static",
    "yield",
];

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
    STRICT_RESERVED.contains(&name)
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
    pub(crate) fn check_identifier_reference(&self, atom: Atom, span: Span) -> Result<(), JsError> {
        let name = self.atom_text(atom);
        if is_hard_keyword_name(name) {
            return Err(JsError::syntax("Unexpected reserved word", span));
        }
        if name == "await" && self.ctx.await_reserved {
            return Err(JsError::syntax("Unexpected reserved word 'await'", span));
        }
        if name == "yield" && self.ctx.yield_reserved {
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
        &self,
        atom: Atom,
        span: Span,
        is_lexical: bool,
    ) -> Result<(), JsError> {
        self.check_identifier_reference(atom, span)?;
        let name = self.atom_text(atom);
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
        let name = self.atom_text(atom);
        if is_hard_keyword_name(name) {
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
        let token = self.cur.clone();
        let has_escape = match token.kind {
            super::lexer::TokenKind::Ident { has_escape } => has_escape,
            _ => {
                return Err(JsError::syntax("Expected identifier", token.span));
            }
        };
        self.bump()?;
        let atom = self.intern_ident_span(token.span, has_escape)?;
        self.check_binding_identifier(atom, token.span, is_lexical)?;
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
        let init = self.parse_assignment_expression()?;
        let start = self.arena.pat(pat).span.start;
        let end = self.arena.expr(init).span.end;
        Ok(self
            .arena
            .push_pat(PatKind::Default { pat, init }, Span::new(start, end)))
    }

    fn parse_array_binding(&mut self, is_lexical: bool) -> Result<PatId, JsError> {
        let start = self.expect_punct(Punct::LBracket)?.start;
        let mut elems: SmallVec<[PatId; 8]> = SmallVec::new();
        while !self.at_punct(Punct::RBracket) {
            if self.at_punct(Punct::Comma) {
                self.bump()?;
                elems.push(PatId::NONE);
                continue;
            }
            if self.at_punct(Punct::Ellipsis) {
                let rest_start = self.bump()?.span.start;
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
        let mut props: Vec<PatProp> = Vec::new();
        while !self.at_punct(Punct::RBrace) {
            if self.at_punct(Punct::Ellipsis) {
                let rest_start = self.bump()?.span.start;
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
        props: &mut Vec<PatProp>,
        parsed: &super::expr::ParsedKey,
        is_lexical: bool,
    ) -> Result<(), JsError> {
        let Some(info) = parsed.shorthand else {
            return Err(JsError::syntax("Expected ':'", self.cur.span));
        };
        self.check_binding_identifier(info.atom, info.span, is_lexical)?;
        let init = if self.eat_punct(Punct::Assign)? {
            self.parse_assignment_expression()?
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
        let start = self.expect_punct(Punct::LParen)?.start;
        let mut params: SmallVec<[PatId; 8]> = SmallVec::new();
        let mut simple = true;
        while !self.at_punct(Punct::RParen) {
            if self.at_punct(Punct::Ellipsis) {
                let rest_start = self.bump()?.span.start;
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
            self.collect_bound_names(param, &mut names);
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

    pub(crate) fn check_simple_assign_target(&self, expr: ExprId) -> Result<(), JsError> {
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
            _ => Err(JsError::syntax("Invalid assignment target", node.span)),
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
    ) -> Result<(), JsError> {
        let node = self.arena.expr(expr);
        if matches!(node.kind, ExprKind::Paren { .. }) {
            return self.check_simple_assign_target(expr);
        }
        match &node.kind {
            ExprKind::Array { elems } if allow_pattern => {
                self.check_array_target(*elems, node.span)
            }
            ExprKind::Object { props } if allow_pattern => {
                self.check_object_target(*props, node.span)
            }
            _ => self.check_simple_assign_target(expr),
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
                        self.check_assign_target(*arg, true)?;
                        continue;
                    }
                    self.check_assign_element(*id)?;
                }
            }
        }
        let _ = span;
        Ok(())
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
            return self.check_assign_target(*target, true);
        }
        self.check_assign_target(id, true)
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
                PropAst::CoverInitialized { .. } => {}
                PropAst::Spread { arg } => {
                    if index + 1 != items.len() {
                        return Err(JsError::syntax("Rest element must be last element", span));
                    }
                    self.check_assign_target(*arg, true)?;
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
            ForHead::Expr(expr) => self.check_assign_target(*expr, true),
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

    pub(crate) fn check_direct_lexical_conflicts(&self, stmts: &[StmtId]) -> Result<(), JsError> {
        let mut lexical: SmallVec<[BoundName; 8]> = SmallVec::new();
        let mut vars: SmallVec<[BoundName; 8]> = SmallVec::new();
        for &stmt in stmts {
            let node = self.arena.stmt(stmt);
            match &node.kind {
                StmtKind::VarDecl { kind, decls } => {
                    self.collect_decl_names(*kind, *decls, &mut lexical, &mut vars, node.span)?;
                }
                StmtKind::ClassDecl { class } => {
                    let class_node = &self.arena.classes[class.0 as usize];
                    if let Some(atom) = class_node.name {
                        self.add_lexical_name((atom, class_node.span), &mut lexical, &vars)?;
                    }
                }
                StmtKind::FunctionDecl { func } => {
                    let fn_node = &self.arena.functions[func.0 as usize];
                    if let Some(atom) = fn_node.name {
                        if lexical.iter().any(|&(other, _)| other == atom) {
                            return Err(JsError::syntax(
                                "Identifier has already been declared",
                                fn_node.span,
                            ));
                        }
                        vars.push((atom, fn_node.span));
                    }
                }
                _ => {}
            }
        }
        Ok(())
    }

    fn collect_decl_names(
        &self,
        kind: VarKind,
        decls: Range,
        lexical: &mut SmallVec<[BoundName; 8]>,
        vars: &mut SmallVec<[BoundName; 8]>,
        span: Span,
    ) -> Result<(), JsError> {
        for decl in self.arena.declarators(decls) {
            let mut names: SmallVec<[BoundName; 8]> = SmallVec::new();
            self.collect_bound_names(decl.pat, &mut names);
            for pair in names {
                if kind == VarKind::Var {
                    if lexical.iter().any(|&(other, _)| other == pair.0) {
                        return Err(JsError::syntax(
                            "Identifier has already been declared",
                            span,
                        ));
                    }
                    vars.push(pair);
                } else {
                    self.add_lexical_name(pair, lexical, vars)?;
                }
            }
        }
        Ok(())
    }

    fn add_lexical_name(
        &self,
        pair: BoundName,
        lexical: &mut SmallVec<[BoundName; 8]>,
        vars: &[BoundName],
    ) -> Result<(), JsError> {
        if lexical.iter().any(|&(other, _)| other == pair.0)
            || vars.iter().any(|&(other, _)| other == pair.0)
        {
            return Err(JsError::syntax(
                "Identifier has already been declared",
                pair.1,
            ));
        }
        lexical.push(pair);
        Ok(())
    }
}
