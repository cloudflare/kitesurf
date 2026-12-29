// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Syntax errors that name a token or an identifier, in the words that V8 uses.

use alloc::borrow::ToOwned;
use alloc::string::String;

use super::Parser;
use super::lexer::{Kw, Token, TokenKind};
use super::{PError, PResult, kw_name, punct_name};
use crate::atom::{Atom, AtomTable};
use crate::error::Span;

pub(super) const BAD_TARGET: &str = "Invalid left-hand side in assignment";

/// Joins string parts into one message without `core::fmt`.
#[cold]
fn join_parts(parts: &[&str]) -> String {
    let mut message = String::with_capacity(parts.iter().map(|part| part.len()).sum());
    for part in parts {
        message.push_str(part);
    }
    message
}

/// The error for a second declaration of `name` in one scope.
#[cold]
pub(super) fn redeclared(atoms: &AtomTable, name: Atom, span: Span) -> PError {
    let name = atoms.resolve(name).unwrap_or("");
    let message = join_parts(&["Identifier '", name, "' has already been declared"]);
    PError::syntax(message, span)
}

/// The error for a private name that no class around it declares.
#[cold]
pub(super) fn undeclared_private(atoms: &AtomTable, name: Atom, span: Span) -> PError {
    let name = atoms.resolve(name).unwrap_or("").trim_start_matches('#');
    let parts = [
        "Private field '#",
        name,
        "' must be declared in an enclosing class",
    ];
    PError::syntax(join_parts(&parts), span)
}

impl Parser<'_> {
    #[cold]
    #[inline(never)]
    pub(crate) fn depth_limit_error(&self, span: Span) -> PError {
        let kind = crate::nesting::limit_error_kind();
        PError::new(kind, "Maximum parser nesting depth exceeded").with_span(span)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn push_depth_slow(&mut self, next: u32, span: Span) -> PResult<()> {
        if crate::nesting::check_level_slow(next) {
            self.safe_depth = crate::nesting::safe_limit();
            return Ok(());
        }
        self.depth -= 1;
        Err(self.depth_limit_error(span))
    }

    /// Lowers `safe_depth` and `nesting::SAFE` after deep unwinding or a checkpoint rewind.
    /// Up to `floor` levels fit at 8 KiB each inside `BUDGET`; above it at most 8 stay unprobed.
    #[cold]
    #[inline(never)]
    pub(crate) fn clamp_safe_depth(&mut self) {
        let cap = self.floor.max(self.depth.saturating_add(self.initial_safe));
        if self.safe_depth > cap {
            self.safe_depth = cap;
        }
        crate::nesting::clamp_safe(self.safe_depth);
    }

    #[inline]
    pub(crate) fn push_depth(&mut self, span: Span) -> PResult<()> {
        let next = self.depth + 1;
        self.depth = next;
        if next <= self.safe_depth {
            return Ok(());
        }
        self.push_depth_slow(next, span)
    }

    #[inline]
    pub(crate) fn pop_depth(&mut self) {
        self.pop_depth_by(1);
    }

    #[inline]
    pub(crate) fn pop_depth_by(&mut self, step: u32) {
        self.depth -= step;
        if self.safe_depth > self.floor {
            self.clamp_safe_depth();
        }
    }

    #[inline]
    pub(crate) fn try_push_depth_by(&mut self, step: u32) -> bool {
        let next = self.depth + step;
        if next <= self.safe_depth {
            self.depth = next;
            return true;
        }
        self.try_push_depth_slow(next)
    }

    #[cold]
    #[inline(never)]
    fn try_push_depth_slow(&mut self, next: u32) -> bool {
        if crate::nesting::check_level_slow(next) {
            self.safe_depth = crate::nesting::safe_limit();
            self.depth = next;
            return true;
        }
        false
    }

    #[cold]
    pub(super) fn redeclared(&self, name: Atom, span: Span) -> PError {
        redeclared(self.atoms, name, span)
    }

    /// The error for the current token where the grammar allows no such token.
    #[cold]
    #[inline(never)]
    pub(super) fn unexpected(&self) -> PError {
        self.unexpected_token(self.cur)
    }

    #[cold]
    #[inline(never)]
    pub(super) fn unexpected_token(&self, token: Token) -> PError {
        let text = self.slice(token.span);
        let message = match token.kind {
            TokenKind::Eof => "Unexpected end of input".to_owned(),
            TokenKind::Ident | TokenKind::IdentEsc => {
                join_parts(&["Unexpected identifier '", text, "'"])
            }
            TokenKind::PrivateIdent | TokenKind::PrivateIdentEsc => {
                join_parts(&["Unexpected identifier '", text, "'"])
            }
            Kw::Enum => "Unexpected reserved word".to_owned(),
            word if word.is_keyword() => join_parts(&["Unexpected token '", kw_name(word), "'"]),
            TokenKind::Number | TokenKind::NumberLegacyOctal | TokenKind::BigInt => {
                "Unexpected number".to_owned()
            }
            TokenKind::String => "Unexpected string".to_owned(),
            TokenKind::TemplateNoSub
            | TokenKind::TemplateHead
            | TokenKind::TemplateMiddle
            | TokenKind::TemplateTail => "Unexpected template string".to_owned(),
            TokenKind::RegExp => "Unexpected regular expression".to_owned(),
            sign => join_parts(&["Unexpected token '", punct_name(sign), "'"]),
        };
        PError::syntax(message, token.span)
    }

    /// The error for a statement that goes on where it has to end. After an `await` outside
    /// of an async function that is its operand.
    #[cold]
    #[inline(never)]
    pub(super) fn unfinished_statement(&self) -> PError {
        let bytes = self.source.as_bytes();
        let mut end = (self.cur.span.start as usize).min(bytes.len());
        while end > 0 {
            match bytes[end - 1] {
                b' ' | b'\t' | 0x0B | 0x0C => end -= 1,
                b'/' if end >= 2 && bytes[end - 2] == b'*' => {
                    let mut j = end - 2;
                    while j >= 2 && !(bytes[j - 2] == b'/' && bytes[j - 1] == b'*') {
                        j -= 1;
                    }
                    if j < 2 {
                        break;
                    }
                    end = j - 2;
                }
                _ => break,
            }
        }
        let before = self.source[..end]
            .trim_end_matches(|c: char| c != '\n' && c != '\r' && c.is_whitespace());
        let is_await = before.strip_suffix("await").is_some_and(|rest| {
            !rest.ends_with(|last: char| last.is_alphanumeric() || matches!(last, '_' | '$' | '.'))
        });
        if is_await {
            return PError::syntax(
                "await is only valid in async functions and the top level bodies of modules",
                self.cur.span,
            );
        }
        self.unexpected()
    }
}

#[cfg(test)]
#[path = "messages_tests.rs"]
mod tests;
