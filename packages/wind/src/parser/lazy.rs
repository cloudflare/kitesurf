// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Fast preparse of one function source: lexical validation and metadata without AST nodes.

#![forbid(unsafe_code)]

use smallvec::SmallVec;

use crate::compiler::bytecode::ChunkFlags;
use crate::error::Span;
use crate::parser::PError as JsError;
use crate::parser::lexer::{Kw, Lexer, LexerState, Punct, Token, TokenKind};

pub const FLAG_STRICT: u16 = ChunkFlags::STRICT;
pub const FLAG_ARROW: u16 = ChunkFlags::ARROW;
pub const FLAG_GENERATOR: u16 = ChunkFlags::GENERATOR;
pub const FLAG_ASYNC: u16 = ChunkFlags::ASYNC;
pub const FLAG_EXPR_BODY: u16 = 1 << 8;

/// Pre-parsed function extent and summary flags stored in a lazy source table.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LazyFunctionSpan {
    pub source_start: u32,
    pub source_end: u32,
    pub flags: u16,
    pub param_count: u16,
    pub references_arguments: bool,
    pub may_capture_outer: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Delim {
    Brace,
    Paren,
    Bracket,
    TemplateExpr,
}

#[derive(Clone, Copy)]
struct OpenDelim {
    kind: Delim,
    span: Span,
    nested_fn_body: bool,
    saved_strict: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Region {
    Params,
    Body,
}

#[derive(Clone, Copy)]
struct PendingIdent<'a> {
    text: &'a str,
    after_dot: bool,
    allow_colon: bool,
}

struct TokenScanner<'a> {
    lexer: Lexer<'a>,
    regex_allowed: bool,
}

impl<'a> TokenScanner<'a> {
    fn new(source: &'a str) -> Self {
        Self {
            lexer: Lexer::new(source),
            regex_allowed: true,
        }
    }

    fn next(&mut self) -> Result<Token, JsError> {
        let mut token = self.lexer.next_token()?;
        let slash_start = matches!(
            token.kind,
            TokenKind::Punct(Punct::Slash) | TokenKind::Punct(Punct::SlashAssign)
        );
        if self.regex_allowed && slash_start {
            self.lexer.restore(LexerState {
                pos: token.span.start,
            });
            token = self.lexer.lex_regexp()?;
        }
        self.regex_allowed = regex_allowed_after(token);
        Ok(token)
    }

    fn peek(&mut self) -> Result<Token, JsError> {
        let state = self.lexer.state();
        let token = self.lexer.next_token();
        self.lexer.restore(state);
        token
    }
}

fn regex_allowed_after(token: Token) -> bool {
    match token.kind {
        TokenKind::Ident { .. }
        | TokenKind::PrivateIdent { .. }
        | TokenKind::Number { .. }
        | TokenKind::BigInt
        | TokenKind::String
        | TokenKind::TemplateNoSub
        | TokenKind::TemplateTail
        | TokenKind::RegExp { .. } => false,
        TokenKind::Keyword(kw) => !matches!(
            kw,
            Kw::This | Kw::True | Kw::False | Kw::Null | Kw::Super | Kw::Function
        ),
        TokenKind::Punct(punct) => !matches!(
            punct,
            Punct::RParen | Punct::RBracket | Punct::RBrace | Punct::PlusPlus | Punct::MinusMinus
        ),
        TokenKind::TemplateHead | TokenKind::TemplateMiddle | TokenKind::Eof => true,
    }
}

fn token_text(source: &str, token: Token) -> &str {
    let start = token.span.start as usize;
    let end = token.span.end as usize;
    source.get(start..end).unwrap_or("")
}

fn is_strict_reserved(text: &str) -> bool {
    const RESERVED: [&str; 9] = [
        "implements",
        "interface",
        "let",
        "package",
        "private",
        "protected",
        "public",
        "static",
        "yield",
    ];
    RESERVED.contains(&text)
}

