// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Literal and template zero-AST preparsing for deferred function bodies.
//! Unsupported literal forms bail out so the caller can fall back to a full parse.

use super::super::lexer::{Punct, TokenKind};
use super::super::{Parser, ScopeEnter};
use super::{Lhs, PpState, is_assignable_lhs, is_destruct_elem, valid_escapes};
use crate::atom::Atom;
use crate::error::Span;

fn is_object_stop(k: TokenKind) -> bool {
    matches!(
        k,
        Punct::Colon | Punct::Comma | Punct::RBrace | Punct::LParen
    )
}

impl Parser<'_> {
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn pp_array(&mut self, pp: &mut PpState) -> Option<Lhs> {
        if !self.pp_enter(pp, 1) {
            return None;
        }
        let res = self.pp_array_body(pp);
        self.pop_depth();
        res
    }

    #[inline(always)]
    fn pp_array_body(&mut self, pp: &mut PpState) -> Option<Lhs> {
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
    pub(super) fn pp_object(&mut self, pp: &mut PpState) -> Option<Lhs> {
        if !self.pp_enter(pp, 1) {
            return None;
        }
        let res = self.pp_object_body(pp);
        self.pop_depth();
        res
    }

    #[inline(always)]
    fn pp_object_body(&mut self, pp: &mut PpState) -> Option<Lhs> {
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
        if !has_mod && let k @ (TokenKind::Ident | TokenKind::IdentEsc) = self.cur.kind {
            let has_escape = k == TokenKind::IdentEsc;
            let next = match self.peek() {
                Ok(next) => next,
                Err(err) => {
                    pp.error = Some(err);
                    return None;
                }
            };
            if matches!(next.kind, Punct::Comma | Punct::RBrace) {
                let sp = self.cur.span;
                pp_guard!(!self.pp_bump(pp), None);
                let eval_or_args = self.pp_object_eval_or_args(pp, sp, has_escape)?;
                if self.strict && eval_or_args {
                    *assignable = false;
                }
                return Some(());
            }
        }
        let escaped_key = self.cur.kind == TokenKind::IdentEsc
            || (self.cur.kind == TokenKind::String
                && self.slice(self.cur.span).as_bytes().contains(&b'\\'));
        if escaped_key
            && self
                .escaped_key_text(self.cur.span)
                .is_none_or(|text| text == "__proto__")
        {
            return None;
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
        let name = self.token_identifier_bytes(atom, sp, has_escape);
        Some(name == b"eval" || name == b"arguments")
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
    pub(super) fn pp_template(&mut self, pp: &mut PpState, tagged: bool) -> bool {
        if !self.pp_enter(pp, 1) {
            return false;
        }
        let res = self.pp_template_body(pp, tagged);
        self.pop_depth();
        res
    }

    #[inline(always)]
    fn pp_template_body(&mut self, pp: &mut PpState, tagged: bool) -> bool {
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
