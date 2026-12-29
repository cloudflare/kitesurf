// Copyright (c) 2026 Cloudflare, Inc.
// Licensed under the Apache 2.0 license found in the LICENSE file or at:
// https://opensource.org/licenses/Apache-2.0

//! Class and static-block zero-AST preparsing for deferred function bodies.
//! Unsupported class members bail out so the caller can fall back to a full parse.

use smallvec::SmallVec;

use super::super::lexer::{Kw, Punct, TokenKind};
use super::super::pattern::BoundName;
use super::super::{FuncContext, PResult, Parser, ScopeEnter};
use super::{PpState, check_lex};

impl Parser<'_> {
    #[inline(never)]
    #[optimize(size)]
    pub(super) fn pp_class(
        &mut self,
        pp: &mut PpState,
        decl_lex: Option<&mut SmallVec<[BoundName; 8]>>,
    ) -> bool {
        match self.pp_class_inner(pp, decl_lex) {
            Ok(ok) => ok,
            Err(err) => pp.fail_false(err),
        }
    }

    #[optimize(size)]
    fn pp_class_inner(
        &mut self,
        pp: &mut PpState,
        decl_lex: Option<&mut SmallVec<[BoundName; 8]>>,
    ) -> PResult<bool> {
        if !self.pp_enter(pp, 1) {
            return Ok(false);
        }
        let res = self.pp_class_entry(pp, decl_lex);
        self.pop_depth();
        res
    }

    #[inline(always)]
    fn pp_class_entry(
        &mut self,
        pp: &mut PpState,
        decl_lex: Option<&mut SmallVec<[BoundName; 8]>>,
    ) -> PResult<bool> {
        self.expect_kw(Kw::Class)?;
        let saved_strict = self.strict;
        self.strict = true;
        let name = if self.at_ident() {
            let pair = self.parse_binding_identifier(false)?;
            if let Some(lex) = decl_lex {
                lex.push(pair);
            }
            Some(pair)
        } else if decl_lex.is_some() {
            self.strict = saved_strict;
            return Ok(false);
        } else {
            None
        };
        let scope = self.push_lazy_scope();
        if let Some((a, _)) = name {
            self.declare_lazy_name(a);
        }
        let derived = if self.eat_kw(Kw::Extends)? {
            if !self.pp_enter(pp, 1) {
                self.pop_lazy_scope(scope);
                self.strict = saved_strict;
                return Ok(false);
            }
            let heritage = self.pp_postfix(pp, false);
            self.pop_depth();
            if heritage.is_none() {
                self.pop_lazy_scope(scope);
                self.strict = saved_strict;
                return Ok(false);
            }
            true
        } else {
            false
        };
        let ok = if self.eat_punct(Punct::LBrace)? {
            self.pp_class_body(pp, derived)
        } else {
            Ok(false)
        };
        self.pop_lazy_scope(scope);
        self.strict = saved_strict;
        ok
    }

    #[optimize(size)]
    fn pp_class_body(&mut self, pp: &mut PpState, derived: bool) -> PResult<bool> {
        let mut saw_ctor = false;
        let stop = |k: TokenKind| {
            matches!(
                k,
                Punct::LParen | Punct::Assign | Punct::Semicolon | Punct::RBrace
            )
        };
        while !self.at_punct(Punct::RBrace) && !self.at_eof() {
            if self.eat_punct(Punct::Semicolon)? {
                continue;
            }
            let is_static = self.at_contextual("static") && !stop(self.peek()?.kind);
            if is_static {
                self.bump()?;
                if self.at_punct(Punct::LBrace) {
                    pp!(self.pp_static_block(pp));
                    continue;
                }
            }
            if matches!(
                self.cur.kind,
                TokenKind::PrivateIdent | TokenKind::PrivateIdentEsc
            ) || (self.at_contextual("accessor")
                && !self.peek()?.line_terminator_before
                && !stop(self.peek()?.kind))
            {
                return Ok(false);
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
            if matches!(
                self.cur.kind,
                TokenKind::PrivateIdent | TokenKind::PrivateIdentEsc
            ) {
                return Ok(false);
            }
            let escaped_key = self.cur.kind == TokenKind::IdentEsc
                || (self.cur.kind == TokenKind::String
                    && self.slice(self.cur.span).as_bytes().contains(&b'\\'));
            if escaped_key
                && self
                    .escaped_key_text(self.cur.span)
                    .is_none_or(|text| text == "constructor" || (is_static && text == "prototype"))
            {
                return Ok(false);
            }
            let is_name_tok = matches!(self.cur.kind, TokenKind::Ident | TokenKind::String);
            let key_is_ctor = is_name_tok
                && matches!(
                    self.slice(self.cur.span),
                    "constructor" | "\"constructor\"" | "'constructor'"
                );
            let key_is_proto = is_static
                && is_name_tok
                && matches!(
                    self.slice(self.cur.span),
                    "prototype" | "\"prototype\"" | "'prototype'"
                );
            if key_is_proto {
                return Ok(false);
            }
            let is_ctor = !is_static && key_is_ctor;
            pp!(self.pp_prop_key(pp));
            if is_async || is_gen || acc != 0 || self.at_punct(Punct::LParen) {
                if !self.at_punct(Punct::LParen) {
                    return Ok(false);
                }
                if is_ctor {
                    if saw_ctor || acc != 0 || is_async || is_gen {
                        return Ok(false);
                    }
                    saw_ctor = true;
                }
                let enter = ScopeEnter {
                    allow_super: true,
                    allow_super_call: is_ctor && derived,
                    ..ScopeEnter::new(true, is_async, is_gen)
                };
                pp!(self.pp_nested_fn(pp, enter, None, false, false, acc));
            } else {
                if key_is_ctor {
                    return Ok(false);
                }
                if self.eat_punct(Punct::Assign)? {
                    let save = self.save_fn();
                    self.ctx.class_init = true;
                    self.ctx.in_function = true;
                    self.ctx.allow_super = true;
                    self.ctx.allow_super_call = false;
                    self.ctx.allow_await = false;
                    self.ctx.await_reserved = self.is_module;
                    self.ctx.in_generator = false;
                    self.ctx.yield_reserved = true;
                    let scope = self.push_lazy_scope();
                    self.declare_lazy_specials(false);
                    let ok = self.pp_assign(pp, true).is_some();
                    let seen_super = self.mentions_super;
                    self.pop_lazy_scope(scope);
                    self.restore_fn(save, false);
                    self.mentions_super = seen_super;
                    if !ok {
                        return Ok(false);
                    }
                }
                self.expect_semicolon()?;
            }
        }
        self.expect_punct(Punct::RBrace)?;
        Ok(true)
    }

    #[inline(never)]
    #[optimize(size)]
    fn pp_static_block(&mut self, pp: &mut PpState) -> PResult<bool> {
        let save = self.save_fn();
        let saved_label_base = pp.label_base;
        pp.label_base = pp.labels.len();
        let fn_depth = self.lazy_depth;
        if fn_depth != 0 {
            self.enter_lazy_scope();
            self.declare_lazy_specials(false);
        }
        self.mentions_arguments = false;
        self.mentions_new_target = false;
        self.mentions_super = false;
        self.has_var = false;
        self.allow_in = true;
        self.ctx = FuncContext {
            in_function: true,
            class_init: true,
            allow_super: true,
            await_reserved: true,
            yield_reserved: true,
            ..FuncContext::default()
        };
        let body_depth = self.lazy_depth;
        self.push_lazy_body_scope();
        let var_start = pp.vars.len();
        self.expect_punct(Punct::LBrace)?;
        let mut lex: SmallVec<[BoundName; 8]> = SmallVec::new();
        let mut ok = true;
        while !self.at_eof() && !self.at_punct(Punct::RBrace) {
            if !self.pp_stmt(pp, &mut lex, true, false) {
                ok = false;
                break;
            }
        }
        if ok {
            self.expect_punct(Punct::RBrace)?;
            check_lex(self.atoms, &lex, &pp.vars[var_start..], &[])?;
            if self.lazy_depth != 0 {
                for &(atom, _) in &lex {
                    self.declare_lazy_name(atom);
                }
            }
        }
        for &a in &pp.vars[var_start..] {
            self.declare_lazy_name(a);
        }
        pp.vars.truncate(var_start);
        pp.labels.truncate(pp.label_base);
        pp.label_base = saved_label_base;
        self.pop_lazy_scope(body_depth);
        self.pop_lazy_scope(fn_depth);
        self.restore_fn(save, false);
        Ok(ok)
    }
}
