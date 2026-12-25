// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Expression-side zero-AST preparser for deferred function bodies.
//! Unsupported expression forms bail out so the caller can fall back to a full parse.

use super::super::lexer::{Kw, LexerState, Punct, TokenKind};
use super::super::{PResult, Parser, ScopeEnter};
use super::{
    Lhs, PpState, ident_is_arrow, is_assignable_lhs, is_binary_op, is_destruct_elem,
    paren_is_arrow, valid_escapes,
};
use crate::atom::Atom;

impl Parser<'_> {
    #[inline]
    pub(super) fn pp_expr(&mut self, pp: &mut PpState, allow_in: bool) -> PResult<Option<Lhs>> {
        let Some(mut lhs) = self.pp_assign(pp, allow_in)? else {
            return self.pp_expr_bail();
        };
        while self.eat_punct(Punct::Comma)? {
            if self.pp_assign(pp, allow_in)?.is_none() {
                return self.pp_expr_bail();
            }
            lhs = Lhs::Other;
        }
        Ok(Some(lhs))
    }

    #[inline]
    pub(super) fn pp_assign(&mut self, pp: &mut PpState, allow_in: bool) -> PResult<Option<Lhs>> {
        if self.push_depth(self.cur.span).is_err() {
            return self.pp_expr_bail();
        }
        let res = self.pp_assign_inner(pp, allow_in);
        self.pop_depth();
        res
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn pp_expr_bail(&self) -> PResult<Option<Lhs>> {
        Ok(None)
    }

    /// Parses an arrow or yield if present; `None` means neither starts here.
    fn pp_try_arrow_or_yield(
        &mut self,
        pp: &mut PpState,
        allow_in: bool,
    ) -> PResult<Option<Option<Lhs>>> {
        if self.at_ident() {
            let arrow_ahead = match ident_is_arrow(self.lexer.bytes, self.cur.span.end as usize) {
                Some(ahead) => ahead,
                None => {
                    let next = self.peek()?;
                    matches!(next.kind, TokenKind::Punct(Punct::Arrow))
                        && !next.line_terminator_before
                }
            };
            if arrow_ahead {
                let enter = ScopeEnter {
                    is_arrow: true,
                    ..ScopeEnter::new(self.strict, false, false)
                };
                return Ok(Some(
                    self.pp_nested_fn(pp, enter, None, false, true, 0)?
                        .then_some(Lhs::Other),
                ));
            }
            if self.at_async_keyword() {
                return self.pp_try_async_arrow(pp);
            }
            if self.ctx.in_generator && self.at_contextual("yield") {
                return self.pp_yield_expr(pp, allow_in);
            }
        } else if self.at_punct(Punct::LParen) {
            match paren_is_arrow(self.lexer.bytes, self.cur.span.start as usize) {
                Some(true) => {
                    let enter = ScopeEnter {
                        is_arrow: true,
                        ..ScopeEnter::new(self.strict, false, false)
                    };
                    return Ok(Some(
                        self.pp_nested_fn(pp, enter, None, false, true, 0)?
                            .then_some(Lhs::Other),
                    ));
                }
                None => return Ok(Some(None)),
                Some(false) => {}
            }
        }
        Ok(None)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_try_async_arrow(&mut self, pp: &mut PpState) -> PResult<Option<Option<Lhs>>> {
        let next = self.peek()?;
        if next.line_terminator_before {
            return Ok(None);
        }
        if matches!(next.kind, TokenKind::Ident { .. }) {
            self.bump()?;
            let enter = ScopeEnter {
                is_arrow: true,
                ..ScopeEnter::new(self.strict, true, false)
            };
            return Ok(Some(
                self.pp_nested_fn(pp, enter, None, false, true, 0)?
                    .then_some(Lhs::Other),
            ));
        }
        if matches!(next.kind, TokenKind::Punct(Punct::LParen)) {
            match paren_is_arrow(self.lexer.bytes, next.span.start as usize) {
                Some(true) => {
                    self.bump()?;
                    let enter = ScopeEnter {
                        is_arrow: true,
                        ..ScopeEnter::new(self.strict, true, false)
                    };
                    return Ok(Some(
                        self.pp_nested_fn(pp, enter, None, false, true, 0)?
                            .then_some(Lhs::Other),
                    ));
                }
                None => return Ok(Some(None)),
                Some(false) => {}
            }
        }
        Ok(None)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_yield_expr(&mut self, pp: &mut PpState, allow_in: bool) -> PResult<Option<Option<Lhs>>> {
        self.bump()?;
        if !self.cur.line_terminator_before {
            if self.eat_punct(Punct::Star)? {
                return Ok(Some(self.pp_assign(pp, allow_in)?.map(|_| Lhs::Other)));
            }
            if self.token_starts_expression() {
                return Ok(Some(self.pp_assign(pp, allow_in)?.map(|_| Lhs::Other)));
            }
        }
        Ok(Some(Some(Lhs::Other)))
    }

    fn pp_assign_inner(&mut self, pp: &mut PpState, allow_in: bool) -> PResult<Option<Lhs>> {
        if let Some(res) = self.pp_try_arrow_or_yield(pp, allow_in)? {
            return Ok(res);
        }
        let Some(mut lhs) = self.pp_binary(pp, allow_in)? else {
            return self.pp_expr_bail();
        };
        let mut was_cond = false;
        while self.eat_punct(Punct::Question)? {
            was_cond = true;
            if self.pp_assign(pp, true)?.is_none() {
                return self.pp_expr_bail();
            }
            self.expect_punct(Punct::Colon)?;
            if let Some(res) = self.pp_try_arrow_or_yield(pp, allow_in)? {
                return Ok(res);
            }
            let Some(next) = self.pp_binary(pp, allow_in)? else {
                return self.pp_expr_bail();
            };
            lhs = next;
        }
        if self.at_punct(Punct::Assign) {
            if !(is_assignable_lhs(lhs, self.strict) || lhs == Lhs::Destruct) {
                return self.pp_expr_bail();
            }
            self.bump()?;
            return Ok(self.pp_assign(pp, allow_in)?.map(|_| {
                if was_cond {
                    Lhs::Other
                } else {
                    Lhs::DefaultTarget
                }
            }));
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
            if !is_assignable_lhs(lhs, self.strict) {
                return self.pp_expr_bail();
            }
            self.bump()?;
            return Ok(self.pp_assign(pp, allow_in)?.map(|_| Lhs::Other));
        }
        Ok(Some(if was_cond { Lhs::Other } else { lhs }))
    }

    #[inline]
    fn pp_binary(&mut self, pp: &mut PpState, allow_in: bool) -> PResult<Option<Lhs>> {
        let (Some(lhs), unary) = self.pp_unary(pp)? else {
            return self.pp_expr_bail();
        };
        if !is_binary_op(self.cur.kind, allow_in) {
            return Ok(Some(lhs));
        }
        self.pp_binary_rest(pp, allow_in, unary)
    }

    #[inline(never)]
    fn pp_binary_rest(
        &mut self,
        pp: &mut PpState,
        allow_in: bool,
        mut unary: bool,
    ) -> PResult<Option<Lhs>> {
        let (mut nullish, mut logic) = (false, false);
        loop {
            match self.cur.kind {
                TokenKind::Punct(Punct::StarStar) if unary => return self.pp_expr_bail(),
                TokenKind::Punct(Punct::QuestionQuestion) => {
                    if logic {
                        return self.pp_expr_bail();
                    }
                    nullish = true;
                }
                TokenKind::Punct(Punct::AndAnd | Punct::OrOr) => {
                    if nullish {
                        return self.pp_expr_bail();
                    }
                    logic = true;
                }
                _ => {}
            }
            self.bump()?;
            let (Some(_), u) = self.pp_unary(pp)? else {
                return self.pp_expr_bail();
            };
            unary = u;
            if !is_binary_op(self.cur.kind, allow_in) {
                return Ok(Some(Lhs::Other));
            }
        }
    }

    #[inline]
    fn pp_unary(&mut self, pp: &mut PpState) -> PResult<(Option<Lhs>, bool)> {
        match self.cur.kind {
            TokenKind::Punct(Punct::Plus | Punct::Minus | Punct::Tilde | Punct::Not)
            | TokenKind::Keyword(Kw::Typeof | Kw::Void) => return self.pp_unary_prefix(pp),
            TokenKind::Keyword(Kw::Delete) => return self.pp_unary_delete(pp),
            TokenKind::Punct(Punct::PlusPlus | Punct::MinusMinus) => {
                return self.pp_unary_update(pp);
            }
            _ => {}
        }
        if self.ctx.allow_await && self.at_contextual("await") {
            return self.pp_unary_prefix(pp);
        }
        let Some(lhs) = self.pp_postfix(pp, false)? else {
            return Ok((None, false));
        };
        if matches!(
            self.cur.kind,
            TokenKind::Punct(Punct::PlusPlus | Punct::MinusMinus)
        ) && !self.cur.line_terminator_before
        {
            if !is_assignable_lhs(lhs, self.strict) {
                return Ok((None, false));
            }
            self.bump()?;
            return Ok((Some(Lhs::Other), false));
        }
        Ok((Some(lhs), false))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_unary_prefix(&mut self, pp: &mut PpState) -> PResult<(Option<Lhs>, bool)> {
        self.bump()?;
        Ok((self.pp_unary(pp)?.0.map(|_| Lhs::Other), true))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_unary_delete(&mut self, pp: &mut PpState) -> PResult<(Option<Lhs>, bool)> {
        self.bump()?;
        let (Some(i), _) = self.pp_unary(pp)? else {
            return Ok((None, true));
        };
        let ok = !(self.strict && matches!(i, Lhs::Ident | Lhs::Eval | Lhs::Arguments));
        Ok((ok.then_some(Lhs::Other), true))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_unary_update(&mut self, pp: &mut PpState) -> PResult<(Option<Lhs>, bool)> {
        self.bump()?;
        let (Some(i), _) = self.pp_unary(pp)? else {
            return Ok((None, true));
        };
        Ok((
            is_assignable_lhs(i, self.strict).then_some(Lhs::Other),
            true,
        ))
    }

    pub(super) fn pp_postfix(&mut self, pp: &mut PpState, in_new: bool) -> PResult<Option<Lhs>> {
        let Some(mut lhs) = self.pp_primary(pp)? else {
            return self.pp_expr_bail();
        };
        loop {
            match self.cur.kind {
                TokenKind::Punct(Punct::Dot) => {
                    self.bump()?;
                    if !matches!(
                        self.cur.kind,
                        TokenKind::Ident { .. } | TokenKind::Keyword(_)
                    ) {
                        return self.pp_expr_bail();
                    }
                    self.bump()?;
                    lhs = Lhs::Member;
                }
                TokenKind::Punct(Punct::QuestionDot) => {
                    if !self.pp_optional_chain(pp, in_new)? {
                        return self.pp_expr_bail();
                    }
                    lhs = Lhs::Other;
                }
                TokenKind::Punct(Punct::LBracket) => {
                    self.bump()?;
                    if self.pp_expr(pp, true)?.is_none() {
                        return self.pp_expr_bail();
                    }
                    self.expect_punct(Punct::RBracket)?;
                    lhs = Lhs::Member;
                }
                TokenKind::Punct(Punct::LParen) => {
                    if lhs == Lhs::Eval {
                        return self.pp_expr_bail();
                    }
                    self.bump()?;
                    if !self.pp_args(pp)? {
                        return self.pp_expr_bail();
                    }
                    lhs = Lhs::Other;
                }
                TokenKind::TemplateNoSub | TokenKind::TemplateHead => {
                    if !self.pp_template(pp, true)? {
                        return self.pp_expr_bail();
                    }
                    lhs = Lhs::Other;
                }
                _ => return Ok(Some(lhs)),
            }
        }
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn pp_optional_chain(&mut self, pp: &mut PpState, in_new: bool) -> PResult<bool> {
        if in_new {
            return Ok(false);
        }
        self.bump()?;
        if self.eat_punct(Punct::LBracket)? {
            if self.pp_expr(pp, true)?.is_none() {
                return Ok(false);
            }
            self.expect_punct(Punct::RBracket)?;
        } else if self.eat_punct(Punct::LParen)? {
            if !self.pp_args(pp)? {
                return Ok(false);
            }
        } else if matches!(
            self.cur.kind,
            TokenKind::Ident { .. } | TokenKind::Keyword(_)
        ) {
            self.bump()?;
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    #[inline]
    fn pp_args(&mut self, pp: &mut PpState) -> PResult<bool> {
        loop {
            if self.at_punct(Punct::RParen) {
                self.bump()?;
                return Ok(true);
            }
            if self.at_eof() {
                break;
            }
            let _ = self.eat_punct(Punct::Ellipsis)?;
            if self.pp_assign(pp, true)?.is_none() {
                return Ok(false);
            }
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
        }
        self.expect_punct(Punct::RParen)?;
        Ok(true)
    }

    fn pp_primary(&mut self, pp: &mut PpState) -> PResult<Option<Lhs>> {
        match self.cur.kind {
            TokenKind::Number { legacy_octal, .. } => {
                let sp = self.bump()?;
                self.reject_legacy_octal(legacy_octal, sp)?;
                Ok(Some(Lhs::Other))
            }
            TokenKind::BigInt | TokenKind::Keyword(Kw::True | Kw::False | Kw::Null) => {
                self.bump()?;
                Ok(Some(Lhs::Other))
            }
            TokenKind::String => {
                let sp = self.bump()?;
                if valid_escapes(
                    &self.source.as_bytes()[sp.start as usize + 1..sp.end as usize - 1],
                    self.strict,
                ) {
                    return Ok(Some(Lhs::Other));
                }
                self.pp_expr_bail()
            }
            TokenKind::TemplateNoSub | TokenKind::TemplateHead => {
                Ok(self.pp_template(pp, false)?.then_some(Lhs::Other))
            }
            TokenKind::Punct(Punct::Slash | Punct::SlashAssign) => self.pp_regexp(),
            TokenKind::Keyword(Kw::This) => {
                self.bump()?;
                if self.lazy_depth != 0 {
                    let a = self.atoms.intern("this");
                    self.note_lazy_ref(a);
                }
                Ok(Some(Lhs::Other))
            }
            TokenKind::Keyword(Kw::Super) => self.pp_super(),
            TokenKind::Keyword(Kw::New) => self.pp_new(pp),
            TokenKind::Keyword(Kw::Function) => self.pp_fn_expr(pp, false),
            TokenKind::Keyword(Kw::Class) => Ok(self.pp_class(pp, None)?.then_some(Lhs::Other)),
            TokenKind::Ident { has_escape } => {
                if self.at_async_keyword() {
                    let next = self.peek()?;
                    if !next.line_terminator_before
                        && matches!(next.kind, TokenKind::Keyword(Kw::Function))
                    {
                        self.bump()?;
                        return self.pp_fn_expr(pp, true);
                    }
                }
                let sp = self.bump()?;
                let lhs = if !has_escape && self.lazy_depth == 0 {
                    self.check_identifier_reference(Atom::INVALID, sp, false)?;
                    match self.slice(sp) {
                        "eval" => Lhs::Eval,
                        "arguments" => Lhs::Arguments,
                        _ => Lhs::Ident,
                    }
                } else {
                    let atom = self.intern_ident_span(sp, has_escape)?;
                    self.check_identifier_reference(atom, sp, has_escape)?;
                    self.note_lazy_ref(atom);
                    match self.token_identifier_text(atom, sp, has_escape) {
                        "eval" => Lhs::Eval,
                        "arguments" => Lhs::Arguments,
                        _ => Lhs::Ident,
                    }
                };
                Ok(Some(lhs))
            }
            TokenKind::Punct(Punct::LParen) => {
                self.bump()?;
                if self.at_punct(Punct::RParen) {
                    return self.pp_expr_bail();
                }
                let Some(inner) = self.pp_expr(pp, true)? else {
                    return self.pp_expr_bail();
                };
                self.expect_punct(Punct::RParen)?;
                Ok(Some(match inner {
                    Lhs::Ident | Lhs::Eval | Lhs::Arguments | Lhs::Member => inner,
                    _ => Lhs::Other,
                }))
            }
            TokenKind::Punct(Punct::LBracket) => self.pp_array(pp),
            TokenKind::Punct(Punct::LBrace) => self.pp_object(pp),
            _ => self.pp_expr_bail(),
        }
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_regexp(&mut self) -> PResult<Option<Lhs>> {
        let pos = self.cur.span.start;
        self.lexer.restore(LexerState { pos });
        self.cur = self.lexer.lex_regexp()?;
        self.bump()?;
        Ok(Some(Lhs::Other))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_super(&mut self) -> PResult<Option<Lhs>> {
        if !self.ctx.allow_super {
            return Ok(None);
        }
        self.bump()?;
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
        Ok(ok.then_some(Lhs::Other))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_new(&mut self, pp: &mut PpState) -> PResult<Option<Lhs>> {
        self.bump()?;
        if self.eat_punct(Punct::Dot)? {
            if !self.ctx.in_function || !self.at_contextual("target") {
                return Ok(None);
            }
            self.bump()?;
            self.mentions_new_target = true;
            if self.lazy_depth != 0 {
                let a = self.atoms.intern("new.target");
                self.note_lazy_ref(a);
            }
            return Ok(Some(Lhs::Other));
        }
        Ok(self.pp_postfix(pp, true)?.map(|_| Lhs::Other))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_array(&mut self, pp: &mut PpState) -> PResult<Option<Lhs>> {
        self.bump()?;
        let (mut assignable, mut had_rest) = (true, false);
        while !self.at_punct(Punct::RBracket) && !self.at_eof() {
            if self.eat_punct(Punct::Comma)? {
                if had_rest {
                    assignable = false;
                }
                continue;
            }
            if had_rest {
                assignable = false;
            }
            let rest = self.eat_punct(Punct::Ellipsis)?;
            let Some(elem) = self.pp_assign(pp, true)? else {
                return Ok(None);
            };
            if rest {
                had_rest = true;
                if !(is_assignable_lhs(elem, self.strict) || elem == Lhs::Destruct) {
                    assignable = false;
                }
            } else if !is_destruct_elem(elem, self.strict) {
                assignable = false;
            }
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
            if rest {
                assignable = false;
            }
        }
        self.expect_punct(Punct::RBracket)?;
        Ok(Some(if assignable {
            Lhs::Destruct
        } else {
            Lhs::Other
        }))
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_object(&mut self, pp: &mut PpState) -> PResult<Option<Lhs>> {
        self.bump()?;
        let (mut assignable, mut had_rest, mut saw_proto) = (true, false, false);
        let stop = |k: TokenKind| {
            matches!(
                k,
                TokenKind::Punct(Punct::Colon | Punct::Comma | Punct::RBrace | Punct::LParen)
            )
        };
        while !self.at_punct(Punct::RBrace) && !self.at_eof() {
            let is_rest = self.eat_punct(Punct::Ellipsis)?;
            if is_rest {
                if had_rest {
                    assignable = false;
                }
                let Some(elem) = self.pp_assign(pp, true)? else {
                    return Ok(None);
                };
                had_rest = true;
                if !is_assignable_lhs(elem, self.strict) {
                    assignable = false;
                }
            } else {
                if had_rest {
                    assignable = false;
                }
                let (mut is_async, mut is_gen) = (false, false);
                if self.at_async_keyword()
                    && !self.peek()?.line_terminator_before
                    && !stop(self.peek()?.kind)
                {
                    self.bump()?;
                    is_async = true;
                    is_gen = self.eat_punct(Punct::Star)?;
                }
                let acc = if !is_async && !stop(self.peek()?.kind) {
                    if self.at_contextual("get") {
                        self.bump()?;
                        1u8
                    } else if self.at_contextual("set") {
                        self.bump()?;
                        2u8
                    } else {
                        0u8
                    }
                } else {
                    0u8
                };
                if !is_async && acc == 0 && self.eat_punct(Punct::Star)? {
                    is_gen = true;
                }
                let has_mod = is_async || is_gen || acc != 0;
                if !has_mod
                    && let TokenKind::Ident { has_escape } = self.cur.kind
                    && matches!(
                        self.peek()?.kind,
                        TokenKind::Punct(Punct::Comma | Punct::RBrace)
                    )
                {
                    let sp = self.bump()?;
                    let eval_or_args = if !has_escape && self.lazy_depth == 0 {
                        self.check_identifier_reference(Atom::INVALID, sp, false)?;
                        matches!(self.slice(sp), "eval" | "arguments")
                    } else {
                        let atom = self.intern_ident_span(sp, has_escape)?;
                        self.check_identifier_reference(atom, sp, has_escape)?;
                        self.note_lazy_ref(atom);
                        matches!(
                            self.token_identifier_text(atom, sp, has_escape),
                            "eval" | "arguments"
                        )
                    };
                    if self.strict && eval_or_args {
                        assignable = false;
                    }
                } else {
                    let is_proto = !has_mod
                        && matches!(
                            self.slice(self.cur.span),
                            "__proto__" | "\"__proto__\"" | "'__proto__'"
                        );
                    if !self.pp_prop_key(pp)? {
                        return Ok(None);
                    }
                    if !self.pp_object_value(
                        pp,
                        is_proto,
                        (is_async, is_gen, acc),
                        &mut saw_proto,
                        &mut assignable,
                    )? {
                        return Ok(None);
                    }
                }
            }
            if !self.eat_punct(Punct::Comma)? {
                break;
            }
            if is_rest {
                assignable = false;
            }
        }
        self.expect_punct(Punct::RBrace)?;
        Ok(Some(if assignable {
            Lhs::Destruct
        } else {
            Lhs::Other
        }))
    }

    #[inline(always)]
    fn pp_object_value(
        &mut self,
        pp: &mut PpState,
        is_proto: bool,
        (is_async, is_gen, acc): (bool, bool, u8),
        saw_proto: &mut bool,
        assignable: &mut bool,
    ) -> PResult<bool> {
        let has_mod = is_async || is_gen || acc != 0;
        if !has_mod && self.eat_punct(Punct::Colon)? {
            if is_proto {
                if *saw_proto {
                    return Ok(false);
                }
                *saw_proto = true;
            }
            let Some(val) = self.pp_assign(pp, true)? else {
                return Ok(false);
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
            if !self.pp_nested_fn(pp, enter, None, false, false, acc)? {
                return Ok(false);
            }
        } else {
            return Ok(false);
        }
        Ok(true)
    }

    #[cold]
    #[inline(never)]
    #[optimize(size)]
    fn pp_template(&mut self, pp: &mut PpState, tagged: bool) -> PResult<bool> {
        let no_sub = matches!(self.cur.kind, TokenKind::TemplateNoSub);
        let sp = self.bump()?;
        if !tagged
            && !valid_escapes(
                &self.source.as_bytes()[sp.start as usize..sp.end as usize],
                true,
            )
        {
            return Ok(false);
        }
        if no_sub {
            return Ok(true);
        }
        loop {
            if self.pp_expr(pp, true)?.is_none() {
                return Ok(false);
            }
            if !self.at_punct(Punct::RBrace) {
                return Ok(false);
            }
            let end = self.cur.span.end;
            let cont = self.lexer.lex_template_continuation(end as usize)?;
            self.prev_end = end;
            self.cur = cont;
            let tail = match cont.kind {
                TokenKind::TemplateTail => true,
                TokenKind::TemplateMiddle => false,
                _ => return Ok(false),
            };
            if !tagged
                && !valid_escapes(
                    &self.source.as_bytes()[cont.span.start as usize..cont.span.end as usize],
                    true,
                )
            {
                return Ok(false);
            }
            self.bump()?;
            if tail {
                return Ok(true);
            }
        }
    }
}