fn allowed_colon_context(prev: Option<Token>) -> bool {
    match prev.map(|token| token.kind) {
        None => true,
        Some(TokenKind::Punct(punct)) => matches!(
            punct,
            Punct::LBrace | Punct::Comma | Punct::Semicolon | Punct::RBrace
        ),
        _ => false,
    }
}

struct Preparser<'a> {
    source: &'a str,
    scanner: TokenScanner<'a>,
    delims: SmallVec<[OpenDelim; 16]>,
    strict: bool,
    directive_phase: bool,
    flags: u16,
    param_count: u16,
    param_segment_has: bool,
    param_initializer: bool,
    bindings: SmallVec<[(Span, &'a str); 16]>,
    locals: SmallVec<[&'a str; 16]>,
    references_arguments: bool,
    may_capture_outer: bool,
    nested_fn_depth: u32,
    pending_binding: bool,
    pending_fn_paren: bool,
    fn_paren_marker: Option<usize>,
    pending_fn_body: bool,
    prev: Option<Token>,
    pending_ident: Option<PendingIdent<'a>>,
}

impl<'a> Preparser<'a> {
    fn new(source: &'a str, strict: bool) -> Self {
        Self {
            source,
            scanner: TokenScanner::new(source),
            delims: SmallVec::new(),
            strict,
            directive_phase: false,
            flags: 0,
            param_count: 0,
            param_segment_has: false,
            param_initializer: false,
            bindings: SmallVec::new(),
            locals: SmallVec::new(),
            references_arguments: false,
            may_capture_outer: false,
            nested_fn_depth: 0,
            pending_binding: false,
            pending_fn_paren: false,
            fn_paren_marker: None,
            pending_fn_body: false,
            prev: None,
            pending_ident: None,
        }
    }

    fn err(message: impl Into<String>, span: Span) -> JsError {
        JsError::syntax(message, span)
    }

    fn add_binding(&mut self, span: Span, text: &'a str) -> Result<(), JsError> {
        self.validate_binding_name(text, span, self.strict)?;
        if self.nested_fn_depth == 0 {
            self.locals.push(text);
            self.bindings.push((span, text));
        }
        Ok(())
    }

    fn validate_binding_name(&self, text: &str, span: Span, strict: bool) -> Result<(), JsError> {
        if !strict {
            return Ok(());
        }
        if is_strict_reserved(text) || text == "eval" || text == "arguments" {
            return Err(Self::err(
                format!("'{text}' is not a valid binding identifier in strict mode"),
                span,
            ));
        }
        Ok(())
    }

    fn finish_pending(&mut self, next: Token) -> Result<(), JsError> {
        let Some(pending) = self.pending_ident.take() else {
            return Ok(());
        };
        if matches!(next.kind, TokenKind::Keyword(Kw::Function)) && pending.text == "async" {
            return Ok(());
        }
        if pending.after_dot {
            return Ok(());
        }
        if matches!(next.kind, TokenKind::Punct(Punct::Colon)) && pending.allow_colon {
            return Ok(());
        }
        if self.nested_fn_depth > 0 {
            return Ok(());
        }
        if !self.locals.contains(&pending.text) {
            if pending.text == "arguments" {
                self.references_arguments = true;
            } else {
                self.may_capture_outer = true;
            }
        }
        Ok(())
    }

    fn prev_is_dot(&self) -> bool {
        matches!(
            self.prev.map(|token| token.kind),
            Some(TokenKind::Punct(Punct::Dot) | TokenKind::Punct(Punct::QuestionDot))
        )
    }

    fn check_strict_identifier(&mut self, text: &'a str, span: Span) -> Result<(), JsError> {
        if !self.strict || !is_strict_reserved(text) || self.prev_is_dot() {
            return Ok(());
        }
        if text == "yield" && self.flags & FLAG_GENERATOR != 0 {
            return Ok(());
        }
        let next = self.scanner.peek()?;
        if matches!(next.kind, TokenKind::Punct(Punct::Colon)) && allowed_colon_context(self.prev) {
            return Ok(());
        }
        let static_modifier = text == "static"
            && allowed_colon_context(self.prev)
            && matches!(
                next.kind,
                TokenKind::Ident { .. }
                    | TokenKind::Keyword(_)
                    | TokenKind::Punct(
                        Punct::LParen
                            | Punct::LBracket
                            | Punct::Star
                            | Punct::LBrace
                            | Punct::Colon
                    )
            );
        if static_modifier {
            return Ok(());
        }
        Err(Self::err(
            format!("'{text}' is a reserved identifier in strict mode"),
            span,
        ))
    }

    fn process_ident(
        &mut self,
        token: Token,
        region: Region,
        base_depth: usize,
    ) -> Result<(), JsError> {
        let text = token_text(self.source, token);
        let escaped =
            matches!(token.kind, TokenKind::Ident { has_escape: true }) || text.starts_with('\\');
        if self.pending_binding {
            self.pending_binding = false;
            if escaped {
                return Ok(());
            }
            return self.add_binding(token.span, text);
        }
        if region == Region::Params
            && !self.param_initializer
            && self.delims.len() == base_depth + 1
            && !self.prev_is_dot()
            && !escaped
        {
            self.param_segment_has = true;
            return self.add_binding(token.span, text);
        }
        if region == Region::Params && self.delims.len() > base_depth + 1 && !self.prev_is_dot() {
            self.param_segment_has = true;
        }
        if text == "let" {
            let next = self.scanner.peek()?;
            let declaration = matches!(
                next.kind,
                TokenKind::Ident { .. } | TokenKind::Punct(Punct::LBracket | Punct::LBrace)
            );
            if declaration && region != Region::Params {
                self.pending_binding = true;
                return Ok(());
            }
        }
        if !escaped {
            self.check_strict_identifier(text, token.span)?;
        }
        self.pending_ident = Some(PendingIdent {
            text,
            after_dot: self.prev_is_dot(),
            allow_colon: allowed_colon_context(self.prev),
        });
        Ok(())
    }

    fn handle_token(
        &mut self,
        token: Token,
        region: Region,
        base_depth: usize,
    ) -> Result<(), JsError> {
        match token.kind {
            TokenKind::Punct(Punct::LBrace | Punct::LParen | Punct::LBracket) => {
                self.pending_binding = false;
                self.open_delim(token, region)?;
            }
            TokenKind::Punct(Punct::RBrace | Punct::RParen | Punct::RBracket) => {
                self.close_delim(token)?;
            }
            TokenKind::TemplateHead => self.push_plain_delim(Delim::TemplateExpr, token.span),
            TokenKind::String if region == Region::Body && self.directive_phase => {
                let raw = token_text(self.source, token);
                if raw == "\"use strict\"" || raw == "'use strict'" {
                    let next = self.scanner.peek()?;
                    let directive_end = matches!(
                        next.kind,
                        TokenKind::Eof
                            | TokenKind::Punct(Punct::Semicolon | Punct::RBrace | Punct::Comma)
                    ) || next.line_terminator_before;
                    if directive_end {
                        self.strict = true;
                        self.flags |= FLAG_STRICT;
                    }
                }
            }
            TokenKind::Keyword(Kw::With) if self.strict => {
                return Err(Self::err(
                    "'with' statement is not allowed in strict mode",
                    token.span,
                ));
            }
            TokenKind::Keyword(Kw::Var | Kw::Const | Kw::Class | Kw::Function)
                if !self.prev_is_dot() =>
            {
                self.pending_binding = true;
                if matches!(token.kind, TokenKind::Keyword(Kw::Function))
                    && region != Region::Params
                {
                    self.pending_fn_paren = true;
                }
            }
            TokenKind::Punct(Punct::Star) => {
                if !matches!(
                    self.prev.map(|prev| prev.kind),
                    Some(TokenKind::Keyword(Kw::Function))
                ) {
                    self.pending_binding = false;
                }
            }
            TokenKind::Number {
                legacy_octal: true, ..
            } if self.strict => {
                return Err(Self::err(
                    "Legacy octal literals are not allowed in strict mode",
                    token.span,
                ));
            }
            TokenKind::Ident { .. } => self.process_ident(token, region, base_depth)?,
            _ => {
                if self.pending_binding && !matches!(token.kind, TokenKind::Punct(Punct::Star)) {
                    self.pending_binding = false;
                }
            }
        }
        if region == Region::Params && self.delims.len() == base_depth + 1 {
            match token.kind {
                TokenKind::Punct(Punct::Comma) => {
                    if self.param_segment_has {
                        self.param_count = self.param_count.saturating_add(1);
                    }
                    self.param_segment_has = false;
                    self.param_initializer = false;
                }
                TokenKind::Punct(Punct::RParen) => {}
                TokenKind::Punct(Punct::Assign) => self.param_initializer = true,
                TokenKind::Eof => {}
                _ => self.param_segment_has = true,
            }
        }
        if region == Region::Body {
            let keep_prologue = matches!(
                token.kind,
                TokenKind::String | TokenKind::Punct(Punct::Semicolon)
            );
            if self.directive_phase && !keep_prologue {
                self.directive_phase = false;
            }
        }
        self.prev = Some(token);
        Ok(())
    }

    fn push_plain_delim(&mut self, kind: Delim, span: Span) {
        let saved_strict = self.strict;
        self.delims.push(OpenDelim {
            kind,
            span,
            nested_fn_body: false,
            saved_strict,
        });
    }

    fn open_delim(&mut self, token: Token, region: Region) -> Result<(), JsError> {
        let kind = match token.kind {
            TokenKind::Punct(Punct::LBrace) => Delim::Brace,
            TokenKind::Punct(Punct::LParen) => Delim::Paren,
            _ => Delim::Bracket,
        };
        let fn_params = kind == Delim::Paren && self.pending_fn_paren && region != Region::Params;
        if fn_params {
            self.pending_fn_paren = false;
        }
        let fn_body = kind == Delim::Brace && self.pending_fn_body;
        self.pending_fn_body = false;
        let nested_scope = fn_params || fn_body;
        let saved_strict = self.strict;
        self.delims.push(OpenDelim {
            kind,
            span: token.span,
            nested_fn_body: nested_scope,
            saved_strict,
        });
        if fn_params {
            self.fn_paren_marker = Some(self.delims.len());
        }
        if nested_scope {
            self.nested_fn_depth += 1;
            if fn_body {
                self.directive_phase = true;
            }
        }
        Ok(())
    }

    fn close_delim(&mut self, token: Token) -> Result<(), JsError> {
        let expected = match token.kind {
            TokenKind::Punct(Punct::RBrace) => Delim::Brace,
            TokenKind::Punct(Punct::RParen) => Delim::Paren,
            _ => Delim::Bracket,
        };
        let Some(top) = self.delims.last().copied() else {
            return Err(Self::err("Unexpected token", token.span));
        };
        if token.kind == TokenKind::Punct(Punct::RBrace) && top.kind == Delim::TemplateExpr {
            self.delims.pop();
            let cont = self
                .scanner
                .lexer
                .lex_template_continuation(token.span.end as usize)?;
            self.scanner.regex_allowed = matches!(
                cont.kind,
                TokenKind::TemplateMiddle | TokenKind::TemplateHead
            );
            return match cont.kind {
                TokenKind::TemplateTail => Ok(()),
                TokenKind::TemplateMiddle => {
                    self.push_plain_delim(Delim::TemplateExpr, token.span);
                    Ok(())
                }
                _ => Err(Self::err(
                    "Invalid template literal continuation",
                    cont.span,
                )),
            };
        }
        if top.kind != expected {
            return Err(Self::err("Unexpected token", token.span));
        }
        self.delims.pop();
        if top.nested_fn_body {
            self.nested_fn_depth = self.nested_fn_depth.saturating_sub(1);
            self.strict = top.saved_strict;
            self.directive_phase = false;
        }
        if matches!(token.kind, TokenKind::Punct(Punct::RParen))
            && self.fn_paren_marker == Some(self.delims.len() + 1)
        {
            self.fn_paren_marker = None;
            self.pending_fn_body = true;
        }
        Ok(())
    }

    fn scan_until(&mut self, base_depth: usize, region: Region) -> Result<Span, JsError> {
        loop {
            let token = self.scanner.next()?;
            self.finish_pending(token)?;
            if matches!(token.kind, TokenKind::Eof) {
                let eof = self.source.len() as u32;
                let span = self
                    .delims
                    .get(base_depth)
                    .map_or_else(|| Span::new(eof, eof), |open| open.span);
                return Err(Self::err("Unexpected end of input", span));
            }
            self.handle_token(token, region, base_depth)?;
            if self.delims.len() <= base_depth {
                return Ok(token.span);
            }
        }
    }

    fn scan_params(&mut self, open_span: Span) -> Result<(), JsError> {
        self.param_count = 0;
        self.param_segment_has = false;
        self.param_initializer = false;
        let base = self.delims.len();
        self.push_plain_delim(Delim::Paren, open_span);
        self.scan_until(base, Region::Params)?;
        if self.param_segment_has {
            self.param_count = self.param_count.saturating_add(1);
        }
        Ok(())
    }

    fn scan_block_body(&mut self, open_span: Span) -> Result<Span, JsError> {
        self.directive_phase = true;
        let base = self.delims.len();
        self.push_plain_delim(Delim::Brace, open_span);
        self.scan_until(base, Region::Body)
    }

    fn scan_expr_body(&mut self, first: Token) -> Result<u32, JsError> {
        let mut last_end = first.span.end;
        let mut next = Some(first);
        loop {
            let token = match next.take() {
                Some(token) => token,
                None => self.scanner.next()?,
            };
            self.finish_pending(token)?;
            if matches!(token.kind, TokenKind::Eof) {
                if let Some(open) = self.delims.last() {
                    return Err(Self::err("Unexpected end of input", open.span));
                }
                return Ok(last_end);
            }
            if matches!(token.kind, TokenKind::Punct(Punct::Semicolon)) && self.delims.is_empty() {
                let eof = self.scanner.next()?;
                if matches!(eof.kind, TokenKind::Eof) {
                    return Ok(last_end);
                }
                return Err(Self::err("Unexpected token", eof.span));
            }
            self.handle_token(token, Region::Body, 0)?;
            last_end = self.scanner.lexer.pos;
        }
    }

    fn expect_arrow(&mut self) -> Result<(), JsError> {
        let token = self.scanner.next()?;
        if matches!(token.kind, TokenKind::Punct(Punct::Arrow)) && !token.line_terminator_before {
            return Ok(());
        }
        Err(Self::err("Expected '=>'", token.span))
    }

    fn parse_function(&mut self, is_async: bool) -> Result<(u32, bool), JsError> {
        if is_async {
            self.flags |= FLAG_ASYNC;
        }
        let mut next = self.scanner.next()?;
        if matches!(next.kind, TokenKind::Punct(Punct::Star)) {
            self.flags |= FLAG_GENERATOR;
            next = self.scanner.next()?;
        }
        if let TokenKind::Ident { .. } = next.kind {
            self.add_binding(next.span, token_text(self.source, next))?;
            next = self.scanner.next()?;
        }
        if !matches!(next.kind, TokenKind::Punct(Punct::LParen)) {
            return Err(Self::err("Expected '('", next.span));
        }
        self.scan_params(next.span)?;
        let body = self.scanner.next()?;
        if !matches!(body.kind, TokenKind::Punct(Punct::LBrace)) {
            return Err(Self::err("Expected '{'", body.span));
        }
        let close = self.scan_block_body(body.span)?;
        Ok((close.end, false))
    }

    fn parse_arrow(
        &mut self,
        first: Token,
        is_async: bool,
        first_is_paren: bool,
    ) -> Result<(u32, bool), JsError> {
        self.flags |= FLAG_ARROW;
        if is_async {
            self.flags |= FLAG_ASYNC;
        }
        if first_is_paren {
            self.scan_params(first.span)?;
        } else {
            self.param_count = 1;
            self.param_segment_has = false;
            if let TokenKind::Ident { .. } = first.kind {
                self.add_binding(first.span, token_text(self.source, first))?;
            }
        }
        self.expect_arrow()?;
        let body = self.scanner.next()?;
        if matches!(body.kind, TokenKind::Punct(Punct::LBrace)) {
            let close = self.scan_block_body(body.span)?;
            return Ok((close.end, false));
        }
        if matches!(body.kind, TokenKind::Eof) {
            return Err(Self::err("Unexpected end of input", body.span));
        }
        self.flags |= FLAG_EXPR_BODY;
        let end = self.scan_expr_body(body)?;
        Ok((end, true))
    }
}

/// Pre-parses one complete function source and returns its extent and metadata.
pub fn preparse_function_body(
    source: &str,
    strict: bool,
) -> Result<LazyFunctionSpan, crate::error::JsError> {
    preparse_inner(source, strict).map_err(JsError::into_inner)
}

fn preparse_inner(source: &str, strict: bool) -> Result<LazyFunctionSpan, JsError> {
    let mut preparser = Preparser::new(source, strict);
    if strict {
        preparser.flags |= FLAG_STRICT;
    }
    let first = preparser.scanner.next()?;
    let start = first.span.start;
    let (end, expression_body) = match first.kind {
        TokenKind::Keyword(Kw::Function) => preparser.parse_function(false)?,
        TokenKind::Punct(Punct::LParen) => preparser.parse_arrow(first, false, true)?,
        TokenKind::Ident { .. } => {
            let text = token_text(source, first);
            if text == "async" {
                let next = preparser.scanner.peek()?;
                if matches!(next.kind, TokenKind::Keyword(Kw::Function))
                    && !next.line_terminator_before
                {
                    preparser.scanner.next()?;
                    preparser.parse_function(true)?
                } else if matches!(next.kind, TokenKind::Punct(Punct::LParen))
                    && !next.line_terminator_before
                {
                    let opened = preparser.scanner.next()?;
                    preparser.parse_arrow(opened, true, true)?
                } else if matches!(next.kind, TokenKind::Ident { .. })
                    && !next.line_terminator_before
                {
                    let param = preparser.scanner.next()?;
                    preparser.parse_arrow(param, true, false)?
                } else {
                    return Err(JsError::syntax("Unexpected token", next.span));
                }
            } else {
                preparser.parse_arrow(first, false, false)?
            }
        }
        _ => return Err(JsError::syntax("Unexpected token", first.span)),
    };
    if !expression_body {
        let trailing = preparser.scanner.next()?;
        if matches!(trailing.kind, TokenKind::Punct(Punct::Semicolon)) {
            let eof = preparser.scanner.next()?;
            if !matches!(eof.kind, TokenKind::Eof) {
                return Err(JsError::syntax("Unexpected token", eof.span));
            }
        } else if !matches!(trailing.kind, TokenKind::Eof) {
            return Err(JsError::syntax("Unexpected token", trailing.span));
        }
    }
    let eof = source.len() as u32;
    preparser.finish_pending(Token {
        kind: TokenKind::Eof,
        span: Span::new(eof, eof),
        line_terminator_before: false,
    })?;
    let final_strict = preparser.strict;
    for &(span, text) in &preparser.bindings {
        preparser.validate_binding_name(text, span, final_strict)?;
    }
    let flags = preparser.flags | if final_strict { FLAG_STRICT } else { 0 };
    Ok(LazyFunctionSpan {
        source_start: start,
        source_end: end,
        flags,
        param_count: preparser.param_count,
        references_arguments: preparser.references_arguments,
        may_capture_outer: preparser.may_capture_outer,
    })
}
