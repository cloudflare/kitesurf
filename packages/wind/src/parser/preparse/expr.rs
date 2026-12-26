// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Expression-side zero-AST preparser for deferred function bodies.
//! Unsupported expression forms bail out so the caller can fall back to a full parse.

use super::super::lexer::{Kw, Punct, TokenKind};
use super::super::{Parser, ScopeEnter};
use super::{
    Lhs, PpArrow, PpState, PpUnary, ident_is_arrow, is_assignable_lhs, is_binary_op,
    paren_is_arrow, valid_escapes,
};
use crate::atom::Atom;
use crate::error::Span;

impl Parser<'_> {
    #[inline(always)]
    pub(super) fn pp_bump(&mut self, pp: &mut PpState) -> bool {
        match self.lexer.next_token_into(&mut self.cur) {
            Ok(()) => true,
            Err(err) => pp.fail_false(err),
        }
    }

    #[inline]
    pub(super) fn pp_expect_punct(&mut self, pp: &mut PpState, p: Punct) -> bool {
        if self.at_punct(p) {
            self.pp_bump(pp)
        } else {
            self.pp_unexpected(pp)
        }
    }

    // Bail to the full parser on missing semicolons so `unfinished_statement` keeps
    // its context-specific diagnostics (such as `await` outside async functions).
    #[inline]
    pub(super) fn pp_expect_semicolon(&mut self, pp: &mut PpState) -> bool {
        if self.at_punct(Punct::Semicolon) {
            return self.pp_bump(pp);
        }
        matches!(self.cur.kind, Punct::RBrace | TokenKind::Eof) || self.cur.line_terminator_before
    }

    #[cold]
    #[inline(never)]
    fn pp_unexpected(&mut self, pp: &mut PpState) -> bool {
        pp.error = Some(self.unexpected());
        false
    }

    #[inline(always)]
    fn may_start_arrow_or_yield(&self) -> bool {
        match self.cur.kind {
            Punct::LParen => true,
            TokenKind::Ident | TokenKind::IdentEsc => {
                pp_guard!(self.ctx.in_generator, true);
                let end = self.cur.span.end as usize;
                let Some(&next) = self.source.as_bytes().get(end) else {
                    return false;
                };
                if next > b' ' && next < 0x80 {
                    (next == b'=' && self.source.as_bytes().get(end + 1) == Some(&b'>'))
                        || next == b'/'
                        || (next == b'(' && self.at_async_keyword())
                } else {
                    next != b'\n' && next != b'\r'
                }
            }
            _ => false,
        }
    }

    #[inline]
    pub(super) fn pp_expr(&mut self, pp: &mut PpState, allow_in: bool) -> Option<Lhs> {
        let mut lhs = self.pp_assign(pp, allow_in)?;
        while self.at_punct(Punct::Comma) {
            pp_guard!(!self.pp_bump(pp), None);
            self.pp_assign(pp, allow_in)?;
            lhs = Lhs::Other;
        }
        Some(lhs)
    }

    // Each expression level crosses assign, unary, postfix and primary frames before recursing,
    // so charging two levels keeps V8's native stack below STACK_BUDGET.
    #[inline]
    pub(super) fn pp_assign(&mut self, pp: &mut PpState, allow_in: bool) -> Option<Lhs> {
        pp_guard!(!self.pp_enter(pp, 2), None);
        let res = self.pp_assign_inner(pp, allow_in);
        self.pop_depth_by(2);
        res
    }

    /// Parses an arrow or yield expression if one starts at the current token.
    /// Returns `PpArrow::NotArrow` when neither form begins here.
    #[cold]
    #[inline(never)]
    fn pp_try_arrow_or_yield(&mut self, pp: &mut PpState, allow_in: bool) -> PpArrow {
        if self.at_ident() {
            let arrow_ahead =
                match ident_is_arrow(self.source.as_bytes(), self.cur.span.end as usize) {
                    Some(ahead) => ahead,
                    None => match self.peek() {
                        Ok(next) => {
                            matches!(next.kind, Punct::Arrow) && !next.line_terminator_before
                        }
                        Err(err) => return pp.fail_arrow(err),
                    },
                };
            if arrow_ahead {
                let enter = ScopeEnter {
                    is_arrow: true,
                    ..ScopeEnter::new(self.strict, false, false)
                };
                return self.pp_arrow_nested(pp, enter);
            }
            pp_guard!(self.at_async_keyword(), self.pp_try_async_arrow(pp));
            pp_guard!(
                self.ctx.in_generator && self.at_contextual("yield"),
                self.pp_yield_expr(pp, allow_in)
            );
        } else if self.at_punct(Punct::LParen) {
            match paren_is_arrow(self.source.as_bytes(), self.cur.span.start as usize) {
                Some(true) => {
                    let enter = ScopeEnter {
                        is_arrow: true,
                        ..ScopeEnter::new(self.strict, false, false)
                    };
                    return self.pp_arrow_nested(pp, enter);
                }
                None => return PpArrow::Bail,
                Some(false) => {}
            }
        }
        PpArrow::NotArrow
    }

    #[inline(always)]
    fn pp_arrow_nested(&mut self, pp: &mut PpState, enter: ScopeEnter) -> PpArrow {
        match self.pp_nested_fn(pp, enter, None, false, true, 0) {
            Ok(true) => PpArrow::Other,
            Ok(false) => PpArrow::Bail,
            Err(err) => pp.fail_arrow(err),
        }
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_try_async_arrow(&mut self, pp: &mut PpState) -> PpArrow {
        let next = match self.peek() {
            Ok(next) => next,
            Err(err) => return pp.fail_arrow(err),
        };
        pp_guard!(next.line_terminator_before, PpArrow::NotArrow);
        if matches!(next.kind, TokenKind::Ident | TokenKind::IdentEsc) {
            pp_guard!(!self.pp_bump(pp), PpArrow::Bail);
            let enter = ScopeEnter {
                is_arrow: true,
                ..ScopeEnter::new(self.strict, true, false)
            };
            return self.pp_arrow_nested(pp, enter);
        }
        if matches!(next.kind, Punct::LParen) {
            match paren_is_arrow(self.source.as_bytes(), next.span.start as usize) {
                Some(true) => {
                    pp_guard!(!self.pp_bump(pp), PpArrow::Bail);
                    let enter = ScopeEnter {
                        is_arrow: true,
                        ..ScopeEnter::new(self.strict, true, false)
                    };
                    return self.pp_arrow_nested(pp, enter);
                }
                None => return PpArrow::Bail,
                Some(false) => {}
            }
        }
        PpArrow::NotArrow
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_yield_expr(&mut self, pp: &mut PpState, allow_in: bool) -> PpArrow {
        pp_guard!(!self.pp_bump(pp), PpArrow::Bail);
        if !self.cur.line_terminator_before {
            if self.at_punct(Punct::Star) {
                pp_guard!(!self.pp_bump(pp), PpArrow::Bail);
                return if self.pp_assign(pp, allow_in).is_some() {
                    PpArrow::Other
                } else {
                    PpArrow::Bail
                };
            }
            if self.token_starts_expression() {
                return if self.pp_assign(pp, allow_in).is_some() {
                    PpArrow::Other
                } else {
                    PpArrow::Bail
                };
            }
        }
        PpArrow::Other
    }

    fn pp_assign_inner(&mut self, pp: &mut PpState, allow_in: bool) -> Option<Lhs> {
        if self.may_start_arrow_or_yield() {
            match self.pp_try_arrow_or_yield(pp, allow_in) {
                PpArrow::Other => return Some(Lhs::Other),
                PpArrow::Bail => return None,
                PpArrow::NotArrow => {}
            }
        }
        let mut lhs = self.pp_binary(pp, allow_in)?;
        let mut was_cond = false;
        while self.at_punct(Punct::Question) {
            pp_guard!(!self.pp_bump(pp), None);
            was_cond = true;
            self.pp_assign(pp, true)?;
            pp_guard!(!self.pp_expect_punct(pp, Punct::Colon), None);
            if self.may_start_arrow_or_yield() {
                match self.pp_try_arrow_or_yield(pp, allow_in) {
                    PpArrow::Other => return Some(Lhs::Other),
                    PpArrow::Bail => return None,
                    PpArrow::NotArrow => {}
                }
            }
            let next = self.pp_binary(pp, allow_in)?;
            lhs = next;
        }
        if self.at_punct(Punct::Assign) {
            pp_guard!(
                !(is_assignable_lhs(lhs, self.strict) || lhs == Lhs::Destruct),
                None
            );
            pp_guard!(!self.pp_bump(pp), None);
            return self.pp_assign(pp, allow_in).map(|_| {
                if was_cond {
                    Lhs::Other
                } else {
                    Lhs::DefaultTarget
                }
            });
        }
        if self.cur.kind.is_compound_assign() {
            pp_guard!(!is_assignable_lhs(lhs, self.strict), None);
            pp_guard!(!self.pp_bump(pp), None);
            return self.pp_assign(pp, allow_in).map(|_| Lhs::Other);
        }
        Some(if was_cond { Lhs::Other } else { lhs })
    }

    #[inline(always)]
    fn pp_binary(&mut self, pp: &mut PpState, allow_in: bool) -> Option<Lhs> {
        let (lhs, unary) = self.pp_unary(pp).into_lhs()?;
        pp_guard!(!is_binary_op(self.cur.kind, allow_in), Some(lhs));
        self.pp_binary_rest(pp, allow_in, unary)
    }

    #[inline(never)]
    fn pp_binary_rest(&mut self, pp: &mut PpState, allow_in: bool, mut unary: bool) -> Option<Lhs> {
        let (mut nullish, mut logic) = (false, false);
        let mut exp_links = 0u32;
        loop {
            match self.cur.kind {
                Punct::StarStar => {
                    pp_guard!(unary, None);
                    exp_links += 1;
                    if exp_links > super::super::MAX_CHAIN_LENGTH {
                        pp.depth_exceeded = true;
                        return None;
                    }
                }
                Punct::QuestionQuestion => {
                    exp_links = 0;
                    pp_guard!(logic, None);
                    nullish = true;
                }
                Punct::AndAnd | Punct::OrOr => {
                    exp_links = 0;
                    pp_guard!(nullish, None);
                    logic = true;
                }
                _ => exp_links = 0,
            }
            pp_guard!(!self.pp_bump(pp), None);
            let (_, u) = self.pp_unary(pp).into_lhs()?;
            unary = u;
            pp_guard!(!is_binary_op(self.cur.kind, allow_in), Some(Lhs::Other));
        }
    }

    #[inline(always)]
    fn pp_unary(&mut self, pp: &mut PpState) -> PpUnary {
        match self.cur.kind {
            Punct::Plus
            | Punct::Minus
            | Punct::Tilde
            | Punct::Not
            | Kw::Typeof
            | Kw::Void
            | Kw::Delete
            | Punct::PlusPlus
            | Punct::MinusMinus => {
                return self.pp_unary_prefix_slow(pp);
            }
            _ => {}
        }
        pp_guard!(
            self.ctx.allow_await && self.at_contextual("await"),
            self.pp_unary_prefix_slow(pp)
        );
        let Some(lhs) = self.pp_postfix(pp, false) else {
            return PpUnary::Bail;
        };
        if matches!(self.cur.kind, Punct::PlusPlus | Punct::MinusMinus)
            && !self.cur.line_terminator_before
        {
            pp_guard!(!is_assignable_lhs(lhs, self.strict), PpUnary::Bail);
            pp_guard!(!self.pp_bump(pp), PpUnary::Bail);
            return PpUnary::Other;
        }
        PpUnary::from_lhs(lhs)
    }

    // Iterative prefix scanning matches parse_unary_expression_inner so 1,024-deep chains
    // never grow the Wasm stack and longer chains bail to the full parser.
    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn pp_unary_prefix_slow(&mut self, pp: &mut PpState) -> PpUnary {
        let mut count = 0u32;
        let mut last_kind;
        let mut first_is_update = false;
        loop {
            let kind = self.cur.kind;
            let is_update = matches!(kind, Punct::PlusPlus | Punct::MinusMinus);
            if count == 0 {
                first_is_update = is_update;
            }
            last_kind = kind;
            count += 1;
            if count > super::super::MAX_CHAIN_LENGTH {
                pp.depth_exceeded = true;
                return PpUnary::Bail;
            }
            pp_guard!(!self.pp_bump(pp), PpUnary::Bail);
            let more = matches!(
                self.cur.kind,
                Punct::Plus
                    | Punct::Minus
                    | Punct::Tilde
                    | Punct::Not
                    | Punct::PlusPlus
                    | Punct::MinusMinus
                    | Kw::Typeof
                    | Kw::Void
                    | Kw::Delete
            ) || (self.ctx.allow_await && self.at_contextual("await"));
            if !more {
                break;
            }
            pp_guard!(is_update, PpUnary::Bail);
        }
        let Some(lhs) = self.pp_postfix(pp, false) else {
            return PpUnary::Bail;
        };
        let inner = if matches!(self.cur.kind, Punct::PlusPlus | Punct::MinusMinus)
            && !self.cur.line_terminator_before
        {
            pp_guard!(!is_assignable_lhs(lhs, self.strict), PpUnary::Bail);
            pp_guard!(!self.pp_bump(pp), PpUnary::Bail);
            Lhs::Other
        } else {
            lhs
        };
        match last_kind {
            Kw::Delete
                if self.strict && matches!(inner, Lhs::Ident | Lhs::Eval | Lhs::Arguments) =>
            {
                return PpUnary::Bail;
            }
            Punct::PlusPlus | Punct::MinusMinus if !is_assignable_lhs(inner, self.strict) => {
                return PpUnary::Bail;
            }
            _ => {}
        }
        if first_is_update {
            PpUnary::Other
        } else {
            PpUnary::Unary
        }
    }

    pub(super) fn pp_postfix(&mut self, pp: &mut PpState, in_new: bool) -> Option<Lhs> {
        let mut lhs = self.pp_primary(pp)?;
        loop {
            match self.cur.kind {
                Punct::Dot => {
                    let before = self.lexer.pos;
                    if let Err(err) = self.lexer.skip_dot_chain_into(&mut self.cur) {
                        return pp.fail_none(err);
                    }
                    if self.lexer.pos != before {
                        lhs = Lhs::Member;
                        continue;
                    }
                    pp_guard!(!self.pp_bump(pp), None);
                    if !self.cur.kind.is_ident_or_keyword() {
                        return None;
                    }
                    pp_guard!(!self.pp_bump(pp), None);
                    lhs = Lhs::Member;
                }
                Punct::QuestionDot => {
                    pp_guard!(!self.pp_optional_chain(pp, in_new), None);
                    lhs = Lhs::Other;
                }
                Punct::LBracket => {
                    pp_guard!(!self.pp_bump(pp), None);
                    self.pp_expr(pp, true)?;
                    pp_guard!(!self.pp_expect_punct(pp, Punct::RBracket), None);
                    lhs = Lhs::Member;
                }
                Punct::LParen => {
                    pp_guard!(lhs == Lhs::Eval, None);
                    pp_guard!(!self.pp_bump(pp), None);
                    pp_guard!(!self.pp_args(pp), None);
                    lhs = Lhs::Other;
                }
                TokenKind::TemplateNoSub | TokenKind::TemplateHead => {
                    pp_guard!(!self.pp_template(pp, true), None);
                    lhs = Lhs::Other;
                }
                _ => return Some(lhs),
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn pp_optional_chain(&mut self, pp: &mut PpState, in_new: bool) -> bool {
        if !self.pp_enter(pp, 1) {
            return false;
        }
        let res = self.pp_optional_chain_body(pp, in_new);
        self.pop_depth();
        res
    }

    #[inline(always)]
    fn pp_optional_chain_body(&mut self, pp: &mut PpState, in_new: bool) -> bool {
        pp_guard!(in_new, false);
        pp_guard!(!self.pp_bump(pp), false);
        if self.at_punct(Punct::LBracket) {
            pp_guard!(!self.pp_bump(pp), false);
            pp_guard!(self.pp_expr(pp, true).is_none(), false);
            pp_guard!(!self.pp_expect_punct(pp, Punct::RBracket), false);
        } else if self.at_punct(Punct::LParen) {
            pp_guard!(!self.pp_bump(pp), false);
            pp_guard!(!self.pp_args(pp), false);
        } else if self.cur.kind.is_ident_or_keyword() {
            pp_guard!(!self.pp_bump(pp), false);
        } else {
            return false;
        }
        true
    }

    #[inline]
    fn pp_args(&mut self, pp: &mut PpState) -> bool {
        loop {
            pp_guard!(self.at_punct(Punct::RParen), self.pp_bump(pp));
            if self.at_eof() {
                break;
            }
            pp_guard!(self.at_punct(Punct::Ellipsis) && !self.pp_bump(pp), false);
            pp_guard!(self.pp_assign(pp, true).is_none(), false);
            if !self.at_punct(Punct::Comma) {
                break;
            }
            pp_guard!(!self.pp_bump(pp), false);
        }
        self.pp_expect_punct(pp, Punct::RParen)
    }

    #[inline(always)]
    fn pp_primary(&mut self, pp: &mut PpState) -> Option<Lhs> {
        match self.cur.kind {
            TokenKind::Ident => {
                let sp = self.cur.span;
                let bytes = self.source.as_bytes();
                let end = sp.end as usize;
                let next = bytes.get(end).copied().unwrap_or(0);
                if (next <= b' ' || next == b'/' || next >= 0x80) && self.at_async_keyword() {
                    return self.pp_primary_rare(pp);
                }
                let first = bytes[sp.start as usize];
                let user = self.lazy_user;
                let lhs = if user == 0 {
                    if sp.end - sp.start >= 3
                        && matches!(first, b'e' | b'a' | b'y' | b'l' | b'p' | b's' | b'i')
                    {
                        self.pp_check_fast_ident(pp, sp)?
                    } else {
                        Lhs::Ident
                    }
                } else if sp.end - sp.start == 1
                    && let Some(atom) = self.atoms.ascii_byte_atom(first)
                {
                    if !self.atoms.last_user_eq(atom, user) {
                        self.note_lazy_ref_slow(atom, user);
                    }
                    Lhs::Ident
                } else {
                    self.pp_ident_lazy(pp, sp, first)?
                };
                if next == b'.'
                    && bytes
                        .get(end + 1)
                        .is_some_and(|&b| super::super::lexer::is_ascii_ident_start(b))
                {
                    let dot_after = (end + 1) as u32;
                    self.lexer.pos = dot_after;
                    if let Err(err) = self.lexer.skip_dot_chain_into(&mut self.cur) {
                        return pp.fail_none(err);
                    }
                    if self.lexer.pos != dot_after {
                        return Some(Lhs::Member);
                    }
                    self.lexer.pos = end as u32;
                }
                pp_guard!(!self.pp_bump(pp), None);
                Some(lhs)
            }
            TokenKind::Number | TokenKind::BigInt | Kw::True | Kw::False | Kw::Null => {
                pp_guard!(!self.pp_bump(pp), None);
                Some(Lhs::Other)
            }
            Kw::This if self.lazy_user == 0 || (!self.ctx.in_arrow && !self.ctx.class_init) => {
                let bytes = self.source.as_bytes();
                let end = self.cur.span.end as usize;
                if bytes.get(end) == Some(&b'.')
                    && bytes
                        .get(end + 1)
                        .is_some_and(|&b| super::super::lexer::is_ascii_ident_start(b))
                {
                    let dot_after = (end + 1) as u32;
                    self.lexer.pos = dot_after;
                    if let Err(err) = self.lexer.skip_dot_chain_into(&mut self.cur) {
                        return pp.fail_none(err);
                    }
                    if self.lexer.pos != dot_after {
                        return Some(Lhs::Member);
                    }
                    self.lexer.pos = end as u32;
                }
                pp_guard!(!self.pp_bump(pp), None);
                Some(Lhs::Other)
            }
            TokenKind::String => {
                let sp = self.cur.span;
                pp_guard!(!self.pp_bump(pp), None);
                valid_escapes(
                    &self.source.as_bytes()[sp.start as usize + 1..sp.end as usize - 1],
                    self.strict,
                )
                .then_some(Lhs::Other)
            }
            Punct::LParen => {
                pp_guard!(!self.pp_bump(pp), None);
                pp_guard!(self.at_punct(Punct::RParen), None);
                let inner = self.pp_expr(pp, true)?;
                pp_guard!(!self.pp_expect_punct(pp, Punct::RParen), None);
                Some(match inner {
                    Lhs::Ident | Lhs::Eval | Lhs::Arguments | Lhs::Member => inner,
                    _ => Lhs::Other,
                })
            }
            _ => self.pp_primary_rare(pp),
        }
    }

    #[inline(never)]
    fn pp_ident_lazy(&mut self, pp: &mut PpState, sp: Span, first: u8) -> Option<Lhs> {
        let atom = self.intern_plain_ident(sp);
        self.note_lazy_ref(atom);
        if sp.end - sp.start >= 3 && matches!(first, b'e' | b'a' | b'y' | b'l' | b'p' | b's' | b'i')
        {
            self.pp_check_fast_ident(pp, sp)
        } else {
            Some(Lhs::Ident)
        }
    }

    #[inline(never)]
    fn pp_check_fast_ident(&mut self, pp: &mut PpState, sp: Span) -> Option<Lhs> {
        if let Err(err) = self.check_identifier_reference(Atom::INVALID, sp, false) {
            return pp.fail_none(err);
        }
        Some(match self.slice(sp) {
            "eval" => Lhs::Eval,
            "arguments" => Lhs::Arguments,
            _ => Lhs::Ident,
        })
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_primary_rare(&mut self, pp: &mut PpState) -> Option<Lhs> {
        match self.cur.kind {
            k @ (TokenKind::Number | TokenKind::NumberLegacyOctal) => {
                let legacy_octal = k == TokenKind::NumberLegacyOctal;
                let sp = self.cur.span;
                pp_guard!(!self.pp_bump(pp), None);
                if let Err(err) = self.reject_legacy_octal(legacy_octal, sp) {
                    return pp.fail_none(err);
                }
                Some(Lhs::Other)
            }
            Kw::This => {
                pp_guard!(!self.pp_bump(pp), None);
                if self.lazy_user != 0 {
                    self.note_lazy_special(0);
                }
                Some(Lhs::Other)
            }
            k @ (TokenKind::Ident | TokenKind::IdentEsc) => {
                let has_escape = k == TokenKind::IdentEsc;
                if self.at_async_keyword() {
                    let next = match self.peek() {
                        Ok(next) => next,
                        Err(err) => return pp.fail_none(err),
                    };
                    if !next.line_terminator_before && matches!(next.kind, Kw::Function) {
                        pp_guard!(!self.pp_bump(pp), None);
                        return match self.pp_fn_expr(pp, true) {
                            Ok(res) => res,
                            Err(err) => pp.fail_none(err),
                        };
                    }
                }
                let sp = self.cur.span;
                pp_guard!(!self.pp_bump(pp), None);
                let lhs = if !has_escape && self.lazy_depth == 0 {
                    if let Err(err) = self.check_identifier_reference(Atom::INVALID, sp, false) {
                        return pp.fail_none(err);
                    }
                    match self.slice(sp) {
                        "eval" => Lhs::Eval,
                        "arguments" => Lhs::Arguments,
                        _ => Lhs::Ident,
                    }
                } else {
                    let atom = match self.intern_ident_span(sp, has_escape) {
                        Ok(atom) => atom,
                        Err(err) => return pp.fail_none(err),
                    };
                    if let Err(err) = self.check_identifier_reference(atom, sp, has_escape) {
                        return pp.fail_none(err);
                    }
                    self.note_lazy_ref(atom);
                    match self.token_identifier_text(atom, sp, has_escape) {
                        "eval" => Lhs::Eval,
                        "arguments" => Lhs::Arguments,
                        _ => Lhs::Ident,
                    }
                };
                Some(lhs)
            }
            TokenKind::TemplateNoSub | TokenKind::TemplateHead => {
                if self.pp_template(pp, false) {
                    Some(Lhs::Other)
                } else {
                    None
                }
            }
            Punct::Slash | Punct::SlashAssign => self.pp_regexp(pp),
            Kw::Super => self.pp_super(pp),
            Kw::New => self.pp_new(pp),
            Kw::Function => match self.pp_fn_expr(pp, false) {
                Ok(res) => res,
                Err(err) => pp.fail_none(err),
            },
            Kw::Class => self.pp_class(pp, None).then_some(Lhs::Other),
            Punct::LBracket => self.pp_array(pp),
            Punct::LBrace => self.pp_object(pp),
            _ => None,
        }
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_regexp(&mut self, pp: &mut PpState) -> Option<Lhs> {
        let pos = self.cur.span.start;
        self.lexer.seek(pos);
        self.cur = match self.lexer.lex_regexp() {
            Ok((token, _, _)) => token,
            Err(err) => return pp.fail_none(err),
        };
        pp_guard!(!self.pp_bump(pp), None);
        Some(Lhs::Other)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_super(&mut self, pp: &mut PpState) -> Option<Lhs> {
        pp_guard!(!self.ctx.allow_super, None);
        pp_guard!(!self.pp_bump(pp), None);
        self.mentions_super = true;
        if self.lazy_depth != 0 {
            let a = self.atoms.intern("this");
            self.note_lazy_ref(a);
            if self.ctx.allow_super_call {
                let nt = self.atoms.intern("new.target");
                self.note_lazy_ref(nt);
            }
        }
        let ok = if self.at_punct(Punct::LParen) {
            self.ctx.allow_super_call
        } else {
            self.at_punct(Punct::Dot) || self.at_punct(Punct::LBracket)
        };
        ok.then_some(Lhs::Other)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_new(&mut self, pp: &mut PpState) -> Option<Lhs> {
        if !self.pp_enter(pp, 1) {
            return None;
        }
        let res = self.pp_new_body(pp);
        self.pop_depth();
        res
    }

    #[inline(always)]
    fn pp_new_body(&mut self, pp: &mut PpState) -> Option<Lhs> {
        pp_guard!(!self.pp_bump(pp), None);
        if self.at_punct(Punct::Dot) {
            pp_guard!(!self.pp_bump(pp), None);
            pp_guard!(!self.ctx.in_function || !self.at_contextual("target"), None);
            pp_guard!(!self.pp_bump(pp), None);
            self.mentions_new_target = true;
            if self.lazy_depth != 0 {
                let a = self.atoms.intern("new.target");
                self.note_lazy_ref(a);
            }
            return Some(Lhs::Other);
        }
        self.pp_postfix(pp, true).map(|_| Lhs::Other)
    }
}
