// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Expression-side zero-AST preparser for deferred function bodies.
//! Unsupported expression forms bail out so the caller can fall back to a full parse.

use super::super::lexer::{Kw, Punct, TokenKind};
use super::super::{Parser, ScopeEnter};
use super::{
    Lhs, PpArrow, PpState, PpUnary, ident_is_arrow, is_assignable_lhs, is_binary_op,
    is_destruct_elem, paren_is_arrow, valid_escapes,
};
use crate::atom::Atom;
use crate::error::Span;

fn is_object_stop(k: TokenKind) -> bool {
    matches!(
        k,
        TokenKind::Punct(Punct::Colon | Punct::Comma | Punct::RBrace | Punct::LParen)
    )
}

macro_rules! pp_guard {
    ($cond:expr, $ret:expr) => {
        if $cond {
            return $ret;
        }
    };
}

impl Parser<'_> {
    #[inline(always)]
    fn pp_bump(&mut self, pp: &mut PpState) -> bool {
        self.prev_end = self.cur.span.end;
        match self.lexer.next_token_into(&mut self.cur) {
            Ok(()) => true,
            Err(err) => pp.fail_false(err),
        }
    }

    #[inline]
    fn pp_expect_punct(&mut self, pp: &mut PpState, p: Punct) -> bool {
        if self.at_punct(p) {
            self.pp_bump(pp)
        } else {
            self.pp_unexpected(pp)
        }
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
            TokenKind::Punct(Punct::LParen) => true,
            TokenKind::Ident { .. } => {
                pp_guard!(self.ctx.in_generator || self.at_async_keyword(), true);
                let end = self.cur.span.end as usize;
                match self.lexer.bytes.get(end).copied() {
                    Some(b'=') => self.lexer.bytes.get(end + 1) == Some(&b'>'),
                    Some(b' ' | b'\t' | 0x0B | 0x0C | b'/' | 0x80..=0xFF) => true,
                    _ => false,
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

    #[inline]
    pub(super) fn pp_assign(&mut self, pp: &mut PpState, allow_in: bool) -> Option<Lhs> {
        pp_guard!(!self.try_push_depth(), None);
        let res = self.pp_assign_inner(pp, allow_in);
        self.pop_depth();
        res
    }

    /// Parses an arrow or yield expression if one starts at the current token.
    /// Returns `PpArrow::NotArrow` when neither form begins here.
    #[cold]
    #[inline(never)]
    fn pp_try_arrow_or_yield(&mut self, pp: &mut PpState, allow_in: bool) -> PpArrow {
        if self.at_ident() {
            let arrow_ahead = match ident_is_arrow(self.lexer.bytes, self.cur.span.end as usize) {
                Some(ahead) => ahead,
                None => match self.peek() {
                    Ok(next) => {
                        matches!(next.kind, TokenKind::Punct(Punct::Arrow))
                            && !next.line_terminator_before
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
            match paren_is_arrow(self.lexer.bytes, self.cur.span.start as usize) {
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
        if matches!(next.kind, TokenKind::Ident { .. }) {
            pp_guard!(!self.pp_bump(pp), PpArrow::Bail);
            let enter = ScopeEnter {
                is_arrow: true,
                ..ScopeEnter::new(self.strict, true, false)
            };
            return self.pp_arrow_nested(pp, enter);
        }
        if matches!(next.kind, TokenKind::Punct(Punct::LParen)) {
            match paren_is_arrow(self.lexer.bytes, next.span.start as usize) {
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
        if matches!(
            self.cur.kind,
            TokenKind::Punct(
                Punct::PlusAssign
                    | Punct::MinusAssign
                    | Punct::StarAssign
                    | Punct::SlashAssign
                    | Punct::PercentAssign
                    | Punct::StarStarAssign
                    | Punct::ShlAssign
                    | Punct::ShrAssign
                    | Punct::UshrAssign
                    | Punct::BitAndAssign
                    | Punct::BitOrAssign
                    | Punct::BitXorAssign
                    | Punct::AndAndAssign
                    | Punct::OrOrAssign
                    | Punct::NullishAssign
            )
        ) {
            pp_guard!(!is_assignable_lhs(lhs, self.strict), None);
            pp_guard!(!self.pp_bump(pp), None);
            return self.pp_assign(pp, allow_in).map(|_| Lhs::Other);
        }
        Some(if was_cond { Lhs::Other } else { lhs })
    }

    #[inline]
    fn pp_binary(&mut self, pp: &mut PpState, allow_in: bool) -> Option<Lhs> {
        let (lhs, unary) = self.pp_unary(pp).into_lhs()?;
        pp_guard!(!is_binary_op(self.cur.kind, allow_in), Some(lhs));
        self.pp_binary_rest(pp, allow_in, unary)
    }

    #[inline(never)]
    fn pp_binary_rest(&mut self, pp: &mut PpState, allow_in: bool, mut unary: bool) -> Option<Lhs> {
        let (mut nullish, mut logic) = (false, false);
        loop {
            match self.cur.kind {
                TokenKind::Punct(Punct::StarStar) if unary => return None,
                TokenKind::Punct(Punct::QuestionQuestion) => {
                    pp_guard!(logic, None);
                    nullish = true;
                }
                TokenKind::Punct(Punct::AndAnd | Punct::OrOr) => {
                    pp_guard!(nullish, None);
                    logic = true;
                }
                _ => {}
            }
            pp_guard!(!self.pp_bump(pp), None);
            let (_, u) = self.pp_unary(pp).into_lhs()?;
            unary = u;
            pp_guard!(!is_binary_op(self.cur.kind, allow_in), Some(Lhs::Other));
        }
    }

    #[inline]
    fn pp_unary(&mut self, pp: &mut PpState) -> PpUnary {
        match self.cur.kind {
            TokenKind::Punct(Punct::Plus | Punct::Minus | Punct::Tilde | Punct::Not)
            | TokenKind::Keyword(Kw::Typeof | Kw::Void | Kw::Delete)
            | TokenKind::Punct(Punct::PlusPlus | Punct::MinusMinus) => {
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
        if matches!(
            self.cur.kind,
            TokenKind::Punct(Punct::PlusPlus | Punct::MinusMinus)
        ) && !self.cur.line_terminator_before
        {
            pp_guard!(!is_assignable_lhs(lhs, self.strict), PpUnary::Bail);
            pp_guard!(!self.pp_bump(pp), PpUnary::Bail);
            return PpUnary::Other;
        }
        PpUnary::from_lhs(lhs)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn pp_unary_prefix_slow(&mut self, pp: &mut PpState) -> PpUnary {
        match self.cur.kind {
            TokenKind::Keyword(Kw::Delete) => {
                pp_guard!(!self.pp_bump(pp), PpUnary::Bail);
                let Some((i, _)) = self.pp_unary(pp).into_lhs() else {
                    return PpUnary::Bail;
                };
                pp_guard!(
                    self.strict && matches!(i, Lhs::Ident | Lhs::Eval | Lhs::Arguments),
                    PpUnary::Bail
                );
                PpUnary::Unary
            }
            TokenKind::Punct(Punct::PlusPlus | Punct::MinusMinus) => {
                pp_guard!(!self.pp_bump(pp), PpUnary::Bail);
                let Some((i, _)) = self.pp_unary(pp).into_lhs() else {
                    return PpUnary::Bail;
                };
                pp_guard!(!is_assignable_lhs(i, self.strict), PpUnary::Bail);
                PpUnary::Other
            }
            _ => {
                pp_guard!(!self.pp_bump(pp), PpUnary::Bail);
                pp_guard!(self.pp_unary(pp) == PpUnary::Bail, PpUnary::Bail);
                PpUnary::Unary
            }
        }
    }

    pub(super) fn pp_postfix(&mut self, pp: &mut PpState, in_new: bool) -> Option<Lhs> {
        let mut lhs = self.pp_primary(pp)?;
        loop {
            match self.cur.kind {
                TokenKind::Punct(Punct::Dot) => {
                    pp_guard!(!self.pp_bump(pp), None);
                    if !matches!(
                        self.cur.kind,
                        TokenKind::Ident { .. } | TokenKind::Keyword(_)
                    ) {
                        return None;
                    }
                    pp_guard!(!self.pp_bump(pp), None);
                    lhs = Lhs::Member;
                }
                TokenKind::Punct(Punct::QuestionDot) => {
                    pp_guard!(!self.pp_optional_chain(pp, in_new), None);
                    lhs = Lhs::Other;
                }
                TokenKind::Punct(Punct::LBracket) => {
                    pp_guard!(!self.pp_bump(pp), None);
                    self.pp_expr(pp, true)?;
                    pp_guard!(!self.pp_expect_punct(pp, Punct::RBracket), None);
                    lhs = Lhs::Member;
                }
                TokenKind::Punct(Punct::LParen) => {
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
        pp_guard!(in_new, false);
        pp_guard!(!self.pp_bump(pp), false);
        if self.at_punct(Punct::LBracket) {
            pp_guard!(!self.pp_bump(pp), false);
            pp_guard!(self.pp_expr(pp, true).is_none(), false);
            pp_guard!(!self.pp_expect_punct(pp, Punct::RBracket), false);
        } else if self.at_punct(Punct::LParen) {
            pp_guard!(!self.pp_bump(pp), false);
            pp_guard!(!self.pp_args(pp), false);
        } else if matches!(
            self.cur.kind,
            TokenKind::Ident { .. } | TokenKind::Keyword(_)
        ) {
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
            TokenKind::Ident { has_escape: false }
                if self.lazy_depth == 0 && !self.at_async_keyword() =>
            {
                let sp = self.cur.span;
                pp_guard!(!self.pp_bump(pp), None);
                let first = self.lexer.bytes[sp.start as usize];
                if matches!(first, b'e' | b'a' | b'y' | b'l' | b'p' | b's' | b'i') {
                    self.pp_check_fast_ident(pp, sp)
                } else {
                    Some(Lhs::Ident)
                }
            }
            TokenKind::Number {
                legacy_octal: false,
                ..
            }
            | TokenKind::BigInt
            | TokenKind::Keyword(Kw::True | Kw::False | Kw::Null) => {
                pp_guard!(!self.pp_bump(pp), None);
                Some(Lhs::Other)
            }
            TokenKind::Keyword(Kw::This) if self.lazy_depth == 0 => {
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
            TokenKind::Punct(Punct::LParen) => {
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
            TokenKind::Number { legacy_octal, .. } => {
                let sp = self.cur.span;
                pp_guard!(!self.pp_bump(pp), None);
                if let Err(err) = self.reject_legacy_octal(legacy_octal, sp) {
                    return pp.fail_none(err);
                }
                Some(Lhs::Other)
            }
            TokenKind::Keyword(Kw::This) => {
                pp_guard!(!self.pp_bump(pp), None);
                if self.lazy_depth != 0 {
                    let a = self.atoms.intern("this");
                    self.note_lazy_ref(a);
                }
                Some(Lhs::Other)
            }
            TokenKind::Ident { has_escape } => {
                if self.at_async_keyword() {
                    let next = match self.peek() {
                        Ok(next) => next,
                        Err(err) => return pp.fail_none(err),
                    };
                    if !next.line_terminator_before
                        && matches!(next.kind, TokenKind::Keyword(Kw::Function))
                    {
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
            TokenKind::Punct(Punct::Slash | Punct::SlashAssign) => self.pp_regexp(pp),
            TokenKind::Keyword(Kw::Super) => self.pp_super(pp),
            TokenKind::Keyword(Kw::New) => self.pp_new(pp),
            TokenKind::Keyword(Kw::Function) => match self.pp_fn_expr(pp, false) {
                Ok(res) => res,
                Err(err) => pp.fail_none(err),
            },
            TokenKind::Keyword(Kw::Class) => match self.pp_class(pp, None) {
                Ok(ok) => ok.then_some(Lhs::Other),
                Err(err) => pp.fail_none(err),
            },
            TokenKind::Punct(Punct::LBracket) => self.pp_array(pp),
            TokenKind::Punct(Punct::LBrace) => self.pp_object(pp),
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

    #[inline(never)]
    #[optimize(size)]
    fn pp_array(&mut self, pp: &mut PpState) -> Option<Lhs> {
        pp_guard!(!self.pp_bump(pp), None);
        let (mut assignable, mut had_rest) = (true, false);
        while !self.at_punct(Punct::RBracket) && !self.at_eof() {
            if self.at_punct(Punct::Comma) {
                pp_guard!(!self.pp_bump(pp), None);
                if had_rest {
                    assignable = false;
                }
                continue;
            }
            if had_rest {
                assignable = false;
            }
            let rest = if self.at_punct(Punct::Ellipsis) {
                pp_guard!(!self.pp_bump(pp), None);
                true
            } else {
                false
            };
            let elem = self.pp_assign(pp, true)?;
            if rest {
                had_rest = true;
                if !(is_assignable_lhs(elem, self.strict) || elem == Lhs::Destruct) {
                    assignable = false;
                }
            } else if !is_destruct_elem(elem, self.strict) {
                assignable = false;
            }
            if !self.at_punct(Punct::Comma) {
                break;
            }
            pp_guard!(!self.pp_bump(pp), None);
            if rest {
                assignable = false;
            }
        }
        pp_guard!(!self.pp_expect_punct(pp, Punct::RBracket), None);
        Some(if assignable {
            Lhs::Destruct
        } else {
            Lhs::Other
        })
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_object(&mut self, pp: &mut PpState) -> Option<Lhs> {
        pp_guard!(!self.pp_bump(pp), None);
        let (mut assignable, mut had_rest, mut saw_proto) = (true, false, false);
        while !self.at_punct(Punct::RBrace) && !self.at_eof() {
            let is_rest = if self.at_punct(Punct::Ellipsis) {
                pp_guard!(!self.pp_bump(pp), None);
                true
            } else {
                false
            };
            if is_rest {
                if had_rest {
                    assignable = false;
                }
                let elem = self.pp_assign(pp, true)?;
                had_rest = true;
                if !is_assignable_lhs(elem, self.strict) {
                    assignable = false;
                }
            } else {
                if had_rest {
                    assignable = false;
                }
                let (is_async, is_gen, acc) = self.pp_object_member_mods(pp)?;
                let has_mod = is_async || is_gen || acc != 0;
                self.pp_object_prop(
                    pp,
                    has_mod,
                    (is_async, is_gen, acc),
                    &mut saw_proto,
                    &mut assignable,
                )?;
            }
            if !self.at_punct(Punct::Comma) {
                break;
            }
            pp_guard!(!self.pp_bump(pp), None);
            if is_rest {
                assignable = false;
            }
        }
        pp_guard!(!self.pp_expect_punct(pp, Punct::RBrace), None);
        Some(if assignable {
            Lhs::Destruct
        } else {
            Lhs::Other
        })
    }

    fn pp_object_member_mods(&mut self, pp: &mut PpState) -> Option<(bool, bool, u8)> {
        let (mut is_async, mut is_gen) = (false, false);
        if self.at_async_keyword() {
            let next = match self.peek() {
                Ok(next) => next,
                Err(err) => {
                    pp.error = Some(err);
                    return None;
                }
            };
            if !next.line_terminator_before && !is_object_stop(next.kind) {
                pp_guard!(!self.pp_bump(pp), None);
                is_async = true;
                if self.at_punct(Punct::Star) {
                    pp_guard!(!self.pp_bump(pp), None);
                    is_gen = true;
                }
            }
        }
        let acc = if is_async {
            0
        } else if self.at_contextual("get") || self.at_contextual("set") {
            let next = match self.peek() {
                Ok(next) => next,
                Err(err) => {
                    pp.error = Some(err);
                    return None;
                }
            };
            if is_object_stop(next.kind) {
                0
            } else {
                let kind = if self.at_contextual("get") { 1 } else { 2 };
                pp_guard!(!self.pp_bump(pp), None);
                kind
            }
        } else {
            0
        };
        if !is_async && acc == 0 && self.at_punct(Punct::Star) {
            pp_guard!(!self.pp_bump(pp), None);
            is_gen = true;
        }
        Some((is_async, is_gen, acc))
    }

    fn pp_object_prop(
        &mut self,
        pp: &mut PpState,
        has_mod: bool,
        (is_async, is_gen, acc): (bool, bool, u8),
        saw_proto: &mut bool,
        assignable: &mut bool,
    ) -> Option<()> {
        if !has_mod && let TokenKind::Ident { has_escape } = self.cur.kind {
            let next = match self.peek() {
                Ok(next) => next,
                Err(err) => {
                    pp.error = Some(err);
                    return None;
                }
            };
            if matches!(next.kind, TokenKind::Punct(Punct::Comma | Punct::RBrace)) {
                let sp = self.cur.span;
                pp_guard!(!self.pp_bump(pp), None);
                let eval_or_args = self.pp_object_eval_or_args(pp, sp, has_escape)?;
                if self.strict && eval_or_args {
                    *assignable = false;
                }
                return Some(());
            }
        }
        let is_proto = !has_mod
            && matches!(
                self.slice(self.cur.span),
                "__proto__" | "\"__proto__\"" | "'__proto__'"
            );
        match self.pp_prop_key(pp) {
            Ok(true) => {}
            Ok(false) => return None,
            Err(err) => {
                pp.error = Some(err);
                return None;
            }
        }
        pp_guard!(
            !self.pp_object_value(pp, is_proto, (is_async, is_gen, acc), saw_proto, assignable),
            None
        );
        Some(())
    }

    fn pp_object_eval_or_args(
        &mut self,
        pp: &mut PpState,
        sp: Span,
        has_escape: bool,
    ) -> Option<bool> {
        if !has_escape && self.lazy_depth == 0 {
            if let Err(err) = self.check_identifier_reference(Atom::INVALID, sp, false) {
                pp.error = Some(err);
                return None;
            }
            return Some(matches!(self.slice(sp), "eval" | "arguments"));
        }
        let atom = match self.intern_ident_span(sp, has_escape) {
            Ok(atom) => atom,
            Err(err) => {
                pp.error = Some(err);
                return None;
            }
        };
        if let Err(err) = self.check_identifier_reference(atom, sp, has_escape) {
            pp.error = Some(err);
            return None;
        }
        self.note_lazy_ref(atom);
        Some(matches!(
            self.token_identifier_text(atom, sp, has_escape),
            "eval" | "arguments"
        ))
    }

    #[inline(always)]
    fn pp_object_value(
        &mut self,
        pp: &mut PpState,
        is_proto: bool,
        (is_async, is_gen, acc): (bool, bool, u8),
        saw_proto: &mut bool,
        assignable: &mut bool,
    ) -> bool {
        let has_mod = is_async || is_gen || acc != 0;
        if !has_mod && self.at_punct(Punct::Colon) {
            pp_guard!(!self.pp_bump(pp), false);
            if is_proto {
                pp_guard!(*saw_proto, false);
                *saw_proto = true;
            }
            let Some(val) = self.pp_assign(pp, true) else {
                return false;
            };
            if !is_destruct_elem(val, self.strict) {
                *assignable = false;
            }
        } else if self.at_punct(Punct::LParen) {
            *assignable = false;
            let enter = ScopeEnter {
                allow_super: true,
                ..ScopeEnter::new(self.strict, is_async, is_gen)
            };
            match self.pp_nested_fn(pp, enter, None, false, false, acc) {
                Ok(true) => {}
                Ok(false) => return false,
                Err(err) => return pp.fail_false(err),
            }
        } else {
            return false;
        }
        true
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn pp_template(&mut self, pp: &mut PpState, tagged: bool) -> bool {
        let no_sub = matches!(self.cur.kind, TokenKind::TemplateNoSub);
        let sp = self.cur.span;
        pp_guard!(!self.pp_bump(pp), false);
        if !tagged
            && !valid_escapes(
                &self.source.as_bytes()[sp.start as usize..sp.end as usize],
                true,
            )
        {
            return false;
        }
        pp_guard!(no_sub, true);
        loop {
            pp_guard!(self.pp_expr(pp, true).is_none(), false);
            pp_guard!(!self.at_punct(Punct::RBrace), false);
            let end = self.cur.span.end;
            let cont = match self.lexer.lex_template_continuation(end as usize) {
                Ok(cont) => cont,
                Err(err) => return pp.fail_false(err),
            };
            self.prev_end = end;
            self.cur = cont;
            let tail = match cont.kind {
                TokenKind::TemplateTail => true,
                TokenKind::TemplateMiddle => false,
                _ => return false,
            };
            if !tagged
                && !valid_escapes(
                    &self.source.as_bytes()[cont.span.start as usize..cont.span.end as usize],
                    true,
                )
            {
                return false;
            }
            pp_guard!(!self.pp_bump(pp), false);
            pp_guard!(tail, true);
        }
    }
}
