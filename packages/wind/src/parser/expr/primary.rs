// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Primary expressions: literals, arrays, templates, `new`, `import`, functions.

use smallvec::SmallVec;

use super::super::ast::{ArrayElem, ExprId, ExprKind, TemplatePart};
use super::super::lexer::{decode_string, decode_template_quasi, Kw, LexerState, Punct, TokenKind};
use super::super::stmt::FunctionMode;
use super::super::{Parser, Range};
use crate::parser::PError as JsError;
use crate::error::Span;

impl Parser<'_> {
    pub(crate) fn parse_primary_expression(&mut self) -> Result<ExprId, JsError> {
        let start = self.cur.span.start;
        match self.cur.kind {
            TokenKind::Number { .. } => self.parse_number_literal(),
            TokenKind::BigInt => self.parse_bigint_literal(),
            TokenKind::String => {
                let (id, span) = self.parse_string_token()?;
                Ok(self.arena.expr_string(id, span))
            }
            TokenKind::TemplateNoSub | TokenKind::TemplateHead => {
                let (parts, span) = self.parse_template_literal(false)?;
                Ok(self.arena.push_expr(ExprKind::Template { parts }, span))
            }
            TokenKind::Punct(Punct::Slash) | TokenKind::Punct(Punct::SlashAssign) => {
                self.parse_regexp_literal()
            }
            TokenKind::Keyword(Kw::True) => {
                let span = self.bump()?;
                Ok(self.arena.push_expr(ExprKind::Boolean(true), span))
            }
            TokenKind::Keyword(Kw::False) => {
                let span = self.bump()?;
                Ok(self.arena.push_expr(ExprKind::Boolean(false), span))
            }
            TokenKind::Keyword(Kw::Null) => {
                let span = self.bump()?;
                Ok(self.arena.push_expr(ExprKind::Null, span))
            }
            TokenKind::Keyword(Kw::This) => {
                let span = self.bump()?;
                let atom = self.atoms.intern("this");
                self.note_lazy_ref(atom);
                Ok(self.arena.push_expr(ExprKind::This, span))
            }
            TokenKind::Keyword(Kw::Super) => self.parse_super_expression(),
            TokenKind::Keyword(Kw::Function) => {
                let (func, span) = self.parse_function_after_keyword(
                    start,
                    false,
                    FunctionMode::Expression,
                    None,
                )?;
                Ok(self.arena.push_expr(ExprKind::Function(func), span))
            }
            TokenKind::Keyword(Kw::Class) => self.parse_class_expression(),
            TokenKind::Keyword(Kw::Import) => self.parse_import_expression(),
            TokenKind::Keyword(Kw::New) => self.parse_new_expression_checked(),
            TokenKind::Ident { .. } => self.parse_identifier_or_async_function(start),
            TokenKind::PrivateIdent { has_escape } => {
                self.parse_private_name_expression(has_escape)
            }
            TokenKind::Punct(Punct::LBracket) => self.parse_array_literal(),
            TokenKind::Punct(Punct::LBrace) => self.parse_object_literal(),
            TokenKind::Punct(Punct::LParen) => self.parse_parenthesized(),
            _ => Err(JsError::syntax("Unexpected token", self.cur.span)),
        }
    }

    fn parse_identifier_or_async_function(&mut self, start: u32) -> Result<ExprId, JsError> {
        let span = self.cur.span;
        if span.end - span.start == 5
            && self.lexer.bytes.get(start as usize) == Some(&b'a')
            && self.at_contextual("async")
        {
            let next = self.peek()?;
            if matches!(next.kind, TokenKind::Keyword(Kw::Function)) && !next.line_terminator_before
            {
                self.bump()?;
                let (func, span) =
                    self.parse_function_after_keyword(start, true, FunctionMode::Expression, None)?;
                return Ok(self.arena.push_expr(ExprKind::Function(func), span));
            }
        }
        let token = self.cur;
        let has_escape = match token.kind {
            TokenKind::Ident { has_escape } => has_escape,
            _ => false,
        };
        self.bump()?;
        let atom = self.intern_ident_span(token.span, has_escape)?;
        self.check_identifier_reference(atom, token.span, has_escape)?;
        self.note_lazy_ref(atom);
        Ok(self.arena.expr_ident(atom, token.span))
    }

    fn parse_private_name_expression(&mut self, has_escape: bool) -> Result<ExprId, JsError> {
        self.has_private = true;
        self.check_expressions = true;
        let span = self.bump()?;
        let inner_span = Span::new(span.start + 1, span.end);
        let atom = if has_escape {
            self.intern_ident_span(inner_span, true)?
        } else {
            self.atoms.intern(self.slice(inner_span))
        };
        if !(self.at_kw(Kw::In) && self.allow_in) {
            return Err(JsError::syntax("Unexpected private identifier", span));
        }
        Ok(self.arena.push_expr(ExprKind::PrivateName(atom), span))
    }

    fn parse_super_expression(&mut self) -> Result<ExprId, JsError> {
        if !self.ctx.allow_super {
            return Err(JsError::syntax(
                "'super' keyword unexpected here",
                self.cur.span,
            ));
        }
        let span = self.bump()?;
        let atom = self.atoms.intern("this");
        self.note_lazy_ref(atom);
        Ok(self.arena.push_expr(ExprKind::Super, span))
    }

    fn parse_number_literal(&mut self) -> Result<ExprId, JsError> {
        let token = self.cur;
        self.bump()?;
        match token.kind {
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
                Ok(self.arena.expr_number(value, token.span))
            }
            _ => Err(JsError::syntax("Expected number", token.span)),
        }
    }

    fn parse_bigint_literal(&mut self) -> Result<ExprId, JsError> {
        let span = self.bump()?;
        let text = self.slice(span);
        let digits = &text[..text.len().saturating_sub(1)];
        let mut clean: SmallVec<[u8; 32]> = SmallVec::new();
        for b in digits.bytes() {
            if b != b'_' {
                clean.push(b);
            }
        }
        let clean_str = std::str::from_utf8(&clean).unwrap_or("0");
        let id = self.arena.intern_str(clean_str);
        Ok(self.arena.push_expr(ExprKind::BigInt(id), span))
    }

    pub(crate) fn parse_string_token(&mut self) -> Result<(crate::parser::StrId, Span), JsError> {
        let token = self.cur;
        if !matches!(token.kind, TokenKind::String) {
            return Err(JsError::syntax("Expected string literal", token.span));
        }
        self.bump()?;
        let id = decode_string(
            &mut self.arena,
            self.source,
            token.span,
            self.strict,
            self.decode_surrogates,
        )?;
        Ok((id, token.span))
    }

    fn parse_regexp_literal(&mut self) -> Result<ExprId, JsError> {
        let start = self.cur.span.start;
        self.lexer.restore(LexerState { pos: start });
        let token = self.lexer.lex_regexp()?;
        self.cur = token;
        let consumed = self.cur;
        self.bump()?;
        let TokenKind::RegExp { flags, pattern_end } = consumed.kind else {
            return Err(JsError::syntax(
                "Invalid regular expression literal",
                consumed.span,
            ));
        };
        let pattern_text = self.slice(Span::new(start + 1, pattern_end));
        let pattern = if self.decode_surrogates {
            self.arena
                .intern_units(&crate::parser::parser_units(pattern_text))
        } else {
            self.arena.intern_str(pattern_text)
        };
        Ok(self
            .arena
            .push_expr(ExprKind::RegExp { pattern, flags }, consumed.span))
    }

    fn parse_parenthesized(&mut self) -> Result<ExprId, JsError> {
        let start = self.expect_punct(Punct::LParen)?.start;
        if self.at_punct(Punct::RParen) {
            return Err(JsError::syntax("Unexpected token ')'", self.cur.span));
        }
        let inner = self.with_in_allowed(|p| p.parse_expression())?;
        let end = self.expect_punct(Punct::RParen)?.end;
        Ok(self
            .arena
            .push_expr(ExprKind::Paren { inner }, Span::new(start, end)))
    }

    fn parse_array_literal(&mut self) -> Result<ExprId, JsError> {
        let start = self.expect_punct(Punct::LBracket)?.start;
        self.with_in_allowed(|p| p.parse_array_elements(start))
    }

    fn parse_array_elements(&mut self, start: u32) -> Result<ExprId, JsError> {
        let mut elems: SmallVec<[ArrayElem; 8]> = SmallVec::new();
        while !self.at_punct(Punct::RBracket) {
            if self.at_punct(Punct::Comma) {
                self.bump()?;
                elems.push(ArrayElem::Hole);
                continue;
            }
            let expr = self.parse_array_element()?;
            elems.push(ArrayElem::Expr(expr));
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        let end = self.expect_punct(Punct::RBracket)?.end;
        let range = self.arena.append_array_elems(elems);
        Ok(self
            .arena
            .push_expr(ExprKind::Array { elems: range }, Span::new(start, end)))
    }

    fn parse_array_element(&mut self) -> Result<ExprId, JsError> {
        if !self.at_punct(Punct::Ellipsis) {
            return self.parse_assignment_expression();
        }
        let ellipsis = self.bump()?;
        let arg = self.parse_assignment_expression()?;
        let end = self.arena.expr(arg).span.end;
        Ok(self
            .arena
            .push_expr(ExprKind::Spread { arg }, Span::new(ellipsis.start, end)))
    }

    pub(crate) fn parse_template_literal(
        &mut self,
        tagged: bool,
    ) -> Result<(Range, Span), JsError> {
        let first = self.cur;
        let literal_start = first.span.start.saturating_sub(1);
        if matches!(first.kind, TokenKind::TemplateNoSub) {
            self.bump()?;
            let quasi = decode_template_quasi(
                &mut self.arena,
                self.source,
                first.span,
                tagged,
                self.decode_surrogates,
            )?;
            let range = self
                .arena
                .append_template_parts([TemplatePart::Quasi(quasi)]);
            let end = first.span.end + 1;
            return Ok((range, Span::new(literal_start, end)));
        }
        let head = self.bump()?;
        let mut parts: SmallVec<[TemplatePart; 4]> = SmallVec::new();
        let quasi = decode_template_quasi(
            &mut self.arena,
            self.source,
            head,
            tagged,
            self.decode_surrogates,
        )?;
        parts.push(TemplatePart::Quasi(quasi));
        loop {
            let expr = self.with_in_allowed(|p| p.parse_expression())?;
            parts.push(TemplatePart::Expr(expr));
            if !self.at_punct(Punct::RBrace) {
                return Err(JsError::syntax(
                    "Expected '}' in template literal",
                    self.cur.span,
                ));
            }
            let brace = self.cur;
            let cont = self
                .lexer
                .lex_template_continuation(brace.span.end as usize)?;
            self.prev_end = brace.span.end;
            self.cur = cont;
            let quasi = decode_template_quasi(
                &mut self.arena,
                self.source,
                cont.span,
                tagged,
                self.decode_surrogates,
            )?;
            parts.push(TemplatePart::Quasi(quasi));
            match cont.kind {
                TokenKind::TemplateTail => {
                    let end = cont.span.end + 1;
                    self.bump()?;
                    let range = self.arena.append_template_parts(parts);
                    return Ok((range, Span::new(literal_start, end)));
                }
                TokenKind::TemplateMiddle => {
                    self.bump()?;
                }
                _ => {
                    return Err(JsError::syntax(
                        "Invalid template literal continuation",
                        cont.span,
                    ));
                }
            }
        }
    }

    fn parse_new_expression_checked(&mut self) -> Result<ExprId, JsError> {
        let expr = self.parse_new_expression()?;
        let node = self.arena.expr(expr);
        if let ExprKind::New { callee, .. } = &node.kind
            && self.callee_roots_in_import_call(*callee)
        {
            return Err(JsError::syntax(
                "ImportCall cannot be used with 'new'",
                node.span,
            ));
        }
        Ok(expr)
    }

    fn callee_roots_in_import_call(&self, mut id: ExprId) -> bool {
        loop {
            match &self.arena.expr(id).kind {
                ExprKind::Member { object, .. } => id = *object,
                ExprKind::ImportCall { .. } => return true,
                _ => return false,
            }
        }
    }

    fn parse_import_expression(&mut self) -> Result<ExprId, JsError> {
        let import_span = self.bump()?;
        if self.at_punct(Punct::Dot) {
            self.bump()?;
            if self.at_contextual("meta") {
                return self.parse_import_meta(import_span);
            }
            if self.at_contextual("defer") || self.at_contextual("source") {
                if !self.proposals {
                    return Err(JsError::syntax(
                        "Import phase syntax is not supported",
                        self.cur.span,
                    ));
                }
                // AST ImportCall has no phase field; defer/source lower to ImportCall.
                self.bump()?;
            } else {
                return Err(JsError::syntax(
                    "Expected 'meta', 'defer', or 'source'",
                    self.cur.span,
                ));
            }
        }
        self.parse_import_call(import_span)
    }

    fn parse_import_meta(&mut self, import_span: Span) -> Result<ExprId, JsError> {
        let meta_span = self.bump()?;
        let span = Span::new(import_span.start, meta_span.end);
        if !self.is_module {
            return Err(JsError::syntax(
                "Cannot use 'import.meta' outside a module",
                span,
            ));
        }
        let meta = self.intern_text("import");
        let property = self.intern_text("meta");
        Ok(self
            .arena
            .push_expr(ExprKind::MetaProperty { meta, property }, span))
    }

    fn parse_import_call(&mut self, import_span: Span) -> Result<ExprId, JsError> {
        if !self.at_punct(Punct::LParen) {
            return Err(JsError::syntax("Unexpected token 'import'", import_span));
        }
        self.bump()?;
        if self.at_punct(Punct::RParen) {
            return Err(JsError::syntax("Unexpected token ')'", self.cur.span));
        }
        let mut args: SmallVec<[ExprId; 2]> = SmallVec::new();
        self.parse_import_arg(&mut args)?;
        self.parse_import_tail_arg(&mut args)?;
        let rparen = self.expect_punct(Punct::RParen)?;
        let range = self.arena.append_exprs(&args);
        Ok(self.arena.push_expr(
            ExprKind::ImportCall { args: range },
            Span::new(import_span.start, rparen.end),
        ))
    }

    fn parse_import_tail_arg(&mut self, args: &mut SmallVec<[ExprId; 2]>) -> Result<(), JsError> {
        if !self.eat_punct(Punct::Comma)? || self.at_punct(Punct::RParen) {
            return Ok(());
        }
        self.parse_import_arg(args)?;
        let _ = self.eat_punct(Punct::Comma)?;
        if !self.at_punct(Punct::RParen) {
            return Err(JsError::syntax(
                "Dynamic import accepts at most two arguments",
                self.cur.span,
            ));
        }
        Ok(())
    }

    fn parse_import_arg(&mut self, args: &mut SmallVec<[ExprId; 2]>) -> Result<(), JsError> {
        if self.at_punct(Punct::Ellipsis) {
            return Err(JsError::syntax(
                "Spread syntax is not allowed in dynamic import",
                self.cur.span,
            ));
        }
        // A for initializer excludes `in` to leave the loop delimiter unconsumed.
        // Both import arguments are nested expressions, so neither shares that restriction.
        args.push(self.with_in_allowed(|p| p.parse_assignment_expression())?);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use crate::atom::AtomTable;
    use crate::parser::{
        parse_module, parse_module_with_proposals, parse_script, parse_script_with_proposals,
    };

    fn script_ok(source: &str) {
        let mut atoms = AtomTable::new();
        if let Err(error) = parse_script_with_proposals(source, &mut atoms, false, true) {
            panic!("expected parse success for {source:?}, got {error:?}");
        }
    }

    fn script_err(source: &str) {
        let mut atoms = AtomTable::new();
        if parse_script(source, &mut atoms, false).is_ok() {
            panic!("expected parse error for {source:?}");
        }
    }

    fn module_ok(source: &str) {
        let mut atoms = AtomTable::new();
        if let Err(error) = parse_module_with_proposals(source, &mut atoms, true) {
            panic!("expected module parse success for {source:?}, got {error:?}");
        }
    }

    fn module_err(source: &str) {
        let mut atoms = AtomTable::new();
        if parse_module(source, &mut atoms).is_ok() {
            panic!("expected module parse error for {source:?}");
        }
    }

    #[test]
    fn dynamic_import_forms_parse() {
        for source in [
            "import('./m.js')",
            "import('./m.js',)",
            "import('./m.js', options)",
            "import('./m.js', options,)",
            "import.defer('./m.js')",
            "import.defer('./m.js', options,)",
            "import.source('./m.js')",
            "import.source('./m.js', options)",
            "new (import('./m.js'))",
            "new (import('./m.js')).prop",
        ] {
            script_ok(source);
        }
    }

    #[test]
    fn import_phases_are_rejected_without_proposals() {
        for source in ["import.defer('./m.js')", "import.source('./m.js')"] {
            script_err(source);
            module_err(source);
        }
        module_err("import defer * as ns from './m.js';");
    }

    #[test]
    fn dynamic_import_allows_in_inside_for_initializers() {
        for source in [
            "for (p = import('a', 'x' in opts || undefined); false;) {}",
            "for (let p = import('a' in paths ? paths.a : 'b'); false;) {}",
            "for (obj[import('a', 'x' in opts ? opts : undefined)] in keys) {}",
        ] {
            script_ok(source);
            module_ok(source);
        }
        script_err("for (import('a') in keys) {}");
    }

    #[test]
    fn module_import_forms_parse() {
        for source in [
            "import.meta",
            "import('./m.js')",
            "import.defer('./m.js', options)",
            "import.source('./m.js')",
            "import defer * as ns from './m.js';",
        ] {
            module_ok(source);
        }
    }

    #[test]
    fn invalid_dynamic_import_forms_are_rejected() {
        for source in [
            "import.meta",
            "new import('./m.js')",
            "new import('./m.js').prop",
            "new import('./m.js')()",
            "new import.defer('./m.js')",
            "new import.source('./m.js').prop",
            "import('./m.js') = 1",
            "import.defer('./m.js') += 1",
            "import.source('./m.js')++",
            "import()",
            "import(,)",
            "import('./m.js', a, b)",
            "import(...args)",
            "import.defer(...args)",
            "import.source(...args)",
            "import.source()",
            "import.unknown('./m.js')",
            "import.defer",
            "import.source",
            "import?.('./m.js')",
            "import.defer?.('./m.js')",
            "import.\\u0064efer('./m.js')",
        ] {
            script_err(source);
        }
    }
}
